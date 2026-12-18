//! Single-principal GitHub experiment. The test double accepts only a
//! loopback port. Live mode pins the GitHub host, repo ID, name and owner.
use super::*;
use std::{fs, io::Write, net::Ipv4Addr, path::PathBuf};

#[path = "issue_sync.rs"]
mod issue_sync;
#[path = "relationships.rs"]
mod relationships;
// A live binary can target only its compiled-in synthetic repository.
// No writable target is configured in ordinary builds.
fn owner_id() -> u64 {
    option_env!("BDP_SYNC_OWNER_ID").and_then(|v| v.parse().ok()).unwrap_or(0)
}
fn owner_login() -> &'static str {
    option_env!("BDP_SYNC_REPOSITORY").and_then(|v| v.split_once('/')).map_or("fixture-owner", |(owner, _)| owner)
}
const MARKER: &str = "[bdp-sync] ";
enum Endpoint {
    #[cfg(test)]
    Loopback(u16),
    Live(&'static str),
}

struct IssueSync {
    http: reqwest::Client,
    endpoint: Endpoint,
    repo_id: u64,
    journal: PathBuf,
}

fn refuse(status: u16, code: &'static str) -> BdpError {
    BdpError::Upstream {
        status,
        code,
        title: code.into(),
        detail: None,
        extensions: RawJson("{}".into()),
    }
}
fn unsupported() -> BdpError {
    refuse(501, "capability-not-supported")
}
fn io_error(_: std::io::Error) -> BdpError {
    fail("journal unavailable")
}

impl IssueSync {
    fn live_mode(&self) -> bool {
        matches!(self.endpoint, Endpoint::Live(_))
    }

    async fn source(&self, write: bool) -> Result<Github, BdpError> {
        let base = match self.endpoint {
            #[cfg(test)]
            Endpoint::Loopback(port) => format!("http://127.0.0.1:{port}"),
            Endpoint::Live(_) => "https://api.github.com".to_string(),
        };
        let response = self
            .http
            .get(format!("{base}/repositories/{}", self.repo_id))
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|_| fail("repository unavailable"))?;
        let repo: Value = serde_json::from_slice(
            &response
                .bytes()
                .await
                .map_err(|_| fail("repository response lost"))?,
        )
        .map_err(|_| fail("invalid repository"))?;
        if repo["id"] != self.repo_id {
            return Err(fail("repository identity changed"));
        }
        if repo["permissions"]["pull"] != true || (write && repo["permissions"]["push"] != true) {
            return Err(refuse(403, "forbidden"));
        }
        let name = repo["full_name"]
            .as_str()
            .ok_or_else(|| fail("repository name unavailable"))?;
        #[allow(irrefutable_let_patterns)] // The other arm exists only in tests.
        if let Endpoint::Live(expected) = self.endpoint {
            if name != expected
                || repo["owner"]["id"] != owner_id()
                || repo["private"] != true
                || repo["archived"] != false
                || repo["has_issues"] != true
                || repo["url"] != format!("{base}/repos/{expected}")
            {
                return Err(fail("live repository identity or access changed"));
            }
        }
        Github::new(name).map_err(|_| fail("invalid repository name"))?;
        Ok(Github {
            http: self.http.clone(),
            repo: format!("{base}/repos/{name}"),
        })
    }
    fn file(&self, key: &[u8; 32], kind: &str) -> PathBuf {
        let id: String = key.iter().map(|n| format!("{n:02x}")).collect();
        self.journal.join(format!("{id}.{kind}"))
    }
    // Link a fully flushed file without replacing another process's claim.
    fn publish(&self, key: &[u8; 32], kind: &str, data: &[u8]) -> Result<bool, BdpError> {
        let tmp = self.file(
            key,
            &format!(
                "{}-{}-{:?}",
                kind,
                std::process::id(),
                std::thread::current().id()
            ),
        );
        let mut f = fs::File::create_new(&tmp).map_err(io_error)?;
        f.write_all(data)
            .and_then(|_| f.sync_all())
            .map_err(io_error)?;
        let result = fs::hard_link(&tmp, self.file(key, kind));
        fs::remove_file(tmp).map_err(io_error)?;
        fs::File::open(&self.journal)
            .and_then(|dir| dir.sync_all())
            .map_err(io_error)?;
        match result {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
            Err(e) => Err(io_error(e)),
        }
    }
}

fn normalize(r: &mut Resource) -> Result<(), BdpError> {
    if r.r#type.0.as_ref() != "github/issue" {
        return Ok(());
    }
    let mut v: Value = serde_json::from_slice(&r.body.0).map_err(|_| fail("invalid issue"))?;
    let native = v.clone();
    v["description"] = native["body"].clone();
    v["status"] = native["state"].clone();
    v["labels"] = Value::Array(
        native["labels"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|l| l["name"].clone())
            .collect(),
    );
    let mut writable = vec!["title", "description", "status", "labels"];
    if native["assignees"].as_array().is_some_and(|a| a.len() > 1) {
        v.as_object_mut().unwrap().remove("assignee");
    } else {
        v["assignee"] = native["assignees"][0]["login"].clone();
        writable.push("assignee");
    }
    v["syncSupport"] = json!({"merge":writable,"createStatus":["open"],"unsupported":["priority","type"],"atomicGuard":false,"labelMode":"existing-only","assignable":[owner_login()]});
    v["native"] = native;
    r.body = RawJson(v.to_string().into());
    Ok(())
}

fn native_fields(fields: &Value, create: bool) -> Result<Value, BdpError> {
    let mut out = json!({});
    for (key, v) in fields.as_object().ok_or_else(unsupported)? {
        match key.as_str() {
            "description" if fields.get("body").is_none() && (v.is_null() || v.is_string()) => {
                out["body"] = v.clone()
            }
            "status"
                if fields.get("state").is_none() && (v == "open" || (!create && v == "closed")) =>
            {
                if !create {
                    out["state"] = v.clone()
                }
            }
            "assignee" if v.is_null() || v == owner_login() => {
                out["assignees"] = if v.is_null() { json!([]) } else { json!([v]) }
            }
            "labels"
                if v.as_array().is_some_and(|a| {
                    a.len() <= 100
                        && a.iter().all(|n| {
                            n.is_string()
                                && !n.as_str().unwrap().contains('@')
                                && a.iter().filter(|s| *s == n).count() == 1
                        })
                }) =>
            {
                out["labels"] = v.clone()
            }
            "title"
                if v.as_str().is_some_and(|s| {
                    !s.is_empty() && s.chars().count() <= 255 && !s.contains(['\n', '\r'])
                }) =>
            {
                out[key] = v.clone()
            }
            "body" if v.is_string() || v.is_null() => out[key] = v.clone(),
            "state" if !create && (v == "open" || v == "closed") => out[key] = v.clone(),
            _ => return Err(unsupported()),
        }
    }
    Ok(out)
}

impl BdpScope for IssueSync {
    fn operations(&self) -> Vec<OperationDecl> {
        let mut ops = relationships::operations(self.live_mode());
        ops.extend(issue_sync::operations());
        ops
    }
    fn discovery_identity(&self) -> Option<String> {
        Some(format!("urn:github:repository:{}", self.repo_id))
    }
    fn external_core_writer(&self) -> bool {
        true
    }
    fn capabilities(&self) -> Vec<PrimitiveCapabilities> {
        caps(100)
    }
    fn scope_capabilities(&self) -> ScopeCapabilities {
        scope_caps()
    }
    async fn get(
        &self,
        id: &ResourceId,
        sel: Option<&Selector>,
    ) -> Result<BdpResult<Resource>, BdpError> {
        let mut res = Tracker::github(self.source(false).await?)
            .get(id, sel)
            .await?;
        if let Some(row) = &mut res.value {
            normalize(row)?;
        }
        Ok(res)
    }
    async fn list(
        &self,
        f: &Filter,
        sel: Option<&Selector>,
        page: Page,
    ) -> Result<BdpResult<Vec<Resource>>, BdpError> {
        let mut res = Tracker::github(self.source(false).await?)
            .list(f, sel, page)
            .await?;
        for row in res.value.iter_mut().flatten() {
            normalize(row)?;
        }
        Ok(res)
    }
    async fn reserve_external(
        &self,
        key: &[u8; 32],
        fingerprint: &[u8; 32],
        op: &str,
        a: &Value,
    ) -> Result<CallReservation, BdpError> {
        self.source(true).await?;
        if let Some(member) = op.strip_prefix(issue_sync::PREFIX) {
            issue_sync::validate(member, a, self.live_mode())?;
        } else if let Some(member) = op.strip_prefix(relationships::PREFIX) {
            relationships::validate(member, a, self.live_mode())?;
        } else {
            let create = op.ends_with("/create");
            let allowed = if create {
                ["type", "body"]
            } else {
                ["target", "body"]
            };
            if a.as_object()
                .unwrap()
                .keys()
                .any(|k| !allowed.contains(&k.as_str()))
            {
                return Err(unsupported());
            }
            if create && a["type"] != "github/issue" {
                return Err(unsupported());
            }
            if !create
                && (a["body"]["kind"] != "merge"
                    || !a["target"]["id"].as_str().is_some_and(|s| {
                        s.parse::<u64>().is_ok_and(|n| n > 0 && n.to_string() == s)
                    }))
            {
                return Err(unsupported());
            }
            let fields = if create {
                &a["body"]
            } else {
                &a["body"]["value"]
            };
            let obj = fields.as_object().ok_or_else(unsupported)?;
            if obj.is_empty() || (create && !fields["title"].is_string()) {
                return Err(unsupported());
            }
            native_fields(fields, create)?;
            if self.live_mode() {
                if fields
                    .get("title")
                    .is_some_and(|v| !v.as_str().unwrap().starts_with(MARKER))
                    || obj
                        .values()
                        .filter_map(Value::as_str)
                        .any(|s| s.contains('@'))
                {
                    return Err(refuse(400, "invalid-parameter"));
                }
            }
        }
        if self.publish(key, "intent", fingerprint)? {
            return Ok(CallReservation::Reserved);
        }
        if fs::read(self.file(key, "intent")).map_err(io_error)? != fingerprint {
            return Err(refuse(400, "invalid-parameter"));
        }
        match fs::read(self.file(key, "reply")) {
            Ok(bytes) => Ok(CallReservation::Existing(Some(RawJson(bytes.into())))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Ok(CallReservation::Existing(None))
            }
            Err(e) => Err(io_error(e)),
        }
    }
    async fn finish_call(&self, key: &[u8; 32], record: RawJson) -> Result<(), BdpError> {
        if !self.publish(key, "reply", &record.0)? {
            return Err(fail("conflicting settled reply"));
        }
        Ok(())
    }
    async fn call(
        &self,
        op: &ResourceId,
        request: Request,
    ) -> Result<BdpResult<CallReply>, BdpError> {
        let a = Value::Object(named_arguments(&request.0.0)?);
        if let Some(member) = op.id.0.strip_prefix(issue_sync::PREFIX) {
            let value = self.issue_sync(member, &a).await?;
            return Ok(BdpResult::ok(CallReply::bare(
                bdp_protocol::stdlib::success(&value),
            )));
        }
        if let Some(member) = op.id.0.strip_prefix(relationships::PREFIX) {
            let result = self.relationship(member, &a).await?;
            return Ok(BdpResult::ok(CallReply::bare(
                bdp_protocol::stdlib::success(&result),
            )));
        }
        if !matches!(
            op.id.0.as_ref(),
            "sys/packages/core/create" | "sys/packages/core/update"
        ) {
            return Err(unsupported());
        }
        let rep = self.write_issue(&a, op.id.0.ends_with("/create")).await?;
        Ok(BdpResult::ok(CallReply::bare(
            bdp_protocol::stdlib::success(&rep),
        )))
    }
}
impl IssueSync {
    async fn write_issue(&self, a: &Value, creating: bool) -> Result<Value, BdpError> {
        let source = self.source(true).await?;
        let route = if self.live_mode() {
            format!("https://api.github.com/repositories/{}", self.repo_id)
        } else {
            source.repo.clone()
        };
        let (req, fields) = if creating {
            (self.http.post(format!("{route}/issues")), &a["body"])
        } else {
            let id = a["target"]["id"].as_str().ok_or_else(unsupported)?;
            let (row, _) = source.read(&format!("/{id}")).await?;
            if self.live_mode() {
                source.resource(&row)?;
                let number = id.parse::<u64>().map_err(|_| unsupported())?;
                let known = fs::read_to_string(self.journal.join(format!("synthetic-{number}")))
                    .map_err(|_| refuse(403, "forbidden"))?;
                if row["number"] != number
                    || row["user"]["id"] != owner_id()
                    || row["id"].to_string() != known
                    || !row["title"].as_str().is_some_and(|v| v.starts_with(MARKER))
                {
                    return Err(refuse(403, "forbidden"));
                }
                self.source(true).await?;
            }
            if a["body"]["value"].get("assignee").is_some()
                && row["assignees"].as_array().is_some_and(|a| a.len() > 1)
            {
                return Err(unsupported());
            }
            if !row["pull_request"].is_null() {
                return Err(unsupported());
            }
            (
                self.http.patch(format!("{route}/issues/{id}")),
                &a["body"]["value"],
            )
        };
        let fields = native_fields(fields, creating)?;
        if let Some(labels) = fields["labels"].as_array() {
            let response = self
                .http
                .get(format!("{route}/labels?per_page=100"))
                .send()
                .await
                .and_then(|r| r.error_for_status())
                .map_err(|_| fail("label inventory unavailable"))?;
            let known: Vec<Value> = serde_json::from_slice(
                &response
                    .bytes()
                    .await
                    .map_err(|_| fail("label read failed"))?,
            )
            .map_err(|_| fail("invalid labels"))?;
            if !labels.iter().all(|l| known.iter().any(|k| k["name"] == *l)) {
                return Err(unsupported());
            }
        }
        let response = req
            .header("content-type", "application/json")
            .body(fields.to_string())
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|_| fail("upstream result unknown"))?;
        let row: Value =
            serde_json::from_slice(&response.bytes().await.map_err(|_| fail("lost reply"))?)
                .map_err(|_| fail("invalid upstream reply"))?;
        let mut resource = source.resource(&row)?;
        if self.live_mode() && creating {
            let number = row["number"]
                .as_u64()
                .ok_or_else(|| fail("no issue number"))?;
            let upstream = row["id"]
                .as_u64()
                .ok_or_else(|| fail("no issue identity"))?;
            if row["user"]["id"] != owner_id()
                || !row["pull_request"].is_null()
                || row["title"] != fields["title"]
            {
                return Err(fail("unexpected created issue"));
            }
            let mut file = fs::File::create_new(self.journal.join(format!("synthetic-{number}")))
                .map_err(io_error)?;
            file.write_all(upstream.to_string().as_bytes())
                .and_then(|_| file.sync_all())
                .map_err(io_error)?;
        }
        resource.r#type = Kind("github/issue".into());
        resource.authority = Some(ResourceId::head(
            Scope::Web,
            Id("https://docs.github.com/rest/issues/issues".into()),
        ));
        normalize(&mut resource)?;
        let rep = serde_json::to_value(bdp_protocol::wire::WireRep::from_trait(&resource)).unwrap();
        Ok(rep)
    }
}

#[cfg(test)]
#[tokio::test]
#[ignore = "run through scripts/check-github-sync.py with a disposable API double"]
async fn serve_fixture() {
    let port = std::env::var("FIXTURE_PORT").unwrap().parse().unwrap();
    let journal = PathBuf::from(std::env::var_os("FIXTURE_JOURNAL").unwrap());
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .unwrap();
    let scope = IssueSync {
        http,
        endpoint: Endpoint::Loopback(port),
        repo_id: 77,
        journal,
    };
    scope.source(false).await.unwrap();
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    println!("FIXTURE {url}");
    bdp_protocol::Server::new(scope)
        .with_rc51(true).with_rc6(std::env::var("BDP_RC6").as_deref()==Ok("1"))
        .with_public_base(url)
        .serve(listener)
        .await
        .unwrap();
}

pub(crate) async fn live(port: u16) -> Result<(), Box<dyn std::error::Error>> {
    use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
    use std::{
        io::Read,
        os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    };
    let expected = option_env!("BDP_SYNC_REPOSITORY").ok_or("live fixture disabled at build time")?;
    let repo_id = option_env!("BDP_SYNC_REPOSITORY_ID").ok_or("missing fixture ID")?.parse::<u64>()?;
    if owner_id() == 0 || repo_id == 0 {
        return Err("positive fixture owner and repository IDs required".into());
    }
    Github::new(expected)?;
    let root = PathBuf::from(
        std::env::var_os("BDP_SYNC_STATE")
            .ok_or("set BDP_SYNC_STATE to a persistent private directory")?,
    );
    if !root.is_absolute() {
        return Err("absolute state path required".into());
    }
    let journal = root.join(repo_id.to_string());
    for dir in [&root, &journal] {
        if !dir.exists() {
            fs::DirBuilder::new().mode(0o700).create(dir)?;
        }
        let m = fs::symlink_metadata(dir)?;
        if !m.is_dir() || m.permissions().mode() & 0o077 != 0 {
            return Err("private state directory required".into());
        }
    }
    let output = std::process::Command::new("gh")
        .args(["auth", "token", "--hostname", "github.com"])
        .output()?;
    if !output.status.success() {
        return Err("GitHub credentials unavailable".into());
    }
    let mut auth = HeaderValue::from_str(&format!(
        "Bearer {}",
        std::str::from_utf8(&output.stdout)?.trim()
    ))?;
    auth.set_sensitive(true);
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, auth);
    let http = reqwest::Client::builder()
        .no_proxy()
        .https_only(true)
        .default_headers(headers)
        .user_agent("bdp-issue-sync-971")
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(std::time::Duration::from_secs(20))
        .build()?;
    let me = http
        .get("https://api.github.com/user")
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    if serde_json::from_slice::<Value>(&me)?["id"] != owner_id() {
        return Err("unexpected GitHub principal".into());
    }
    let scope = IssueSync {
        http,
        endpoint: Endpoint::Live(expected),
        repo_id,
        journal,
    };
    scope
        .source(true)
        .await
        .map_err(|_| "repo identity or permission mismatch")?;
    let file = scope.journal.join("local-token");
    if !file.exists() {
        let mut buf = [0u8; 32];
        fs::File::open("/dev/urandom")?.read_exact(&mut buf)?;
        let secret: String = buf.iter().map(|b| format!("{b:02x}")).collect();
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&file)?
            .write_all(secret.as_bytes())?;
    }
    let meta = fs::symlink_metadata(&file)?;
    if !meta.is_file() || meta.permissions().mode() & 0o077 != 0 {
        return Err("unsafe local token file".into());
    }
    let token = fs::read_to_string(file)?;
    if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid local token".into());
    }
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
    let url = format!("http://{}", listener.local_addr()?);
    println!("Verified {expected} {repo_id} at {url}");
    bdp_protocol::Server::new(scope)
        .with_rc51(true).with_rc6(std::env::var("BDP_RC6").as_deref()==Ok("1"))
        .with_local_bearer(token)
        .with_public_base(url)
        .serve(listener)
        .await?;
    Ok(())
}
