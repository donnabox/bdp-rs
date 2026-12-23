//! The client selects a locally trusted helper. Only the helper persists credentials.
use super::*;
use anyhow::{bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs, io::IsTerminal, process::Stdio};
use std::{path::Path, sync::OnceLock, time::Duration};
use tokio::io::AsyncReadExt;

const VERSION: &str = "beads.credential/v1";

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub resource: String,
    pub provider: String,
    account: String,
    installation: String,
    #[serde(default)]
    executable: Option<String>,
    // Older records have only the combined installation pin. They can be
    // matched exactly but cannot prove config equality after an upgrade.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    configuration: Option<String>,
    #[serde(default)]
    pub signed_out: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Installation {
    id: String,
    helper: String,
    resources: Vec<String>,
    config: BTreeMap<String, String>,
}
fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn trusted_resource(s: &str) -> bool {
    remotes::endpoint(s).is_ok_and(|v| v == s)
        && !s.contains('%')
        && url::Url::parse(s).is_ok_and(|u| {
            !matches!(
                u.host_str(),
                Some("usp.invalid" | "stdio.invalid" | "uds.invalid")
            ) && (u.scheme() == "https"
                || (u.scheme() == "http" && matches!(u.host_str(), Some("127.0.0.1" | "[::1]"))))
        })
}
fn installations() -> Result<Vec<Installation>> {
    let file = connection_path()?.with_file_name("authn.json");
    anyhow::ensure!(
        file.is_absolute(),
        "absolute personal configuration required"
    );
    let info = match file.symlink_metadata() {
        Ok(i) => i,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.into()),
    };
    anyhow::ensure!(info.is_file(), "invalid authn catalog");
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        anyhow::ensure!(
            info.permissions().mode() & 0o077 == 0 && info.uid() == unsafe { libc::geteuid() },
            "authn catalog must be private"
        );
    }
    let bytes = fs::read(file)?;
    let mut all: Vec<Installation> =
        serde_json::from_slice(&bytes).map_err(|_| anyhow!("invalid authn catalog"))?;
    unique(serde_json::from_slice(&bytes)?).map_err(|_| anyhow!("invalid authn catalog"))?;
    let mut ids = std::collections::BTreeSet::new();
    for i in &mut all {
        for resource in &mut i.resources {
            *resource =
                remotes::endpoint(resource).map_err(|_| anyhow!("invalid helper resource"))?;
        }
        ensure!(
            ids.insert(&i.id)
                && valid_id(&i.id)
                && i.config.get("account").is_some_and(|a| !a.is_empty())
                && !i.resources.is_empty()
                && i.resources.iter().all(|r| trusted_resource(r))
                && (Path::new(&i.helper).is_absolute() || valid_id(&i.helper)),
            "invalid authn catalog"
        );
    }
    Ok(all)
}
fn valid_id(s: &str) -> bool {
    (1..=63).contains(&s.len())
        && s.bytes()
            .enumerate()
            .all(|(i, b)| b.is_ascii_lowercase() || b.is_ascii_digit() || (i > 0 && b == b'-'))
}
pub fn catalog(resource: Option<&str>) -> Result<Value> {
    Ok(Value::Array(
        installations()?
            .into_iter()
            .map(|i| {
                let mut row = json!({"id":i.id,"implementation":"helper","methods":["helper"],"reason":"trusted local configuration"});
                if let Some(r) = resource {
                    let eligible=i.resources.iter().any(|s| s == r);
                    row["eligible"]=json!(eligible);
                    row["reason"]=json!(if eligible{"exact local resource match"}else{"outside local resource policy"});
                }
                row
            })
            .collect(),
    ))
}
#[derive(Debug)]
pub struct Cancelled;
impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("login cancelled")
    }
}
impl std::error::Error for Cancelled {}
fn origin(resource: &str) -> Result<String> {
    let url = url::Url::parse(resource)?;
    Ok(format!(
        "{}://{}:{}",
        url.scheme(),
        url.host().context("missing host")?,
        url.port_or_known_default().context("missing port")?
    ))
}
pub fn choose(resource: &str, id: Option<&str>) -> Result<Session> {
    let mut options: Vec<_> = installations()?
        .into_iter()
        .filter(|i| id.is_none_or(|s| s == i.id) && i.resources.iter().any(|s| s == resource))
        .collect();
    if options.len() > 1 {
        let ids = options
            .iter()
            .map(|i| i.id.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(remotes::refusal(
            "ambiguous",
            &format!("choose --provider from {ids}"),
        ));
    }
    let i = options.pop().context("no approved helper")?;
    let exe = if Path::new(&i.helper).is_absolute() {
        PathBuf::from(&i.helper)
    } else {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .filter(|p| p.is_absolute())
            .map(|p| p.join(format!("bd-credential-{}", i.helper)))
            .find(|p| p.is_file())
            .context("helper unavailable")?
    };
    ensure!(exe.is_file(), "helper unavailable");
    let exe = exe.canonicalize()?;
    let origin = origin(resource)?;
    let key = digest(&serde_json::to_vec(&(
        &exe,
        digest(&fs::read(&exe)?),
        resource,
        &i.config,
    ))?);
    let binding = Binding {
        resource: resource.into(),
        provider: i.id,
        account: i.config["account"].clone(),
        installation: key,
        configuration: Some(digest(&serde_json::to_vec(&i.config)?)),
        executable: Some(digest(exe.as_os_str().as_encoded_bytes())),
        signed_out: false,
    };
    Ok(Session {
        binding,
        exe,
        origin,
        config: i.config,
    })
}

pub struct Session {
    binding: Binding,
    exe: PathBuf,
    origin: String,
    config: BTreeMap<String, String>,
}

#[derive(Debug)]
pub struct InteractionRequired;
impl std::fmt::Display for InteractionRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("helper interaction required")
    }
}
impl std::error::Error for InteractionRequired {}

#[derive(Debug)]
struct Expired;
impl std::fmt::Display for Expired {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("expired credential")
    }
}
impl std::error::Error for Expired {}

impl Binding {
    pub fn same_account(&self, other: &Self) -> bool {
        self.resource == other.resource
            && self.account == other.account
            && match (&self.configuration, &other.configuration) {
                (Some(a), Some(b)) => {
                    self.executable.is_some() && self.executable == other.executable && a == b
                }
                _ => self.installation == other.installation,
            }
            && !self.signed_out
            && !other.signed_out
    }
    pub fn activate(&self, base: &str) -> Result<Session> {
        let session = choose(base, Some(&self.provider))?;
        ensure!(
            session.binding.installation == self.installation
                && session.binding.account == self.account
                && self.resource == base
                && !self.signed_out,
            "helper changed, verify it before remote login NAME --provider ID. For conflicting or legacy configuration use remote logout NAME first"
        );
        Ok(session)
    }
    pub async fn identity(&self) -> Result<Value> {
        if self.signed_out {
            return Ok(json!({"kind":"signedOut"}));
        }
        let c = match self.activate(&self.resource)?.get(None).await {
            Ok(c) => c,
            Err(e) if e.is::<Expired>() => return Ok(json!({"kind":"expired"})),
            Err(e) => return Err(e),
        };
        Ok(match c.subject {
            Some(s) => {
                json!({"kind":"unknown","providerReportedSubject":s,"provider":self.provider})
            }
            None => json!({"kind":"unknown","provider":self.provider}),
        })
    }
    pub async fn logout(&self) -> Result<&'static str> {
        // Never execute a changed installation merely to remove its old pin.
        let Ok(session) = self.activate(&self.resource) else {
            return Ok("skippedUntrusted");
        };
        session.invalidate().await;
        Ok(if session.optional("logout").await? {
            "completed"
        } else {
            "unsupported"
        })
    }
}

// Reject duplicate members even inside unknown extension values. First parse
// the complete document with serde_json's normal recursion limit.
fn unique(v: &serde_json::value::RawValue) -> Result<()> {
    use serde::de::{Deserializer, MapAccess, Visitor};
    struct Object;
    impl<'de> Visitor<'de> for Object {
        type Value = ();
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("object")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> std::result::Result<(), M::Error> {
            let mut seen = std::collections::BTreeSet::new();
            while let Some((k, v)) = map.next_entry::<String, &serde_json::value::RawValue>()? {
                if !seen.insert(k) || unique(v).is_err() {
                    return Err(serde::de::Error::custom("invalid member"));
                }
            }
            Ok(())
        }
    }
    let text = v.get();
    if text.starts_with('{') {
        serde_json::Deserializer::from_str(text).deserialize_map(Object)?;
    }
    if text.starts_with('[') {
        for item in serde_json::from_str::<Vec<&serde_json::value::RawValue>>(text)? {
            unique(item)?
        }
    }
    Ok(())
}
fn timestamp(s: &str) -> Result<time::OffsetDateTime> {
    ensure!(regex::Regex::new(r"^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\.[0-9]{1,9})?(Z|[+-][0-9]{2}:[0-9]{2})$")?.is_match(s),"invalid expiry");
    Ok(time::OffsetDateTime::parse(
        s,
        &time::format_description::well_known::Rfc3339,
    )?)
}
fn parse(bytes: &[u8], action: &str, success: bool) -> Result<Value> {
    ensure!(bytes.len() <= 65536, "oversized response");
    let v: Value = serde_json::from_slice(bytes)?;
    unique(serde_json::from_slice(bytes)?)?;
    let kind = if !success {
        "CredentialError"
    } else if action == "get" {
        "Credential"
    } else {
        "Status"
    };
    ensure!(
        v["kind"] == kind && v["apiVersion"].is_string(),
        "invalid envelope"
    );
    let fields: &[&str] = match kind {
        "Credential" => &[
            "access_token",
            "token_type",
            "expirationTimestamp",
            "expires_in",
            "subject",
            "scope",
        ],
        "Status" => &["subject", "expirationTimestamp"],
        _ => &["error", "supported", "error_description"],
    };
    for key in v.as_object().unwrap().keys() {
        ensure!(
            !matches!(key.to_ascii_lowercase().as_str(), "token" | "username")
                && !(kind != "Credential" && key.eq_ignore_ascii_case("access_token"))
                && !fields
                    .iter()
                    .chain(["apiVersion", "kind"].iter())
                    .any(|f| key.eq_ignore_ascii_case(f) && key != f),
            "invalid member"
        );
    }
    if kind == "CredentialError" && v["error"] == "unsupported_version" {
        let versions = serde_json::from_value::<Vec<String>>(v["supported"].clone())?;
        ensure!(
            versions.iter().all(|x| !x.trim().is_empty())
                && versions.iter().any(|x| v["apiVersion"] == *x)
                && v.get("error_description").is_none_or(Value::is_string),
            "invalid version list"
        );
        return Ok(v);
    }
    ensure!(v["apiVersion"] == VERSION, "wrong version");
    if !success {
        ensure!(
            v.get("supported").is_none()
                && v.get("error_description").is_none_or(Value::is_string)
                && matches!(
                    v["error"].as_str(),
                    Some(
                        "interaction_required"
                            | "access_denied"
                            | "invalid_request"
                            | "temporarily_unavailable"
                            | "unsupported_action"
                    )
                ),
            "invalid error"
        );
        return Ok(v);
    }
    ensure!(
        v.get("subject").is_none_or(Value::is_string),
        "invalid subject"
    );
    if let Some(t) = v.get("expirationTimestamp") {
        timestamp(t.as_str().context("invalid timestamp")?)?;
    } else if action == "get" && v.get("expires_in").is_some() {
        ensure!(
            matches!(v["expires_in"].as_u64(), Some(1..=31536000)),
            "invalid expiry"
        );
    }
    if action == "get" {
        ensure!(
            v.get("scope").is_none_or(Value::is_string)
                && v["access_token"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic()))
                && v.get("token_type")
                    .is_none_or(|t| t.as_str().is_some_and(|s| s.eq_ignore_ascii_case("Bearer"))),
            "invalid credential"
        );
    }
    Ok(v)
}

// Split on commas outside quoted strings. A token without '=' starts a new
// challenge. Never follow a metadata URL received here.
fn challenge(header: &str) -> Option<Value> {
    let mut quoted = false;
    let mut escaped = false;
    let mut found = false;
    let mut seen = std::collections::BTreeSet::new();
    let mut out = json!({"scheme":"Bearer"});
    for part in header.split(|c| {
        if escaped {
            escaped = false;
            return false;
        }
        if quoted && c == '\\' {
            escaped = true
        }
        if c == '"' {
            quoted = !quoted
        }
        !quoted && c == ','
    }) {
        let part = part.trim_matches([' ', '\t']);
        let end = part.find([' ', '\t', '=']).unwrap_or(part.len());
        let (word, rest) = part.split_at(end);
        let param = if !rest.trim_start().starts_with('=') {
            if found {
                break;
            }
            found = word.eq_ignore_ascii_case("Bearer");
            rest.trim()
        } else {
            part
        };
        if !found {
            continue;
        }
        let Some((key, raw)) = param.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        if !matches!(
            key.as_str(),
            "realm" | "scope" | "error" | "resource_metadata"
        ) {
            continue;
        }
        if !seen.insert(key.clone()) {
            out.as_object_mut().unwrap().remove(&key);
            continue;
        }
        let raw = raw.trim_matches([' ', '\t']);
        let mut value = String::new();
        if let Some(rest) = raw.strip_prefix('"') {
            let mut chars = rest.chars();
            let mut closed = false;
            while let Some(c) = chars.next() {
                match c {
                    '"' => {
                        closed = chars.next().is_none();
                        break;
                    }
                    '\\' => {
                        if let Some(next) = chars.next() {
                            value.push(next)
                        }
                    }
                    _ => value.push(c),
                }
            }
            if !closed {
                continue;
            }
        } else {
            if raw.is_empty()
                || !raw
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
            {
                continue;
            }
            value.push_str(raw);
        }
        if value.len() <= 256 && value.bytes().all(|b| (32..=126).contains(&b)) {
            out[key] = json!(value)
        }
    }
    for key in ["resource_metadata", "scope", "realm"] {
        let map = out.as_object_mut().unwrap();
        if map
            .values()
            .filter_map(Value::as_str)
            .map(str::len)
            .sum::<usize>()
            > 1024
        {
            map.remove(key);
        }
    }
    found.then_some(out)
}

#[derive(Clone)]
struct Credential {
    token: String,
    subject: Option<String>,
    until: time::OffsetDateTime,
}
#[derive(Default)]
struct Entry {
    current: Option<Credential>,
    refused: std::collections::BTreeSet<String>,
}
type Slot = Arc<tokio::sync::Mutex<Entry>>;
// Also clean up descendants when the enclosing batch drops a pending get.
tokio::task_local! { pub(super) static BATCH: (); }
struct GroupGuard(Option<u32>);
impl GroupGuard {
    fn kill(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.0.take() {
            // SAFETY: only noninteractive children lead private process groups.
            unsafe {
                libc::killpg(pid as i32, libc::SIGKILL);
            }
        }
    }
}
impl Drop for GroupGuard {
    fn drop(&mut self) {
        self.kill();
    }
}

fn diagnostic(text: &str) -> String {
    let clean = regex::Regex::new(r"[\p{Cc}\p{Cf}]")
        .unwrap()
        .replace_all(text, "");
    // Bound repeated padding before checking for high-entropy values. One
    // long run must not suppress a useful error at the start of stderr.
    let mut last = None;
    let mut run = 0;
    let clean: String = clean
        .chars()
        .filter(|&c| {
            if last != Some(c) {
                last = Some(c);
                run = 0;
            }
            run += 1;
            run <= 8
        })
        .collect();
    let sensitive = regex::Regex::new(
        r"(?i)bearer|token|password|secret|authorization|credential|[a-z0-9_./+=-]{32}",
    )
    .unwrap();
    if sensitive.is_match(&clean) {
        return "[private diagnostic omitted]".into();
    }
    clean.trim().chars().take(4096).collect()
}

impl Session {
    pub fn matches(&self, other: &Binding) -> bool {
        self.binding.same_account(other)
    }
    pub fn changed(&self, previous: &Binding) -> bool {
        previous.provider == self.binding.provider
            && previous.installation != self.binding.installation
    }
    pub fn reuse<'a>(
        &self,
        bindings: impl Iterator<Item = &'a Binding>,
        approved: bool,
    ) -> Result<bool> {
        let mut reuse = false;
        for b in bindings.filter(|b| {
            !b.signed_out
                && b.resource == self.binding.resource
                && b.account == self.binding.account
        }) {
            if b.executable.is_some() && b.executable != self.binding.executable {
                continue;
            }
            ensure!(
                b.same_account(&self.binding),
                "conflicting helper configuration"
            );
            ensure!(
                approved || b.installation == self.binding.installation,
                "helper upgrade requires explicit approval"
            );
            reuse = true;
        }
        Ok(reuse)
    }

    fn slot(&self) -> Slot {
        static CACHE: OnceLock<std::sync::Mutex<BTreeMap<String, Slot>>> = OnceLock::new();
        CACHE
            .get_or_init(Default::default)
            .lock()
            .unwrap()
            .entry(self.binding.installation.clone())
            .or_default()
            .clone()
    }
    async fn invalidate(&self) {
        *self.slot().lock().await = Entry::default();
    }
    async fn run(&self, action: &str, request: &str) -> Result<Value> {
        self.binding.activate(&self.binding.resource)?;
        let login = action == "login";
        let mut cmd = tokio::process::Command::new(&self.exe);
        cmd.arg(action).kill_on_drop(true);
        // No project dotenv is loaded by bdp. Exclude every project key and
        // every configured secret variable, including other accounts.
        let secrets: Vec<_> = installations()?
            .into_iter()
            .filter_map(|i| {
                i.config
                    .get("client_secret_env")
                    .map(|v| v.to_ascii_uppercase())
            })
            .collect();
        for (key, _) in std::env::vars_os() {
            let name = key.to_string_lossy().trim().to_ascii_uppercase();
            if ["BD_", "BEADS_", "BDP_"]
                .iter()
                .any(|p| name.starts_with(p))
                || matches!(
                    name.as_str(),
                    "GT_ROOT"
                        | "DOLT_REMOTE_USER"
                        | "DOLT_REMOTE_PASSWORD"
                        | "PGPASSWORD"
                        | "DATABASE_URL"
                        | "CLIENT_SECRET"
                )
                || name.ends_with("_CLIENT_SECRET")
                || secrets.contains(&name)
            {
                cmd.env_remove(key);
            }
        }
        cmd.env("BEADS_CREDENTIAL_REQUEST", request)
            .stdin(if login && std::io::stdin().is_terminal() {
                Stdio::inherit()
            } else {
                Stdio::null()
            })
            .stderr(if login && std::io::stderr().is_terminal() {
                Stdio::inherit()
            } else {
                Stdio::piped()
            })
            .stdout(Stdio::piped());
        #[cfg(unix)]
        if !login {
            cmd.process_group(0);
        }
        #[cfg(unix)]
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        let terminated = async {
            #[cfg(unix)]
            term.recv().await;
            #[cfg(not(unix))]
            std::future::pending::<()>().await;
        };
        // In a batch the enclosing signal listener owns cancellation, even
        // across a protected request where errors lose their concrete type.
        let standalone = BATCH.try_with(|_| ()).is_err();
        let mut child = cmd.spawn()?;
        let mut group = GroupGuard(child.id().filter(|_| !login));
        let mut diagnostics = Vec::new();
        let stderr = child.stderr.take();
        let drain = async {
            if let Some(mut pipe) = stderr {
                (&mut pipe).take(4096).read_to_end(&mut diagnostics).await?;
                tokio::io::copy(&mut pipe, &mut tokio::io::sink()).await?;
            }
            Ok::<_, std::io::Error>(())
        };
        let mut stdout = child.stdout.take().unwrap().take(65537);
        let mut bytes = Vec::new();
        let status = tokio::select! {
            result=async{
                tokio::try_join!(drain,async{
                    stdout.read_to_end(&mut bytes).await?;
                    if bytes.len()>65536{return Err(std::io::Error::other("oversized response"))}
                    Ok(())
                })?;
                Ok::<_,anyhow::Error>(child.wait().await?)
            }=>result,
            _=tokio::time::sleep(Duration::from_secs(30)),if !login=>Err(anyhow!("helper timeout")),
            _=tokio::signal::ctrl_c(), if standalone=>Err(Cancelled.into()),
            _=terminated, if standalone=>Err(Cancelled.into())
        };
        if status.is_err() {
            group.kill();
            let _ = tokio::time::timeout(Duration::from_secs(5), child.kill()).await;
        }
        group.0 = None;
        let status = status?;
        #[cfg(unix)]
        if login {
            use std::os::unix::process::ExitStatusExt;
            if status.signal() == Some(libc::SIGINT) || status.code() == Some(130) {
                return Err(Cancelled.into());
            }
        }
        let result =
            parse(&bytes, action, status.success()).map_err(|_| anyhow!("invalid helper response"));
        if !status.success()
            && !result.as_ref().is_ok_and(|v| {
                v["error"] == "unsupported_action" || v["error"] == "unsupported_version"
            })
        {
            let description = result
                .as_ref()
                .ok()
                .and_then(|v| v["error_description"].as_str())
                .unwrap_or("");
            let detail = diagnostic(&format!(
                "{} {}",
                description.chars().take(256).collect::<String>(),
                String::from_utf8_lossy(&diagnostics)
            ));
            let code = result
                .as_ref()
                .ok()
                .and_then(|v| v["error"].as_str())
                .unwrap_or("invalid response");
            eprintln!(
                "helper {} at {} failed ({status}, {code}) {detail}",
                self.binding.provider, self.origin
            );
        }
        result
    }
    async fn request(&self, action: &str, refused: Option<(&str, &str)>) -> Result<Value> {
        let mut v = json!({"apiVersion":VERSION,"kind":"CredentialRequest","action":action,
            "resource":self.binding.resource,"origin":self.origin,"interactive":action=="login",
            "refresh":refused.is_some(),"config":self.config,"client":{"name":"bdp","version":env!("CARGO_PKG_VERSION")}});
        if let Some((token, header)) = refused {
            v["refused_token_sha256"] = json!(digest(token.as_bytes()));
            if let Some(c) = challenge(header) {
                v["challenge"] = c;
            }
        }
        let request = serde_json::to_string(&v)?;
        ensure!(request.len() <= 8192, "oversized helper request");
        let mut result = self.run(action, &request).await?;
        if result["kind"] == "CredentialError"
            && result["error"] == "unsupported_version"
            && result["supported"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == VERSION)
        {
            static RETRIED: OnceLock<std::sync::Mutex<std::collections::BTreeSet<PathBuf>>> =
                OnceLock::new();
            ensure!(
                RETRIED
                    .get_or_init(Default::default)
                    .lock()
                    .unwrap()
                    .insert(self.exe.clone()),
                "unsupported version"
            );
            result = self.run(action, &request).await?;
        }
        if result["kind"] == "CredentialError" && result["error"] == "interaction_required" {
            return Err(InteractionRequired.into());
        }
        Ok(result)
    }
    async fn optional(&self, action: &str) -> Result<bool> {
        let v = self.request(action, None).await?;
        if v["kind"] == "Status" {
            return Ok(true);
        }
        if v["error"] == "unsupported_action" {
            return Ok(false);
        }
        bail!("helper action failed")
    }
    pub async fn login(self, reuse: bool) -> Result<(Binding, &'static str)> {
        self.invalidate().await;
        let supported = if reuse {
            "reused"
        } else if self.optional("login").await? {
            "completed"
        } else {
            "unsupported"
        };
        self.get(None).await?;
        Ok((self.binding, supported))
    }
    async fn get(&self, refused: Option<(&str, &str)>) -> Result<Credential> {
        let slot = self.slot();
        let mut entry = slot.lock().await;
        if let Some(c) = &entry.current {
            if c.until > time::OffsetDateTime::now_utc()
                && refused.is_none_or(|(t, _)| t != c.token)
            {
                return Ok(c.clone());
            }
        }
        entry.current = None;
        if let Some((t, _)) = refused {
            ensure!(
                entry.refused.insert(digest(t.as_bytes())),
                "token already refused"
            );
        }
        let v = self.request("get", refused).await?;
        ensure!(
            v["kind"] == "Credential",
            "helper did not supply credentials"
        );
        let now = time::OffsetDateTime::now_utc();
        let expiry = match v["expirationTimestamp"].as_str() {
            Some(t) => timestamp(t)?,
            None => now + time::Duration::seconds(v["expires_in"].as_i64().unwrap_or(60)),
        };
        if expiry <= now {
            return Err(Expired.into());
        }
        let clean = regex::Regex::new(r"[\p{Cc}\p{Cf}]")?;
        let subject = v["subject"]
            .as_str()
            .map(|s| {
                clean
                    .replace_all(s, "")
                    .chars()
                    .take(256)
                    .collect::<String>()
            })
            .filter(|s| !s.is_empty());
        let c = Credential {
            token: v["access_token"].as_str().unwrap().into(),
            subject,
            until: expiry - time::Duration::seconds(10),
        };
        if refused.is_some_and(|(token, _)| token == c.token) {
            return Ok(c);
        }
        ensure!(
            !entry.refused.contains(&digest(c.token.as_bytes())),
            "refused credential"
        );
        entry.current = Some(c.clone());
        Ok(c)
    }
}
impl bdp_protocol::client::Authorizer for Session {
    fn authorize<'a>(
        &'a self,
        refused: Option<(&'a str, &'a str)>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, p::BdpError>> + Send + 'a>>
    {
        Box::pin(async move {
            self.get(refused)
                .await
                .map(|c| c.token)
                .map_err(|_| p::BdpError::Backend("helper credential unavailable".into()))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn canonical_origin() {
        for input in [
            "https://example.test/v-bdp",
            "https://example.test:443/v-bdp",
            "HTTPS://Example.TEST:443/v-bdp",
        ] {
            let resource = remotes::endpoint(input).unwrap();
            assert_eq!(resource, "https://example.test/v-bdp");
            assert_eq!(origin(&resource).unwrap(), "https://example.test:443");
        }
        for suffix in ["", "/"] {
            let resource = remotes::endpoint(&format!("HTTPS://Example.TEST:443{suffix}")).unwrap();
            assert_eq!(resource, format!("https://example.test{suffix}"));
            assert_eq!(origin(&resource).unwrap(), "https://example.test:443");
        }
        assert_eq!(origin("http://[::1]/").unwrap(), "http://[::1]:80");
    }
    #[test]
    fn malformed_errors_never_negotiate_or_fall_back() {
        for (code, supported) in [
            ("unsupported_action", json!(null)),
            ("unsupported_version", json!([])),
            ("unsupported_version", json!([VERSION, ""])),
            ("unsupported_version", json!(["beads.credential/v2"])),
            ("unsupported_version", json!([VERSION, null])),
        ] {
            let reply = json!({"kind":"CredentialError","apiVersion":VERSION,"error":code,"supported":supported});
            assert!(parse(reply.to_string().as_bytes(), "login", false).is_err());
        }
    }
    #[test]
    fn diagnostic_boundary() {
        assert!(
            diagnostic(&format!("check-profile{}", "x".repeat(4096))).starts_with("check-profile")
        );
        assert_eq!(diagnostic("a\u{202e}b\n"), "ab");
        assert!(!diagnostic("Bearer test-canary").contains("test-canary"));
        assert!(diagnostic(&"retry ".repeat(1200)).len() <= 4096);
    }
    #[test]
    fn strict_frames() {
        for tail in [
            r#""token":"bad""#,
            r#""x":{"a":1,"a":2}"#,
            r#""AcCeSS_TOKEN":"wrong""#,
            r#""token_type":"DPoP""#,
            r#""expires_in":0"#,
        ] {
            let bytes = format!(
                r#"{{"apiVersion":"{VERSION}","kind":"Credential","access_token":"ok",{tail}}}"#
            );
            assert!(parse(bytes.as_bytes(), "get", true).is_err());
        }
        assert!(parse(
            br#"{"apiVersion":"beads.credential/v1","kind":"Status","access_token":"bad"}"#,
            "login",
            true
        )
        .is_err());
    }
    #[test]
    fn challenge_filter() {
        assert_eq!(
            challenge(&format!(
                r#"Basic realm="Bearer, x", bEaReR realm="a,b", SCOPE="{}", error="invalid_token", private="drop", Bearer realm="other""#,
                "a".repeat(257)
            )),
            Some(json!({"scheme":"Bearer","realm":"a,b","error":"invalid_token"}))
        );
        assert!(challenge("Basic realm=site").is_none());
        let noisy = format!(
            r#"Bearer realm="first", REALM="second", scope="{}", error="invalid_token""#,
            "x".repeat(2048)
        );
        assert_eq!(
            challenge(&noisy),
            Some(json!({"scheme":"Bearer","error":"invalid_token"}))
        );
        assert_eq!(
            challenge("Bearer realm=\"x\ty\", scope=\"ok\""),
            Some(json!({"scheme":"Bearer","scope":"ok"}))
        );
        assert_eq!(
            challenge(r#"Bearer realm="a\",b", error="bad"junk"#),
            Some(json!({"scheme":"Bearer","realm":"a\",b"}))
        );
    }
    #[test]
    fn upstream_responses() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/credhelper");
        let manifest = include_str!("../tests/fixtures/credhelper/SHA256SUMS");
        let mut seen = std::collections::BTreeSet::new();
        let mut counts = [0, 0];
        for line in manifest.lines() {
            let (expected, path) = line.split_once("  ").unwrap();
            let (group, file) = path.split_once('/').unwrap();
            assert!(seen.insert(path), "duplicate fixture {path}");
            let bytes = fs::read(root.join(path)).unwrap();
            assert_eq!(digest(&bytes), expected, "fixture drift: {path}");
            let valid = match group {
                "valid" => true,
                "invalid" => false,
                _ => panic!("unknown group {group}"),
            };
            let action = if file.starts_with("status-logout") {
                "logout"
            } else if file.starts_with("status-") {
                "login"
            } else {
                "get"
            };
            let result = parse(&bytes, action, !file.starts_with("error-"));
            assert_eq!(result.is_ok(), valid, "{path}");
            counts[usize::from(valid)] += 1;
        }
        assert_eq!(counts, [40, 13]);
    }
}
