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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    display: Option<DisplayInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub helper_subject: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub new_login: bool,
    pub resource: String,
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_only: Option<bool>,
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
    #[serde(skip)]
    method: Option<String>,
    #[serde(skip)]
    source: Option<String>,
    #[serde(skip)]
    process_only: Option<bool>,
    #[serde(skip)]
    secret_env: Option<String>,
    #[serde(skip)]
    identity: Option<String>,
    #[serde(skip)]
    adapter: Option<credential_file::Section>,
    #[serde(default, rename = "newLogin")]
    new_login: bool,
    #[serde(default, deserialize_with = "resources")]
    resources: Option<Vec<String>>,
    #[serde(default)]
    config: BTreeMap<String, String>,
}
// Omission is distinct from null and from an explicit empty list.
fn resources<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<Vec<String>>, D::Error> {
    Vec::<String>::deserialize(d).map(Some)
}
impl Installation {
    fn applies(&self, resource: &str) -> bool {
        if self.new_login {
            trusted_resource(resource)
        } else {
            self.resources
                .as_ref()
                .is_some_and(|rs| rs.iter().any(|s| s == resource))
        }
    }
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
fn catalog_file() -> Result<Vec<Installation>> {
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
        ensure!(
            ids.insert(&i.id) && valid_id(&i.id),
            "invalid authn catalog"
        );
        if i.new_login {
            ensure!(
                i.resources.is_none() && Path::new(&i.helper).is_absolute(),
                "newLogin requires an absolute helper without resources"
            );
            continue;
        }
        let resources = i.resources.as_mut().context("missing helper resources")?;
        for resource in resources.iter_mut() {
            *resource =
                remotes::endpoint(resource).map_err(|_| anyhow!("invalid helper resource"))?;
        }
        ensure!(
            i.config.get("account").is_some_and(|a| !a.is_empty())
                && !resources.is_empty()
                && resources.iter().all(|r| trusted_resource(r))
                && (Path::new(&i.helper).is_absolute() || valid_id(&i.helper)),
            "invalid authn catalog"
        );
    }
    Ok(all)
}
fn installations(resource: Option<&str>) -> Result<Vec<Installation>> {
    let mut all = catalog_file()?;
    ensure!(
        !all.iter().any(|i| i.id == "credentials"),
        remotes::refusal("conflict", "credentials is reserved")
    );
    let sections = credential_file::load(resource)
        .map_err(|_| remotes::refusal("invalid", "invalid personal credentials file"))?;
    for section in sections {
        ensure!(
            valid_id(&section.id) && !all.iter().any(|i| i.id == section.id),
            remotes::refusal("conflict", "invalid or conflicting provider ID")
        );
        let endpoint = remotes::endpoint(section.endpoint.as_deref().context("missing endpoint")?)?;
        ensure!(trusted_resource(&endpoint), "untrusted credential endpoint");
        let f = &section.fields;
        let method = section.method();
        let account = section.account();
        let source = digest(
            credential_file::path()
                .context("missing file")?
                .as_os_str()
                .as_encoded_bytes(),
        );
        let (helper, config, identity) = if method == "helper" {
            let helper = f["helper"].clone();
            ensure!(
                Path::new(&helper).is_absolute() || valid_id(&helper),
                "invalid helper"
            );
            let config = f
                .iter()
                .filter_map(|(k, v)| k.strip_prefix("helper.").map(|k| (k.to_owned(), v.clone())))
                .collect();
            (helper, config, None)
        } else {
            let exe = std::env::current_exe()?.with_file_name(format!(
                "bdp-credential-ini{}",
                std::env::consts::EXE_SUFFIX
            ));
            let key = if method == "password" {
                section.id.clone()
            } else {
                f["token_endpoint"].clone()
            };
            let identity = digest(&serde_json::to_vec(&(method, key, account))?);
            let config = BTreeMap::from([
                ("account".into(), account.to_owned()),
                ("section".into(), section.id.clone()),
            ]);
            (
                exe.to_str().context("invalid executable")?.to_owned(),
                config,
                Some(identity),
            )
        };
        all.push(Installation {
            id: section.id.clone(),
            helper,
            resources: Some(vec![endpoint]),
            new_login: false,
            config,
            method: Some(method.to_owned()),
            source: Some(source),
            process_only: (method == "client_credentials")
                .then(|| f.get("token_cache").is_some_and(|v| v == "process")),
            secret_env: f.get("client_secret_env").cloned(),
            identity,
            adapter: (method != "helper").then_some(section),
        });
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
        installations(resource)?
            .into_iter()
            .map(|i| {
                let method = match i.method.as_deref() {
                    Some("password") => "provision",
                    Some("client_credentials") => "machine",
                    _ => "helper",
                };
                let eligible = resource.map(|r| i.applies(r));
                let reason = match (i.new_login, eligible) {
                    (true, Some(false)) => "new login unavailable at this endpoint",
                    (true, _) => "new login with explicit --provider",
                    (false, Some(false)) => "outside local resource policy",
                    (false, Some(true)) => "exact local resource match",
                    (false, None) => "configured endpoints only",
                };
                let mut row =
                    json!({"id":i.id,"implementation":"helper","methods":[method],"reason":reason});
                if i.new_login {
                    row["newLogin"] = json!(true);
                }
                if let Some(eligible) = eligible {
                    row["eligible"] = json!(eligible);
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
pub fn choose(resource: &str, id: Option<&str>, registered: Option<&str>) -> Result<Session> {
    let mut options: Vec<_> = installations(Some(resource))?
        .into_iter()
        .filter(|i| {
            id.map_or(!i.new_login && i.id != "credentials", |s| s == i.id) && i.applies(resource)
        })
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
    let mut i = options.pop().ok_or_else(|| {
        let name=registered.unwrap_or("NAME");
        let message=format!("No matching provider. Run bdp remote providers {name} and select an eligible --provider ID");
        remotes::refusal("unavailable",&message)
    })?;
    if i.new_login {
        let key = digest(format!("{}\0{}", i.id, resource).as_bytes());
        i.identity = Some(format!("bd-{key}"));
    }
    // Listing providers must never create private state. Pin only the chosen
    // adapter, and let it independently check the file before presentation.
    if let Some(section) = i.adapter.take() {
        let pin = section.fingerprint(resource)?;
        if section.method() == "password" {
            i.identity = Some(pin.clone());
        }
        i.config.insert("pin".into(), pin);
    }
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
    #[cfg(unix)]
    if i.new_login {
        use std::os::unix::fs::MetadataExt;
        let meta = exe.metadata()?;
        ensure!(
            (meta.uid() == unsafe { libc::geteuid() } || meta.uid() == 0)
                && meta.mode() & 0o022 == 0
                && meta.mode() & 0o111 != 0,
            "newLogin helper must be a trusted executable"
        );
    }
    let origin = origin(resource)?;
    let mut policy = i.config.clone();
    if i.identity.is_some() && !i.new_login {
        policy.remove("section");
    }
    let key = digest(&serde_json::to_vec(&(
        &exe,
        digest(&fs::read(&exe)?),
        resource,
        &policy,
    ))?);
    // Separate the onboarding session from any configured profile, even
    // if its local helper and materialized config happen to match.
    let key = if i.new_login {
        digest(format!("onboarding:{}:{key}", i.id).as_bytes())
    } else {
        key
    };
    let binding = Binding {
        new_login: i.new_login,
        display: Some(DisplayInfo::fallback(&exe)),
        helper_subject: None,
        resource: resource.into(),
        provider: i.id,
        account: i.identity.unwrap_or_else(|| i.config["account"].clone()),
        method: i.method,
        source: i.source,
        process_only: i.process_only,
        installation: key,
        configuration: Some(digest(&serde_json::to_vec(&policy)?)),
        executable: Some(digest(exe.as_os_str().as_encoded_bytes())),
        signed_out: false,
    };
    Ok(Session {
        binding,
        exe,
        origin,
        config: i.config,
        secret_env: i.secret_env,
    })
}

pub struct Session {
    secret_env: Option<String>,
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

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct DisplayInfo {
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
}
fn safe_label(s: &str, token: &str) -> Option<String> {
    if !token.is_empty() && s.contains(token) {
        return None;
    }
    let clean = regex::Regex::new(r"[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]")
        .ok()?
        .replace_all(s, "");
    let name = clean.trim();
    (!name.is_empty() && (token.is_empty() || !name.contains(token)))
        .then(|| name.chars().take(256).collect())
}
impl DisplayInfo {
    fn fallback(path: &Path) -> Self {
        let base = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("helper");
        let base = base.strip_prefix("bd-credential-").unwrap_or(base);
        Self {
            name: safe_label(base, "").unwrap_or_else(|| "helper".into()),
            id: None,
        }
    }
    fn reported(v: &Value, token: &str) -> Option<Self> {
        let id = v["id"].as_str()?;
        if !(1..=64).contains(&id.len())
            || !id.as_bytes()[0].is_ascii_alphanumeric()
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            || (!token.is_empty() && id.contains(token))
        {
            return None;
        }
        let name = safe_label(v["name"].as_str()?, token)?;
        Some(Self {
            id: Some(id.into()),
            name,
        })
    }
}
impl Binding {
    pub fn describe(&self, row: &mut Value) {
        let builtin = match self.method.as_deref() {
            Some("password") => Some(("password", "Static password")),
            Some("client_credentials") => Some(("client_credentials", "OAuth 2.0")),
            Some("bearer") => Some(("bearer", "Bearer token")),
            _ => None,
        };
        let name = builtin
            .map(|(_, n)| n)
            .or_else(|| self.display.as_ref().map(|d| d.name.as_str()))
            .unwrap_or(&self.provider);
        row["provider"] = json!(self.provider);
        row["providerName"] = json!(name);
        row["loginState"] = json!(if self.signed_out {
            "signedOut"
        } else {
            "signedIn"
        });
        if let Some(id) = builtin
            .map(|(id, _)| id)
            .or_else(|| self.display.as_ref()?.id.as_deref())
        {
            row["providerInfo"] = json!({"id":id,"name":name});
        }
    }
    pub async fn capture_display(&mut self) {
        let slot = self.slot();
        let entry = slot.lock().await;
        if let Some(c) = &entry.current {
            self.helper_subject = c.subject.clone();
            if let Some(display) = c.display.clone() {
                self.display = Some(display);
            }
        }
    }

    fn slot(&self) -> Slot {
        static CACHE: OnceLock<std::sync::Mutex<BTreeMap<String, Slot>>> = OnceLock::new();
        CACHE
            .get_or_init(Default::default)
            .lock()
            .unwrap()
            .entry(self.installation.clone())
            .or_default()
            .clone()
    }

    pub fn sign_out(&mut self) {
        self.signed_out = true;
        self.helper_subject = None;
    }
    pub fn source_label(&self) -> &'static str {
        if self.source.is_none() {
            "helper catalog"
        } else if self.provider == "credentials" {
            "credentials file (host and port)"
        } else {
            "credentials file (named section)"
        }
    }

    pub fn same_account(&self, other: &Self) -> bool {
        self.new_login == other.new_login
            && self.resource == other.resource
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
        let session = choose(base, Some(&self.provider), None)?;
        ensure!(
            session.binding.new_login==self.new_login && session.binding.source==self.source&&session.binding.method==self.method&&session.binding.installation == self.installation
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
        let mut binding = self.clone();
        if let Some(display) = c.display {
            binding.display = Some(display);
        } else if binding.display.as_ref().is_some_and(|d| {
            d.name.contains(&c.token) || d.id.as_deref().is_some_and(|id| id.contains(&c.token))
        }) {
            binding.display = None;
        }
        let mut row = match c.subject {
            Some(s) => {
                json!({"kind":"unknown","providerReportedSubject":s,"helperSubject":s})
            }
            None => json!({"kind":"unknown"}),
        };
        binding.describe(&mut row);
        Ok(row)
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
            "provider",
            "resource",
            "onboarding",
        ],
        "Status" => &[
            "subject",
            "expirationTimestamp",
            "provider",
            "resource",
            "onboarding",
        ],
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
    if header.len() > 8192 {
        return None;
    }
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
        // Unknown and filtered parameters still count toward the wire limits.
        if !seen.insert(key.clone()) || seen.len() > 32 {
            return None;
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
        if value.len() > 1024 {
            return None;
        }
        if matches!(
            key.as_str(),
            "realm" | "scope" | "error" | "resource_metadata"
        ) && value.len() <= 256
            && value.bytes().all(|b| (32..=126).contains(&b))
        {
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
    display: Option<DisplayInfo>,
    token: String,
    subject: Option<String>,
    until: time::OffsetDateTime,
}
#[derive(Default)]
struct Entry {
    session_provider: Value,
    session_subject: Value,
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
    let clean = regex::Regex::new(r"[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]")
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
    pub fn new_login(&self) -> bool {
        self.binding.new_login
    }
    pub fn provider(&self) -> &str {
        &self.binding.provider
    }
    pub fn matches(&self, other: &Binding) -> bool {
        self.binding.same_account(other)
    }
    pub fn changed(&self, previous: &Binding) -> bool {
        previous.provider == self.binding.provider
            && (previous.installation != self.binding.installation
                || previous.source != self.binding.source
                || previous.method != self.binding.method)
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

    async fn invalidate(&self) {
        *self.binding.slot().lock().await = Entry::default();
    }
    async fn run(&self, action: &str, request: &str) -> Result<Value> {
        self.binding.activate(&self.binding.resource)?;
        let login = action == "login";
        let mut cmd = tokio::process::Command::new(&self.exe);
        cmd.arg(action).kill_on_drop(true);
        // No project dotenv is loaded by bdp. Exclude every project key and
        // every configured secret variable, including other accounts.
        let mut secrets: Vec<_> = catalog_file()?
            .into_iter()
            .filter_map(|i| {
                i.config
                    .get("client_secret_env")
                    .map(|v| v.to_ascii_uppercase())
            })
            .collect();
        secrets.extend(credential_file::secret_variables()?);
        let adapter = matches!(
            self.binding.method.as_deref(),
            Some("password" | "client_credentials")
        );
        for (key, _) in std::env::vars_os() {
            if adapter {
                if key != "HOME"
                    && key != "BEADS_CREDENTIALS_FILE"
                    && self.secret_env.as_deref().is_none_or(|s| key != s)
                {
                    cmd.env_remove(key);
                }
                continue;
            }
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
            use credential_file::{
                ENV_ERROR, FILE_ERROR, GRANT_ERROR, SECRET_ERROR, SECTION_ERROR,
            };
            let detail = if adapter
                && matches!(
                    description,
                    FILE_ERROR | ENV_ERROR | SECRET_ERROR | GRANT_ERROR | SECTION_ERROR
                ) {
                description.to_owned()
            } else {
                diagnostic(&format!(
                    "{} {}",
                    description.chars().take(256).collect::<String>(),
                    String::from_utf8_lossy(&diagnostics)
                ))
            };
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
        if self.new_login() {
            v["onboarding"] = json!({"account":self.binding.account});
        }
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
        if self.new_login()
            && result["kind"] != "CredentialError"
        {
            ensure!(
                result["resource"] == self.binding.resource
                    && result["onboarding"]["account"] == self.binding.account,
                "helper did not confirm the exact login resource"
            );
        }
        if result["kind"] == "CredentialError" && result["error"] == "interaction_required" {
            return Err(InteractionRequired.into());
        }
        Ok(result)
    }
    async fn optional(&self, action: &str) -> Result<bool> {
        let v = self.request(action, None).await?;
        if v["kind"] == "Status" {
            if action == "login" {
                let slot = self.binding.slot();
                let mut entry = slot.lock().await;
                entry.session_provider = v["provider"].clone();
                entry.session_subject = v["subject"].clone();
            }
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
            ensure!(!self.new_login(), "newLogin requires helper login support");
            "unsupported"
        };
        self.get(None).await?;
        Ok((self.binding, supported))
    }
    async fn get(&self, refused: Option<(&str, &str)>) -> Result<Credential> {
        let slot = self.binding.slot();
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
        let token = v["access_token"].as_str().unwrap();
        let session_subject = entry.session_subject.take();
        let subject = v
            .get("subject")
            .unwrap_or(&session_subject)
            .as_str()
            .and_then(|s| safe_label(s, token));
        let c = Credential {
            display: DisplayInfo::reported(
                v.get("provider").unwrap_or(&entry.session_provider.take()),
                token,
            ),
            token: token.into(),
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
    fn rejected<'a>(
        &'a self,
        token: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            let slot = self.binding.slot();
            let mut entry = slot.lock().await;
            if entry.current.as_ref().is_some_and(|c| c.token == token) {
                entry.current = None;
            }
            let hash = digest(token.as_bytes());
            entry.refused.insert(hash.clone());
            // Only the bundled adapter implements conditional eviction. A
            // generic helper logout could destroy the user's login.
            if self.binding.method.as_deref() == Some("client_credentials") {
                let mut config = self.config.clone();
                config.insert("evict_sha256".into(), hash);
                let request = json!({"apiVersion":VERSION,"kind":"CredentialRequest","action":"logout",
                    "resource":self.binding.resource,"origin":self.origin,"interactive":false,
                    "refresh":false,"config":config,"client":{"name":"bdp","version":env!("CARGO_PKG_VERSION")}});
                let _ = self.run("logout", &request.to_string()).await;
            }
        })
    }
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
        for key in ["realm", "private"] {
            assert!(challenge(&format!("Bearer {key}=a, {}=b", key.to_uppercase())).is_none());
            for length in [257, 1024, 1025] {
                let header = format!(r#"Bearer scope="ok", {key}="{}""#, "a".repeat(length));
                assert_eq!(
                    challenge(&header),
                    (length <= 1024).then(|| json!({"scheme":"Bearer","scope":"ok"}))
                );
            }
        }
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
        assert_eq!(counts, [48, 15]);
    }
}

#[cfg(test)]
mod display_tests {
    use super::*;
    #[test]
    fn display_values_must_never_reveal_the_presented_credential() {
        for value in [
            "prefix-abc123-tail",
            "abc\u{202e}123",
            "ab\n c123abc123",
            "abc\u{1b}123",
        ] {
            assert!(safe_label(value, "abc123").is_none());
            assert!(DisplayInfo::reported(&json!({"id":"test","name":value}), "abc123").is_none());
            assert!(DisplayInfo::reported(&json!({"id":value,"name":"Demo"}), "abc123").is_none());
        }
        assert!(
            DisplayInfo::reported(&json!({"id":"a".repeat(65),"name":"Demo"}), "token").is_none()
        );
        for id in [".bad", "-bad", "_bad", "é", " bad", "bad "] {
            assert!(DisplayInfo::reported(&json!({"id":id,"name":"Demo"}), "token").is_none());
        }
        assert_eq!(
            DisplayInfo::fallback(Path::new("/private/bd-credential-demo")).name,
            "demo"
        );
    }
}
