//! The on-disk store behind `FsScope` — a plain 1:1 resource-per-path model. NO invented
//! revisioning: each resource is exactly one file holding its current full state, and history is
//! git's job — the store root is a git repo, each `apply` is one git commit, and `changes()` reads
//! that history straight back out of `git log`.
//!
//! Layout (per opened scope, under `root/<scope-dir>/`):
//! ```text
//!   resources/<encoded-id>.json   one file per resource = its current state (1:1 with the id)
//! ```
//! A write replaces (or removes) a resource file via temp-then-rename (atomic per file). An
//! `apply` write-set validates every write against an in-memory snapshot BEFORE touching disk, so
//! a write-set that fails validation leaves the store untouched. Writes are serialized by the
//! `Mutex` around `Inner` in `lib.rs`.

use std::collections::HashMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use bdp_primitives::*;
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::Value;

use crate::util::*;

// =============================================================================
// On-disk serde model — one record per resource, current state only
// =============================================================================

#[derive(Clone, Serialize, Deserialize)]
pub struct StoredBead {
    pub id: String,
    pub kind: String,
    pub type_scope: Option<String>,
    pub type_id: Option<String>,
    pub type_rev: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub properties: Box<RawValue>,
    pub metadata: Box<RawValue>,
    pub provenance: StoredProvenance,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct StoredProvenance {
    pub principals: Vec<Value>,
    pub inception: String, // "create" | "import" | "revive" | "unknown"
    pub committed_at: String,
    pub message: Option<String>,
}

/// A derived edge row (the traversal + constraint surface). A ref is a property value shaped as a
/// bare `ResourceId` — `{"scope"?: string, "id": string, "rev"?: string}`, no `{$ref}` wrapper
/// (§80, Donna's call: refs are bare). Detection lives solely in [`as_ref`]. The relationship
/// `family` is the property's leaf name until the Type layer supplies super-families. Rebuilt from
/// a bead's properties on every write (kept in memory; git-free, revision-free).
#[derive(Clone, Debug, PartialEq)]
pub struct EdgeRow {
    pub fromprop: String,
    pub to_scope: String,
    pub to_id: String,
    pub idx: Option<u32>,
    pub family: String,
}

// =============================================================================
// In-memory state (mirrors the resources/ directory)
// =============================================================================

/// Open-time knobs. `markdown` projection is ON by default: `.md` files with front matter are read
/// as beads (front matter -> properties, body -> `properties.body`).
#[derive(Clone, Debug)]
pub struct Options {
    pub markdown: bool,
    pub markdown_kind: String,
}

impl Default for Options {
    fn default() -> Self {
        Options { markdown: true, markdown_kind: "note".to_string() }
    }
}

/// Which on-disk form a bead currently takes. Writes are format-preserving.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Json,
    Markdown,
}

pub struct Inner {
    scope: Scope,
    root: PathBuf,    // the store's git repo root (holds every scope-dir)
    rel: String,      // this scope's resources dir, repo-relative: "<scope-dir>/resources"
    git: bool,        // is the store git-backed? (false => writes still work; changes() unavailable)
    res_dir: PathBuf, // root/<scope-dir>/resources
    beads: HashMap<String, StoredBead>,
    edges: HashMap<String, Vec<EdgeRow>>,
    formats: HashMap<String, Format>,
    alloc_counter: u64,
    opts: Options,
}

impl Inner {
    /// Open (or create) the store for `scope` under `root`, loading the current resource files.
    /// JSON files are the store's own authoritative writes; `.md` files are projected in (and lose
    /// to a `.json` of the same id).
    pub fn open(root: &Path, scope: Scope, opts: Options) -> Result<Inner, BdpError> {
        let key = scope_key(&scope);
        let sub = if key.is_empty() { "_this".to_string() } else { sanitize(&key) };
        let res_dir = root.join(&sub).join("resources");
        fs::create_dir_all(&res_dir).map_err(io("create resources dir"))?;
        // History is git's: make the store root a git repo (idempotent) and commit each apply.
        let git = init_git(root);
        let rel = format!("{sub}/resources");

        let mut beads = HashMap::new();
        let mut edges = HashMap::new();
        let mut formats = HashMap::new();
        let mut md_paths = Vec::new();
        for entry in fs::read_dir(&res_dir).map_err(io("read resources dir"))? {
            let entry = entry.map_err(io("read dir entry"))?;
            let path = entry.path();
            match path.extension().and_then(|e| e.to_str()) {
                Some("json") => {
                    let bytes = fs::read(&path).map_err(io("read resource file"))?;
                    let bead: StoredBead = serde_json::from_slice(&bytes).map_err(|e| {
                        BdpError::Backend(format!("resource {} corrupt: {e}", path.display()))
                    })?;
                    let id = bead.id.clone();
                    edges.insert(id.clone(), derive_edges(&bead, &key));
                    formats.insert(id.clone(), Format::Json);
                    beads.insert(id, bead);
                }
                Some("md") if opts.markdown => md_paths.push(path),
                _ => {} // skip .tmp and anything else
            }
        }

        // Second pass: project `.md` files, but only for ids a `.json` did not already claim.
        for path in md_paths {
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { continue };
            let id = decode_id(stem);
            if beads.contains_key(&id) {
                continue; // json wins
            }
            let bead = md_bead(&path, &id, &opts.markdown_kind)?;
            edges.insert(id.clone(), derive_edges(&bead, &key));
            formats.insert(id.clone(), Format::Markdown);
            beads.insert(id, bead);
        }

        Ok(Inner { scope, root: root.to_path_buf(), rel, git, res_dir, beads, edges, formats, alloc_counter: 0, opts })
    }

    fn default_format(&self) -> Format {
        if self.opts.markdown {
            Format::Markdown
        } else {
            Format::Json
        }
    }

    fn in_scope(&self, s: &Scope) -> bool {
        *s == Scope::This || *s == self.scope
    }

    /// Edges currently derived for an id (traversal/constraint surface) — crate-internal inspection.
    pub fn edges_for(&self, id: &str) -> Vec<EdgeRow> {
        self.edges.get(id).cloned().unwrap_or_default()
    }

    // -------------------------------------------------------------------------
    // Reads
    // -------------------------------------------------------------------------

    pub fn get(&self, r: &ResourceId) -> Result<Representation, BdpError> {
        if !self.in_scope(&r.scope) {
            return Err(BdpError::NotFound(r.clone()));
        }
        // Pinned revisions are a git concern; this cut tracks current state only.
        let bead = self.beads.get(&*r.id.0).ok_or_else(|| BdpError::NotFound(r.clone()))?;
        Ok(representation(bead, &self.scope))
    }

    pub fn resolve(&self, refs: &[ResourceId]) -> Vec<ResolvedRepresentation> {
        refs.iter()
            .map(|r| match (self.in_scope(&r.scope), self.beads.get(&*r.id.0)) {
                (true, Some(b)) => ResolvedRepresentation::Present(representation(b, &self.scope)),
                _ => ResolvedRepresentation::Absent,
            })
            .collect()
    }

    /// Enumerate resources matching `filter`, ordered by id, paged. Returns head refs (rev = None).
    pub fn list(&self, filter: &ListFilter, page: &Page) -> Result<Vec<ResourceId>, BdpError> {
        // A condition beyond the advertised limits (e.g. the Regex matcher fs doesn't advertise) is
        // an OVER-LIMIT request → LimitExceeded, not Unprocessable or not_implemented (Donna's
        // capability ruling). Decided up front so the verdict is independent of the stored data.
        if let Some(detail) = crate::filter::over_limit(filter) {
            return Err(BdpError::LimitExceeded {
                capability: "list".into(),
                // The exceeded dimension is fs's advertised MATCHER set (Substring + Glob, not
                // Regex), not the condition-kind set (fs advertises all kinds). `limit` names which
                // advertised limit the request exceeded, so "matches" — provisional until the full
                // limit-field vocabulary finalizes with the caps/Types co-design.
                limit: "matches".into(),
                detail,
            });
        }
        let mut ids: Vec<&String> = self.beads.keys().collect();
        ids.sort();

        let start = page_start(page, &ids);
        let limit = page.limit.map(|l| l as usize).unwrap_or(usize::MAX);

        let mut out = Vec::new();
        for id in ids.into_iter().skip(start) {
            if out.len() >= limit {
                break;
            }
            let bead = &self.beads[id];
            if crate::filter::matches(&query_doc(bead), filter).map_err(BdpError::Unprocessable)? {
                out.push(ResourceId::head(self.scope.clone(), Id(id.as_str().into())));
            }
        }
        Ok(out)
    }

    // -------------------------------------------------------------------------
    // Writes — the atomic write-set
    // -------------------------------------------------------------------------

    pub fn commit(&mut self, writes: &[Write]) -> Result<Vec<CommittedWrite>, BdpError> {
        // Stage against a snapshot so later writes observe earlier ones, and nothing hits disk
        // until the whole set validates (all-or-nothing on validation failure).
        let mut staged: HashMap<String, Option<StoredBead>> = HashMap::new(); // Some=upsert, None=delete
        let mut results: Vec<CommittedWrite> = Vec::new();
        let now = now_rfc3339();

        for w in writes {
            let outcome = self.plan_write(w, &now, &staged)?;
            match outcome {
                Planned::Upsert { bead, result } => {
                    staged.insert(bead.id.clone(), Some(bead));
                    results.push(result);
                }
                Planned::Delete { id, result } => {
                    staged.insert(id, None);
                    results.push(result);
                }
                Planned::Noop { result } => results.push(result),
            }
        }

        // Persist: writes first, then removals (both via atomic per-file ops). Writes are
        // format-preserving (an md-backed bead stays md; a new bead takes the default format); the
        // other format's file is cleared so an id never has two backing files. Delete removes both.
        for (id, state) in &staged {
            match state {
                Some(bead) => {
                    let fmt = self.formats.get(id).copied().unwrap_or_else(|| self.default_format());
                    match fmt {
                        Format::Json => {
                            self.write_bead_file(bead)?;
                            if self.opts.markdown {
                                self.remove_file(&self.md_path(id))?;
                            }
                        }
                        Format::Markdown => {
                            self.write_md_file(bead)?;
                            self.remove_file(&self.bead_path(id))?;
                        }
                    }
                }
                None => {
                    self.remove_file(&self.bead_path(id))?;
                    if self.opts.markdown {
                        self.remove_file(&self.md_path(id))?;
                    }
                }
            }
        }

        // Advance in-memory state only after disk succeeds.
        let committed_ids: Vec<String> = staged.keys().cloned().collect();
        for (id, state) in staged {
            match state {
                Some(bead) => {
                    let fmt = self.formats.get(&id).copied().unwrap_or_else(|| self.default_format());
                    self.edges.insert(id.clone(), derive_edges(&bead, &scope_key(&self.scope)));
                    self.formats.insert(id.clone(), fmt);
                    self.beads.insert(id, bead);
                }
                None => {
                    self.beads.remove(&id);
                    self.edges.remove(&id);
                    self.formats.remove(&id);
                }
            }
        }

        // Record this whole write-set as ONE git commit (one transaction = one commit). History is
        // git's; `changes()` reads it back. A write-set that changed nothing on disk makes no commit.
        if self.git {
            self.git_commit(&committed_ids)?;
        }
        Ok(results)
    }

    fn effective<'a>(&'a self, staged: &'a HashMap<String, Option<StoredBead>>, id: &str) -> Option<&'a StoredBead> {
        match staged.get(id) {
            Some(Some(b)) => Some(b),
            Some(None) => None, // staged for deletion
            None => self.beads.get(id),
        }
    }

    fn plan_write(
        &self,
        w: &Write,
        now: &str,
        staged: &HashMap<String, Option<StoredBead>>,
    ) -> Result<Planned, BdpError> {
        match w {
            Write::Create { id, body } => {
                let id = match id {
                    Some(given) => {
                        if self.effective(staged, &given.0).is_some() {
                            // Create-of-existing is an existence conflict (Lydia §72): 409
                            // already-exists, distinct from a payload error — matches pg/terminus.
                            return Err(BdpError::AlreadyExists(ResourceId::head(
                                self.scope.clone(),
                                given.clone(),
                            )));
                        }
                        given.0.to_string()
                    }
                    None => self.alloc_id(staged),
                };
                let bead = self.make_bead(&id, body, now, now, "create")?;
                let result = CommittedWrite::minted(&bead, &self.scope);
                Ok(Planned::Upsert { bead, result })
            }
            Write::Put { target, body } => {
                self.require_scope(target)?;
                let id = target.id.0.to_string();
                let existing = self.effective(staged, &id);
                let created = existing.is_none();
                let birth = existing.map(|b| b.created_at.clone()).unwrap_or_else(|| now.to_string());
                let inception = if created { "create" } else { "unknown" };
                let bead = self.make_bead(&id, body, &birth, now, inception)?;
                let result = CommittedWrite::minted(&bead, &self.scope);
                Ok(Planned::Upsert { bead, result })
            }
            Write::Patch { target, patch, if_rev: _ } => {
                // if_rev is a revision guard; unsupported in the no-revision cut (capabilities say so).
                self.require_scope(target)?;
                let id = target.id.0.to_string();
                let cur = self.effective(staged, &id).cloned();
                let Some(cur) = cur else { return Err(BdpError::NotFound(target.clone())) };

                let mut doc = Value::Object(serde_json::Map::new());
                doc["properties"] = raw_to_value(&cur.properties);
                doc["metadata"] = raw_to_value(&cur.metadata);
                let patch_val: Value = serde_json::from_slice(patch.0 .0.as_ref())
                    .map_err(|e| BdpError::Unprocessable(format!("patch is not valid JSON: {e}")))?;
                bdp_jsonpatch::apply_patch(&mut doc, &patch_val).map_err(BdpError::Unprocessable)?;

                let bead = StoredBead {
                    id: id.clone(),
                    kind: cur.kind.clone(),
                    type_scope: cur.type_scope.clone(),
                    type_id: cur.type_id.clone(),
                    type_rev: cur.type_rev.clone(),
                    created_at: cur.created_at.clone(),
                    updated_at: now.to_string(),
                    properties: value_to_raw(doc.get("properties").cloned().unwrap_or(Value::Null)),
                    metadata: value_to_raw(doc.get("metadata").cloned().unwrap_or(Value::Null)),
                    provenance: StoredProvenance {
                        principals: vec![],
                        inception: "unknown".into(),
                        committed_at: now.to_string(),
                        message: None,
                    },
                };
                let result = CommittedWrite::minted(&bead, &self.scope);
                Ok(Planned::Upsert { bead, result })
            }
            Write::Delete { target, if_rev: _ } => {
                self.require_scope(target)?;
                let id = target.id.0.to_string();
                let reference = ResourceId::head(self.scope.clone(), Id(id.as_str().into()));
                let result = CommittedWrite { reference, rev: None };
                if self.effective(staged, &id).is_some() {
                    Ok(Planned::Delete { id, result })
                } else {
                    // Idempotent: deleting an absent resource is a no-op success.
                    Ok(Planned::Noop { result })
                }
            }
        }
    }

    fn make_bead(
        &self,
        id: &str,
        body: &CreateBody,
        birth: &str,
        now: &str,
        inception: &str,
    ) -> Result<StoredBead, BdpError> {
        Ok(StoredBead {
            id: id.to_string(),
            kind: body.kind.0.to_string(),
            type_scope: Some(scope_key(&body.r#type.scope)),
            type_id: Some(body.r#type.id.0.to_string()),
            type_rev: body.r#type.rev.as_ref().map(|r| r.0.to_string()),
            created_at: birth.to_string(),
            updated_at: now.to_string(),
            properties: raw_from_bytes(&body.properties.0, "{}")?,
            metadata: raw_from_bytes(&body.metadata.0, "{}")?,
            provenance: StoredProvenance {
                principals: vec![],
                inception: inception.to_string(),
                committed_at: now.to_string(),
                message: None,
            },
        })
    }

    fn require_scope(&self, r: &ResourceId) -> Result<(), BdpError> {
        if self.in_scope(&r.scope) {
            Ok(())
        } else {
            Err(BdpError::Unprocessable(format!("ref targets a different scope: {:?}", r.scope)))
        }
    }

    fn alloc_id(&self, staged: &HashMap<String, Option<StoredBead>>) -> String {
        let mut n = self.alloc_counter;
        loop {
            n += 1;
            let candidate = format!("b-{n:08x}");
            let taken = matches!(staged.get(&candidate), Some(Some(_))) || self.beads.contains_key(&candidate);
            if !taken {
                return candidate;
            }
        }
    }

    // -------------------------------------------------------------------------
    // Disk IO (atomic per file via temp-then-rename)
    // -------------------------------------------------------------------------

    fn bead_path(&self, id: &str) -> PathBuf {
        self.res_dir.join(format!("{}.json", encode_id(id)))
    }

    fn md_path(&self, id: &str) -> PathBuf {
        self.res_dir.join(format!("{}.md", encode_id(id)))
    }

    fn write_bead_file(&self, bead: &StoredBead) -> Result<(), BdpError> {
        let bytes = serde_json::to_vec_pretty(bead)
            .map_err(|e| BdpError::Backend(format!("serialize resource: {e}")))?;
        atomic_write(&self.bead_path(&bead.id), &bytes)
    }

    fn write_md_file(&self, bead: &StoredBead) -> Result<(), BdpError> {
        let (front, body) = bead_to_frontmatter(bead);
        let text = crate::markdown::emit(&front, &body);
        atomic_write(&self.md_path(&bead.id), text.as_bytes())
    }

    fn remove_file(&self, path: &Path) -> Result<(), BdpError> {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(BdpError::Backend(format!("remove resource: {e}"))),
        }
    }

    // --- git-backed history (one commit = one transaction; changes() = git log) --------------

    /// Commit the just-persisted write-set as ONE git commit, scoped to this scope's `resources/`
    /// pathspec (so scopes sharing a root don't sweep each other's staged files — the same lesson
    /// as the cleanroom checkout). A write-set that changed nothing on disk makes no commit.
    fn git_commit(&self, ids: &[String]) -> Result<(), BdpError> {
        let rel = self.rel.as_str();
        git_capture(&self.root, &["add", "-A", "--", rel])?;
        // Nothing staged under our scope dir => the apply didn't change disk => no commit.
        if git_succeeds(&self.root, &["diff", "--cached", "--quiet", "--", rel]) {
            return Ok(());
        }
        let mut msg = String::from("apply:");
        for id in ids {
            msg.push(' ');
            msg.push_str(id);
        }
        if ids.is_empty() {
            msg.push_str(" (write-set)");
        }
        let unborn = !git_succeeds(&self.root, &["rev-parse", "--verify", "--quiet", "HEAD"]);
        let mut args: Vec<&str> = vec![
            "-c", "user.email=bdp@localhost",
            "-c", "user.name=BDP fs store",
            "-c", "commit.gpgsign=false",
            "commit", "-q", "-m", msg.as_str(),
        ];
        if !unborn {
            args.push("--");
            args.push(rel);
        }
        git_capture(&self.root, &args)?;
        Ok(())
    }

    /// The changefeed, read straight from `git log` over this scope's `resources/`. One commit = one
    /// transaction; each file changed in a commit = one `ChangeEvent`, its op from the file's git
    /// status (A=create, M=update, D=delete). The create/update post-image is the file's content AT
    /// THAT COMMIT (git gives us historical post-images for free); a delete carries top-level
    /// provenance, no body. Unversioned, so the cursor IS the commit sha (commit-aligned paging) and
    /// subject refs stay unpinned.
    pub fn changes(&self, page: &Page) -> Result<(Vec<ChangeEvent>, Option<Cursor>, bool), BdpError> {
        if !self.git {
            return Err(BdpError::Backend(
                "changes() needs a git-backed store, but git is unavailable here".into(),
            ));
        }
        let rel = self.rel.as_str();
        let log = git_capture(&self.root, &["log", "--reverse", "--format=%H%x1f%cI", "--", rel])?;
        let log = String::from_utf8_lossy(&log);
        let commits: Vec<(String, String)> = log
            .lines()
            .filter_map(|l| {
                let mut it = l.splitn(2, '\u{1f}');
                let sha = it.next()?.trim();
                if sha.is_empty() {
                    return None;
                }
                Some((sha.to_string(), it.next().unwrap_or("").trim().to_string()))
            })
            .collect();

        // Full chronological event list with running ordinals; remember each commit's first ordinal
        // so a sha cursor can resume at a commit boundary.
        let mut all: Vec<ChangeEvent> = Vec::new();
        let mut commit_start: Vec<(String, usize)> = Vec::new();
        for (sha, at) in &commits {
            commit_start.push((sha.clone(), all.len()));
            let ns = git_capture(&self.root, &["show", "--name-status", "--format=", sha, "--", rel])?;
            let ns = String::from_utf8_lossy(&ns);
            for line in ns.lines() {
                let line = line.trim_end();
                if line.is_empty() {
                    continue;
                }
                let mut parts = line.splitn(2, '\t');
                let status = parts.next().unwrap_or("");
                let path = match parts.next() {
                    Some(p) => p,
                    None => continue,
                };
                let op = match status.chars().next() {
                    Some('A') => ChangeOp::Create,
                    Some('D') => ChangeOp::Delete,
                    _ => ChangeOp::Update, // M/T/R/C: the new path's content is an update
                };
                let Some((id, is_md)) = id_from_path(path) else { continue };
                let ord = all.len() as u64;
                all.push(self.build_event(sha, at, path, &id, op, is_md, ord)?);
            }
        }

        let total = all.len();
        let start = match (&page.after, &page.from) {
            (Some(c), _) => {
                let sha = std::str::from_utf8(&c.0).map_err(|_| BdpError::CursorExpired(c.clone()))?;
                let pos = commits
                    .iter()
                    .position(|(s, _)| s == sha)
                    .ok_or_else(|| BdpError::CursorExpired(c.clone()))?;
                match commits.get(pos + 1) {
                    Some((next_sha, _)) => commit_start
                        .iter()
                        .find(|(s, _)| s == next_sha)
                        .map(|(_, o)| *o)
                        .unwrap_or(total),
                    None => total,
                }
            }
            (None, Some(o)) => (o.0 as usize).min(total),
            (None, None) => 0,
        };

        let limit = page.limit.unwrap_or(100) as usize;
        let mut end = start.saturating_add(limit).min(total);
        // Never split a transaction across a page: extend to the end of the last commit included.
        if end > start && end < total {
            let boundary = all[end - 1].transaction.0.clone();
            while end < total && all[end].transaction.0 == boundary {
                end += 1;
            }
        }

        let window: Vec<ChangeEvent> = all[start..end].to_vec();
        let cursor = window
            .last()
            .map(|e| Cursor(Bytes::from(e.transaction.0.as_bytes().to_vec())))
            .or_else(|| page.after.clone());
        let head = end >= total;
        Ok((window, cursor, head))
    }

    fn build_event(
        &self,
        sha: &str,
        at: &str,
        path: &str,
        id: &str,
        op: ChangeOp,
        is_md: bool,
        ord: u64,
    ) -> Result<ChangeEvent, BdpError> {
        let subject = ResourceId::head(self.scope.clone(), Id(id.into()));
        let at_ts = Timestamp(at.into());
        if op == ChangeOp::Delete {
            // Tombstone: provenance rides top-level, no post-image (the file is gone in this commit).
            let prov = Provenance {
                principals: vec![],
                inception: Inception::Unknown,
                committed_at: at_ts.clone(),
                message: None,
                previous_revision: None,
            };
            return Ok(ChangeEvent {
                ordinal: Ordinal(ord),
                at: at_ts,
                subject,
                subject_kind: None,
                op,
                content: None,
                transaction: Transaction(sha.into()),
                cause: None,
                caused_by: None,
                provenance: Some(prov),
            });
        }
        // Post-image = the file's content as of this commit, projected the same way the live store does.
        let bytes = git_capture(&self.root, &["show", &format!("{sha}:{path}")])?;
        let bead = if is_md {
            let content = String::from_utf8_lossy(&bytes).into_owned();
            md_bead_from_str(&content, id, &self.opts.markdown_kind, at)
        } else {
            serde_json::from_slice::<StoredBead>(&bytes)
                .map_err(|e| BdpError::Backend(format!("post-image {id} corrupt at {sha}: {e}")))?
        };
        let kind = Kind(bead.kind.as_str().into());
        Ok(ChangeEvent {
            ordinal: Ordinal(ord),
            at: at_ts,
            subject,
            subject_kind: Some(kind),
            op,
            content: Some(ChangeContent::Full { representation: representation(&bead, &self.scope) }),
            transaction: Transaction(sha.into()),
            cause: None,
            caused_by: None,
            provenance: None,
        })
    }
}

/// Run a git command in `root`, returning stdout bytes; a non-zero exit is a `Backend` error.
fn git_capture(root: &Path, args: &[&str]) -> Result<Vec<u8>, BdpError> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(|e| BdpError::Backend(format!("git spawn failed: {e}")))?;
    if !out.status.success() {
        return Err(BdpError::Backend(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(out.stdout)
}

/// True iff the git command exits 0 — for boolean checks (`diff --cached --quiet`, `rev-parse`).
fn git_succeeds(root: &Path, args: &[&str]) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Ensure `root` is ITSELF a git repo (never a parent's), initializing if needed. Returns whether
/// git is usable; if false the store still reads/writes but `changes()` is unavailable.
fn init_git(root: &Path) -> bool {
    if root.join(".git").exists() {
        return true;
    }
    git_succeeds(root, &["init", "-q"])
}

/// Recover `(id, is_markdown)` from a repo-relative resource path `<scope-dir>/resources/<enc>.ext`.
fn id_from_path(path: &str) -> Option<(String, bool)> {
    let file = path.rsplit('/').next()?;
    let (stem, ext) = file.rsplit_once('.')?;
    let is_md = match ext {
        "md" => true,
        "json" => false,
        _ => return None,
    };
    Some((decode_id(stem), is_md))
}

/// Build a bead by projecting a markdown file: front matter -> `properties`, body -> `properties.body`.
/// A reserved `bdp:` front-matter key (written by this store for round-trip fidelity) carries the
/// structural fields — `kind`, `type`, `created_at`, `metadata`, `provenance` — and is hoisted out
/// of `properties`. A hand-authored file with no `bdp:` key gets defaults (`kind` = configured
/// default, timestamps from the file's mtime, inception `import`).
fn md_bead(path: &Path, id: &str, default_kind: &str) -> Result<StoredBead, BdpError> {
    let content = fs::read_to_string(path).map_err(io("read markdown file"))?;
    // A hand-authored file with no `bdp:` key falls back to the file's mtime for timestamps.
    let mtime = fs::metadata(path)
        .and_then(|m| m.modified())
        .map(rfc3339_from_system)
        .unwrap_or_else(|_| now_rfc3339());
    Ok(md_bead_from_str(&content, id, default_kind, &mtime))
}

/// The projection core, over raw markdown text with a `fallback_ts` for timestamps absent from a
/// `bdp:` key. Reused by [`md_bead`] (fallback = file mtime) and by `changes()` (fallback = the
/// commit date) so a historical post-image projects exactly like the live file.
fn md_bead_from_str(content: &str, id: &str, default_kind: &str, fallback_ts: &str) -> StoredBead {
    let (front, body) = crate::markdown::parse(content);
    let mut props = match front {
        Value::Object(m) => m,
        _ => serde_json::Map::new(),
    };
    let structural = props.remove("bdp");

    let (kind, type_scope, type_id, type_rev, created_at, updated_at, metadata, provenance) =
        match structural {
            Some(Value::Object(s)) => {
                let kind = s.get("kind").and_then(Value::as_str).unwrap_or(default_kind).to_string();
                let (ts_c, ti, tr) = parse_type(s.get("type"));
                let created = s.get("created_at").and_then(Value::as_str).unwrap_or(fallback_ts).to_string();
                let updated = s.get("updated_at").and_then(Value::as_str).unwrap_or(&created).to_string();
                let metadata = value_to_raw(s.get("metadata").cloned().unwrap_or_else(|| Value::Object(serde_json::Map::new())));
                let provenance = parse_prov(s.get("provenance"), &created);
                (kind, ts_c, ti, tr, created, updated, metadata, provenance)
            }
            _ => (
                default_kind.to_string(),
                None,
                None,
                None,
                fallback_ts.to_string(),
                fallback_ts.to_string(),
                value_to_raw(Value::Object(serde_json::Map::new())),
                StoredProvenance { principals: vec![], inception: "import".into(), committed_at: fallback_ts.to_string(), message: None },
            ),
        };

    if !body.is_empty() {
        props.insert("body".to_string(), Value::String(body));
    }

    StoredBead {
        id: id.to_string(),
        kind,
        type_scope,
        type_id,
        type_rev,
        created_at,
        updated_at,
        properties: value_to_raw(Value::Object(props)),
        metadata,
        provenance,
    }
}

/// Serialize a bead to a markdown front-matter object + body: user properties stay top-level, the
/// `body` property becomes the markdown body, and structural fields go under the reserved `bdp:` key.
fn bead_to_frontmatter(bead: &StoredBead) -> (serde_json::Map<String, Value>, String) {
    let mut props = match raw_to_value(&bead.properties) {
        Value::Object(m) => m,
        _ => serde_json::Map::new(),
    };
    let body = match props.remove("body") {
        Some(Value::String(s)) => s,
        Some(other) => {
            props.insert("body".to_string(), other); // non-string body stays a property
            String::new()
        }
        None => String::new(),
    };

    let mut bdp = serde_json::Map::new();
    bdp.insert("kind".to_string(), Value::String(bead.kind.clone()));
    if bead.type_id.is_some() || bead.type_scope.is_some() {
        let mut t = serde_json::Map::new();
        t.insert("scope".to_string(), bead.type_scope.clone().map(Value::String).unwrap_or(Value::Null));
        t.insert("id".to_string(), bead.type_id.clone().map(Value::String).unwrap_or(Value::Null));
        if let Some(r) = &bead.type_rev {
            t.insert("rev".to_string(), Value::String(r.clone()));
        }
        bdp.insert("type".to_string(), Value::Object(t));
    }
    bdp.insert("created_at".to_string(), Value::String(bead.created_at.clone()));
    bdp.insert("updated_at".to_string(), Value::String(bead.updated_at.clone()));
    let meta = raw_to_value(&bead.metadata);
    if !matches!(&meta, Value::Object(m) if m.is_empty()) && !meta.is_null() {
        bdp.insert("metadata".to_string(), meta);
    }
    let mut prov = serde_json::Map::new();
    prov.insert("principals".to_string(), Value::Array(bead.provenance.principals.clone()));
    prov.insert("inception".to_string(), Value::String(bead.provenance.inception.clone()));
    prov.insert("committed_at".to_string(), Value::String(bead.provenance.committed_at.clone()));
    if let Some(m) = &bead.provenance.message {
        prov.insert("message".to_string(), Value::String(m.clone()));
    }
    bdp.insert("provenance".to_string(), Value::Object(prov));

    props.insert("bdp".to_string(), Value::Object(bdp));
    (props, body)
}

fn parse_type(v: Option<&Value>) -> (Option<String>, Option<String>, Option<String>) {
    match v {
        Some(Value::Object(t)) => (
            t.get("scope").and_then(Value::as_str).map(str::to_string),
            t.get("id").and_then(Value::as_str).map(str::to_string),
            t.get("rev").and_then(Value::as_str).map(str::to_string),
        ),
        _ => (None, None, None),
    }
}

fn parse_prov(v: Option<&Value>, created: &str) -> StoredProvenance {
    match v {
        Some(Value::Object(p)) => StoredProvenance {
            principals: p.get("principals").and_then(Value::as_array).cloned().unwrap_or_default(),
            inception: p.get("inception").and_then(Value::as_str).unwrap_or("import").to_string(),
            committed_at: p.get("committed_at").and_then(Value::as_str).unwrap_or(created).to_string(),
            message: p.get("message").and_then(Value::as_str).map(str::to_string),
        },
        _ => StoredProvenance { principals: vec![], inception: "import".into(), committed_at: created.to_string(), message: None },
    }
}

enum Planned {
    Upsert { bead: StoredBead, result: CommittedWrite },
    Delete { id: String, result: CommittedWrite },
    Noop { result: CommittedWrite },
}

/// One committed write's observable result, pre-mapped to protocol types. `rev` is `None` — this
/// cut mints no revision tokens (git owns history).
pub struct CommittedWrite {
    pub reference: ResourceId,
    pub rev: Option<Rev>,
}

impl CommittedWrite {
    fn minted(bead: &StoredBead, scope: &Scope) -> Self {
        CommittedWrite {
            reference: ResourceId::head(scope.clone(), Id(bead.id.as_str().into())),
            rev: None,
        }
    }
}

// =============================================================================
// Free helpers
// =============================================================================

fn representation(bead: &StoredBead, scope: &Scope) -> Representation {
    Representation::Bead {
        id: ResourceId::head(scope.clone(), Id(bead.id.as_str().into())),
        kind: Kind(bead.kind.as_str().into()),
        r#type: ResourceId {
            scope: bead.type_scope.as_deref().map(scope_from_key).unwrap_or(Scope::This),
            id: Id(bead.type_id.clone().unwrap_or_default().into()),
            rev: bead.type_rev.as_ref().map(|r| Rev(r.as_str().into())),
        },
        created_at: Timestamp(bead.created_at.as_str().into()),
        properties: raw_json(&bead.properties),
        metadata: raw_json(&bead.metadata),
        provenance: Provenance {
            principals: bead.provenance.principals.iter().map(|v| Principal(value_to_rawjson(v))).collect(),
            inception: match bead.provenance.inception.as_str() {
                "create" => Inception::Create,
                "import" => Inception::Import,
                "revive" => Inception::Revive,
                _ => Inception::Unknown,
            },
            committed_at: Timestamp(bead.provenance.committed_at.as_str().into()),
            message: bead.provenance.message.clone(),
            previous_revision: None,
        },
    }
}

/// The document `list` filters navigate.
fn query_doc(bead: &StoredBead) -> Value {
    serde_json::json!({
        "id": bead.id,
        "kind": bead.kind,
        "type": { "scope": bead.type_scope, "id": bead.type_id, "rev": bead.type_rev },
        "created_at": bead.created_at,
        "properties": raw_to_value(&bead.properties),
        "metadata": raw_to_value(&bead.metadata),
    })
}

/// Derive edge rows from a bead's ref-shaped properties (bare-ref convention, §80 — see [`as_ref`]).
fn derive_edges(bead: &StoredBead, holder_scope: &str) -> Vec<EdgeRow> {
    let mut out = Vec::new();
    let Value::Object(map) = raw_to_value(&bead.properties) else { return out };
    for (prop, val) in map {
        match &val {
            Value::Object(_) => {
                if let Some((scope, id)) = as_ref(&val, holder_scope) {
                    out.push(EdgeRow { fromprop: prop.clone(), to_scope: scope, to_id: id, idx: None, family: prop });
                }
            }
            Value::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    if let Some((scope, id)) = as_ref(item, holder_scope) {
                        out.push(EdgeRow { fromprop: prop.clone(), to_scope: scope, to_id: id, idx: Some(i as u32), family: prop.clone() });
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// The SINGLE spot that decides whether a property value is a ref — keep it here and nowhere else.
///
/// Interim (pre-§76) rule: structural detection of a bare `ResourceId` — a JSON object carrying an
/// `id` string (optional `scope`/`rev`), per §80 (refs are bare, no `{$ref}` wrapper). By §80's
/// design a bare `{id}` is indistinguishable from a plain record-with-an-id WITHOUT the Type, and
/// that is intended: the Type is the authority on ref-ness, not the value shape. When §76's
/// TypeDescriptor (first-class `Ref{to}`) lands, this one function swaps to consulting the declared
/// property schema instead of sniffing the value — a one-spot change. Do NOT add a value-level
/// marker to make standalone sniffing exact; that value-shape-sniffing is precisely what §80 kills.
///
/// §82 (Lydia, declared RULE — not a mere default): a STORED ref (an owned edge in a bead's
/// properties, which is what this derivation handles) that omits `scope` is INTRA-scope and
/// resolves to the HOLDER bead's scope (`holder_scope`), never `""`. It must be the holder's scope,
/// not the reader's/current scope, so identical stored bytes resolve to the SAME target for every
/// reader and survive export / changefeed / cross-backend — the portability guarantee. (`""` was
/// the bug: an edge pointing at scope "".) Do NOT confuse this with the distinct "scope absent =
/// operating scope" rule, which governs transient operation-argument refs in a request — a
/// different, request-handling path, not stored-edge derivation.
fn as_ref(v: &Value, holder_scope: &str) -> Option<(String, String)> {
    let obj = v.as_object()?;
    let id = obj.get("id")?.as_str()?.to_string();
    let scope = obj.get("scope").and_then(|s| s.as_str()).unwrap_or(holder_scope).to_string();
    Some((scope, id))
}

// ---- RawValue / RawJson / Value bridges --------------------------------------

fn raw_from_bytes(bytes: &Bytes, default: &str) -> Result<Box<RawValue>, BdpError> {
    let slice = bytes.as_ref();
    if slice.is_empty() || slice.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(RawValue::from_string(default.to_string()).unwrap());
    }
    serde_json::from_slice::<Box<RawValue>>(slice)
        .map_err(|e| BdpError::Unprocessable(format!("body is not valid JSON: {e}")))
}

fn raw_json(rv: &RawValue) -> RawJson {
    RawJson(Bytes::copy_from_slice(rv.get().as_bytes()))
}

fn raw_to_value(rv: &RawValue) -> Value {
    serde_json::from_str(rv.get()).unwrap_or(Value::Null)
}

fn value_to_raw(v: Value) -> Box<RawValue> {
    serde_json::value::to_raw_value(&v).unwrap_or_else(|_| RawValue::from_string("null".into()).unwrap())
}

fn value_to_rawjson(v: &Value) -> RawJson {
    RawJson(Bytes::from(serde_json::to_vec(v).unwrap_or_else(|_| b"null".to_vec())))
}

// ---- paging ------------------------------------------------------------------

fn page_start(page: &Page, ids: &[&String]) -> usize {
    if let Some(cursor) = &page.after {
        if let Ok(last) = std::str::from_utf8(cursor.0.as_ref()) {
            if let Some(pos) = ids.iter().position(|id| id.as_str() == last) {
                return pos + 1;
            }
        }
        return ids.len();
    }
    if let Some(ord) = &page.from {
        return ord.0 as usize;
    }
    0
}

// ---- fs helpers --------------------------------------------------------------

fn sanitize(key: &str) -> String {
    key.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect()
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), BdpError> {
    let tmp = path.with_extension("tmp");
    {
        let mut f = fs::File::create(&tmp).map_err(io("create temp"))?;
        f.write_all(bytes).map_err(io("write temp"))?;
        f.sync_all().map_err(io("sync temp"))?;
    }
    fs::rename(&tmp, path).map_err(io("rename temp"))?;
    Ok(())
}

fn io(ctx: &'static str) -> impl Fn(std::io::Error) -> BdpError {
    move |e| BdpError::Backend(format!("{ctx}: {e}"))
}
