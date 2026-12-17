//! Read-only Git snapshot. See docs/heads/git.lumen.md for identity and history rules.
use crate::filter;
use base64::{engine::general_purpose::STANDARD, Engine};
use bdp_primitives::*;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Command,
};

struct Version {
    rev: String,
    time: String,
    mode: String,
    blob: String,
}

impl Version {
    fn deleted(&self) -> bool {
        self.mode == "000000"
    }
}

/// Ordered by path, then by first-parent history, oldest first.
pub struct GitScope {
    blobs: std::sync::Mutex<Blobs>,
    files: BTreeMap<String, Vec<Version>>,
}

/// One local Git reader per scope. Keep the request and its response under one lock.
struct Blobs {
    child: std::process::Child,
    output: std::io::BufReader<std::process::ChildStdout>,
}

impl Blobs {
    fn open(root: &Path) -> std::io::Result<Self> {
        use std::process::Stdio;
        let mut child = command(root)
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let output = std::io::BufReader::new(child.stdout.take().unwrap());
        Ok(Self { child, output })
    }
    fn read(&mut self, hash: &str) -> std::io::Result<Option<Vec<u8>>> {
        use std::io::{BufRead, Error, Read, Write};
        writeln!(self.child.stdin.as_mut().unwrap(), "{hash}")?;
        let mut header = String::new();
        self.output.read_line(&mut header)?;
        if header == format!("{hash} missing\n") {
            return Ok(None);
        }
        let size = header
            .trim_end()
            .strip_prefix(&format!("{hash} blob "))
            .and_then(|s| s.parse::<usize>().ok())
            .ok_or_else(|| Error::other("invalid Git blob header"))?;
        let mut data = vec![0; size];
        self.output.read_exact(&mut data)?;
        let mut end = [0];
        self.output.read_exact(&mut end)?;
        if end != [b'\n'] {
            return Err(Error::other("invalid Git blob boundary"));
        }
        Ok(Some(data))
    }
}

impl Drop for Blobs {
    fn drop(&mut self) {
        self.child.stdin.take();
        let _ = self.child.wait();
    }
}

fn command(root: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_OPTIONAL_LOCKS", "0");
    cmd
}
fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>, BdpError> {
    let output = command(root)
        .args(args)
        .output()
        .map_err(|e| BdpError::Backend(e.to_string()))?;
    if !output.status.success() {
        return Err(BdpError::Backend(format!(
            "Git {} failed. Check the repository root, HEAD and local objects.",
            args[0]
        )));
    }
    Ok(output.stdout)
}

fn authority() -> ResourceId {
    ResourceId::head(
        Scope::Web,
        Id("https://git-scm.com/docs/gitformat-index".into()),
    )
}

fn invalid(param: &str, detail: &str) -> BdpError {
    BdpError::InvalidParameter {
        param: param.into(),
        detail: detail.into(),
    }
}

impl GitScope {
    pub fn open(root: PathBuf) -> Result<Self, BdpError> {
        let root = root
            .canonicalize()
            .map_err(|e| BdpError::Backend(e.to_string()))?;
        // Never silently discover a parent repository from a nested directory.
        if !root.join(".git").exists()
            && git(&root, &["rev-parse", "--is-bare-repository"])? != b"true\n"
        {
            return Err(invalid("scope", "expected a repository root"));
        }
        let raw = git(
            &root,
            &[
                "log",
                "--no-color",
                "--no-show-signature",
                "--first-parent",
                "--diff-merges=first-parent",
                "--root",
                "--reverse",
                "--raw",
                "--no-abbrev",
                "--no-renames",
                "--no-ext-diff",
                "--no-textconv",
                "-z",
                "--format=%x00%H %cI",
                "HEAD",
                "--",
            ],
        )?;
        let mut files: BTreeMap<String, Vec<Version>> = BTreeMap::new();
        let mut records = raw.split(|b| *b == 0);
        let mut commit = None;
        let corrupt = || BdpError::Backend("invalid Git history record".into());
        while let Some(rec) = records.next() {
            if rec.is_empty() {
                continue;
            }
            let line = std::str::from_utf8(rec)
                .map_err(|_| corrupt())?
                .trim_start();
            if !line.starts_with(':') {
                commit = Some(line.split_once(' ').ok_or_else(corrupt)?);
                continue;
            }
            let (rev, time) = commit.ok_or_else(corrupt)?;
            let mut fields = line.split_whitespace();
            let mode = fields.nth(1).ok_or_else(corrupt)?;
            let blob = fields.nth(1).ok_or_else(corrupt)?;
            let path = records.next().ok_or_else(corrupt)?;
            let id = match std::str::from_utf8(path) {
                Ok(s) => format!("files/{s}"),
                Err(_) => format!(
                    "bytes/{}",
                    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(path)
                ),
            };
            files.entry(id).or_default().push(Version {
                rev: rev.into(),
                time: time.into(),
                mode: mode.into(),
                blob: blob.into(),
            });
        }
        let blobs = Blobs::open(&root).map_err(|e| BdpError::Backend(e.to_string()))?;
        Ok(Self {
            blobs: std::sync::Mutex::new(blobs),
            files,
        })
    }

    fn history(&self, r: &ResourceId) -> Result<&[Version], BdpError> {
        if r.scope != Scope::This {
            return Err(BdpError::NotFound(r.clone()));
        }
        self.files
            .get(r.id.0.as_ref())
            .map(Vec::as_slice)
            .ok_or_else(|| BdpError::NotFound(r.clone()))
    }

    fn resource(&self, id: &str, history: &[Version], index: usize) -> Result<Resource, BdpError> {
        let v = &history[index];
        let body = if v.deleted() {
            Value::Null
        } else {
            let mut body =
                json!({"path":id.split_once('/').unwrap().1,"mode":v.mode,"object":v.blob});
            if id.starts_with("bytes/") {
                body["pathEncoding"] = "base64url".into();
            }
            if v.mode != "160000" {
                // Only a blob hash from our own index reaches git. No checkout, filters or symlink traversal.
                let data = self
                    .blobs
                    .lock()
                    .unwrap()
                    .read(&v.blob)
                    .map_err(|e| BdpError::Backend(e.to_string()))?;
                body["available"] = data.is_some().into();
                if let Some(data) = data {
                    body["size"] = data.len().into();
                    let (encoding, content) = match String::from_utf8(data) {
                        Ok(text) => ("utf8", text),
                        Err(e) => ("base64", STANDARD.encode(e.as_bytes())),
                    };
                    body["encoding"] = encoding.into();
                    body["content"] = content.into();
                }
            }
            body
        };
        let previous = index
            .checked_sub(1)
            .map(|i| Rev(history[i].rev.clone().into()));
        Ok(Resource {
            id: ResourceId::pinned(Scope::This, Id(id.into()), Rev(v.rev.clone().into())),
            authority: Some(authority()),
            r#type: Kind("git/File".into()),
            body: RawJson(body.to_string().into()),
            metadata: None,
            provenance: Some(Provenance {
                principals: vec![],
                inception: if previous.is_none() {
                    Inception::Create
                } else {
                    Inception::Unknown
                },
                committed_at: Timestamp(v.time.clone().into()),
                message: None,
                previous_revision: previous,
            }),
            created_at: Some(Timestamp(history[0].time.clone().into())),
            storage_class: Some(StorageClass::Durable),
            retired: v.deleted().then_some(true),
        })
    }
}

fn window<I: Iterator<Item = Result<Resource, BdpError>>>(
    items: I,
    page: Page,
) -> Result<BdpResult<Vec<Resource>>, BdpError> {
    let start = match page.after {
        Some(c) => std::str::from_utf8(&c.0)
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .ok_or(BdpError::CursorExpired(c))?,
        None => 0,
    };
    let n = page.limit.unwrap_or(100) as usize;
    if n == 0 {
        return Err(invalid("limit", "expected a positive limit"));
    }
    let mut rows = items
        .skip(start)
        .take(n + 1)
        .collect::<Result<Vec<_>, _>>()?;
    let more = rows.len() > n;
    rows.truncate(n);
    let mut result = BdpResult::ok(rows);
    result.protocol.head = Some(!more);
    result.protocol.cursor = more.then(|| Cursor((start + n).to_string().into()));
    Ok(result)
}

impl BdpScope for GitScope {
    fn scope_capabilities(&self) -> ScopeCapabilities {
        ScopeCapabilities {
            storage_classes: vec![StorageClass::Durable],
            revision_model: RevisionModel::Versioned,
            id_model: IdModel::Reusable,
            aliases: None,
            body_form_spill: false,
        }
    }
    fn capabilities(&self) -> Vec<PrimitiveCapabilities> {
        use ConditionKind::*;
        vec![
            PrimitiveCapabilities::Get(GetCaps { selector: false }),
            PrimitiveCapabilities::List(ListCaps {
                conditions: vec![
                    Compare,
                    Matches,
                    Has,
                    Missing,
                    Contains,
                    ContainsAny,
                    Excludes,
                    IsType,
                    Not,
                ],
                selector: false,
                sort: false,
                max_limit: None,
            }),
            PrimitiveCapabilities::Revisions(RevisionsCaps { selector: false }),
        ]
    }
    fn types(&self) -> Vec<TypeDecl> {
        let mut props = Vec::new();
        for name in [
            "path",
            "object",
            "mode",
            "size",
            "available",
            "encoding",
            "content",
            "pathEncoding",
        ] {
            let required = matches!(name, "path" | "object" | "mode");
            let of = if name == "size" {
                "integer"
            } else if name == "available" {
                "bool"
            } else {
                "string"
            };
            props.push(json!({"name":name,"required":required,"type":{"kind":"scalar","of":of}}));
        }
        vec![TypeDecl {
            package_authority: Some(authority()),
            member_name: "git/File".into(),
            about: Some(
                "Committed file, symbolic link or submodule entry at a repository path.".into(),
            ),
            refines: None,
            is_abstract: None,
            metadata: None,
            address: Some("sys/packages/git/File".into()),
            body_schema: RawJson(
                json!({"kind":"record","open":false,"properties":props})
                    .to_string()
                    .into(),
            ),
        }]
    }
    async fn get(
        &self,
        r: &ResourceId,
        s: Option<&Selector>,
    ) -> Result<BdpResult<Resource>, BdpError> {
        reject_unsupported_selector(SelectorSite::Get, s, &self.capabilities())?;
        let history = self.history(r)?;
        let index = match &r.rev {
            Some(rev) => history.iter().position(|v| v.rev == rev.0.as_ref()),
            None => Some(history.len() - 1).filter(|i| !history[*i].deleted()),
        }
        .ok_or_else(|| BdpError::NotFound(r.clone()))?;
        self.resource(&r.id.0, history, index).map(BdpResult::ok)
    }
    async fn revisions(
        &self,
        r: &ResourceId,
        s: Option<&Selector>,
        page: Page,
    ) -> Result<BdpResult<Vec<Resource>>, BdpError> {
        r.require_unpinned("resource")?;
        page.reject_from("revisions")?;
        if s.is_some() {
            return Err(invalid("select", "no revision selector"));
        }
        let history = self.history(r)?;
        window(
            (0..history.len()).map(|i| self.resource(&r.id.0, history, i)),
            page,
        )
    }
    async fn list(
        &self,
        f: &Filter,
        s: Option<&Selector>,
        page: Page,
    ) -> Result<BdpResult<Vec<Resource>>, BdpError> {
        reject_unsupported_selector(SelectorSite::List, s, &self.capabilities())?;
        page.reject_from("list")?;
        if let Some(reason) = filter::unsupported_condition(f) {
            return Err(invalid("filter", &reason));
        }
        let rows = self.files.iter().filter_map(|(id, h)| {
            let last = h.last()?;
            if last.deleted() {
                return None;
            }
            let r = match self.resource(id, h, h.len() - 1) {
                Ok(r) => r,
                Err(e) => return Some(Err(e)),
            };
            if f.0.is_empty() {
                return Some(Ok(r));
            }
            let doc = json!({
                "id":{"id":id,"rev":last.rev},
                "type":"git/File",
                "body":serde_json::from_slice::<Value>(&r.body.0).unwrap(),
                "createdAt":h[0].time,
                "storageClass":"durable",
                "authority":{"scope":"uri","id":authority().id.0.as_ref()}
            });
            match filter::matches(&doc, f) {
                Ok(true) => Some(Ok(r)),
                Ok(false) => None,
                Err(e) => Some(Err(invalid("filter", &e))),
            }
        });
        window(rows, page)
    }
}
