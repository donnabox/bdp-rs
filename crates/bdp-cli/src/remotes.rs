//! Personal routing for BDP endpoints only. Never place a nickname on the wire.
use super::*;
use crate::remote_discovery as discovery;
use bdp_cli::project::Refusal;
use serde_json::{json, Value};
use std::{fs, io::Write, path::Path};

// Keep stable machine errors independent of human diagnostics. Only put
// explicitly public fields here, never clap output, provider text or argv.
#[derive(Debug)]
struct PublicError(Value);
impl std::fmt::Display for PublicError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0["message"].as_str().unwrap_or("remote error"))
    }
}

pub(super) fn refusal(code: &str, message: &str) -> anyhow::Error {
    anyhow::Error::new(Refusal(message.into()))
        .context(PublicError(json!({"code":code,"message":message})))
}

#[derive(Debug)]
pub(super) struct Reported;
impl std::fmt::Display for Reported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("remote result already printed")
    }
}

const VERBS: &[&str] = &[
    "add",
    "list",
    "show",
    "rename",
    "remove",
    "default",
    "providers",
    "login",
    "logout",
    "whoami",
    "status",
    "help",
];
fn name_ok(name: &str) -> bool {
    (1..=63).contains(&name.len())
        && !VERBS.contains(&name)
        && name.bytes().enumerate().all(|(i, c)| {
            c.is_ascii_alphabetic() || c.is_ascii_digit() || (i != 0 && matches!(c, b'-' | b'_'))
        })
}
pub(super) fn endpoint(raw: &str) -> Result<String> {
    if raw.starts_with("pipe:") || raw.starts_with("stdio:") || raw.starts_with("uds:") {
        if raw.chars().any(char::is_control) {
            return Err(Refusal("invalid endpoint".into()).into());
        }
        Destination::resolve(&Some(raw.into()), &None)?;
        return Ok(raw.into());
    }
    let invalid = || {
        Refusal(
            "use an absolute HTTP(S) service root without credentials, query or fragment".into(),
        )
    };
    if !raw.split_once("://").is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http")
    }) || raw.contains('\\')
        || raw.contains('%')
        || raw.split('/').any(|p| matches!(p, "." | ".."))
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
        || raw
            .split_once("://")
            .is_some_and(|(_, v)| v.split('/').next().unwrap_or("").contains('@'))
    {
        return Err(invalid().into());
    }
    let url = url::Url::parse(raw).map_err(|_| invalid())?;
    if !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid().into());
    }
    // URL parsing synthesizes a slash for an empty HTTP path. Preserve
    // an explicit root slash in the credential resource and registration.
    Ok(if url.path() == "/" && !raw.ends_with('/') {
        url.as_str().trim_end_matches('/').into()
    } else {
        url.to_string()
    })
}
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registry {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    preferences: BTreeMap<String, Preference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    connection: Option<(String, authn::Binding)>,
    // An unnamed login belongs to the exact HTTP resource, independently
    // of any directory selecting it. Never index named bindings here.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    urls: BTreeMap<String, (authn::Binding, discovery::Pins)>,
    #[serde(default)]
    bindings: BTreeMap<String, authn::Binding>,
    #[serde(default)]
    pins: BTreeMap<String, discovery::Pins>,
    #[serde(default)]
    generations: BTreeMap<String, String>,
    endpoints: BTreeMap<String, String>,
    default: Option<String>,
    directories: BTreeMap<PathBuf, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    anonymous: BTreeMap<PathBuf, Anonymous>,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Anonymous {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    preference: Option<Preference>,
    #[serde(default)]
    verified: bool,
    store: String,
    stamp: String,
    pins: discovery::Pins,
    binding: Option<authn::Binding>,
}
#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
enum Preference {
    Auto,
    Bdp,
}

impl Preference {
    fn parse(value: Option<&str>) -> Result<Self> {
        match value {
            Some("auto") | None => Ok(Self::Auto),
            Some("bdp") => Ok(Self::Bdp),
            _ => Err(refusal(
                "unsupported",
                "v0 is unsupported by bdp, use auto or bdp",
            )),
        }
    }
}

fn protocol_fields(row: &mut Value, preference: Option<Preference>, verified: bool) {
    if verified {
        row["protocol"] = json!("bdp");
    }
    if let Some(pref) = preference.or_else(|| (!verified).then_some(Preference::Auto)) {
        row["protocolPreference"] = json!(pref);
    }
}
enum Selection<'a> {
    Named(&'a str),
    Anonymous(&'a Anonymous),
}
fn path() -> Result<PathBuf> {
    let path = connection_path()?.with_file_name("remotes.json");
    if !path.is_absolute() {
        return Err(
            Refusal("personal remote configuration requires an absolute home".into()).into(),
        );
    }
    Ok(path)
}
pub fn ambient_off() -> bool {
    std::env::var("BDP_NO_PERSONAL_REMOTES")
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "yes" | "true"))
}

impl Registry {
    pub fn load() -> Result<Self> {
        let file = path()?;
        #[cfg(unix)]
        if let Ok(info) = file.symlink_metadata() {
            use std::os::unix::fs::PermissionsExt;
            if !info.is_file() || info.permissions().mode() & 0o022 != 0 {
                return Err(Refusal("personal remote configuration must be a regular file writable only by its owner".into()).into());
            }
        }
        let bytes = match fs::read(file) {
            Ok(data) => data,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.into()),
        };
        let r: Self =
            serde_json::from_slice(&bytes).context("invalid personal remote configuration")?;
        for (n, v) in &r.endpoints {
            if !name_ok(n) || endpoint(v)? != *v {
                return Err(Refusal("invalid saved remote".into()).into());
            }
        }
        for (uri, (binding, _)) in &r.urls {
            anyhow::ensure!(
                uri.starts_with("http") && endpoint(uri)? == *uri && *uri == binding.resource,
                "invalid URL login"
            );
        }
        for (alias, binding) in &r.bindings {
            anyhow::ensure!(r.lookup(alias)? == binding.resource, "login target changed");
        }
        for (dir, c) in &r.anonymous {
            anyhow::ensure!(
                dir.is_absolute() && !r.directories.contains_key(dir),
                "ambiguous directory connection"
            );
            if let Some(uri) = c.store.strip_prefix("remote:") {
                anyhow::ensure!(
                    uri.starts_with("http")
                        && endpoint(uri)? == uri
                        && c.binding.as_ref().is_none_or(|b| b.resource == uri),
                    "invalid anonymous service"
                );
            } else {
                anyhow::ensure!(
                    local_store(&c.store) && c.binding.is_none(),
                    "invalid local connection"
                );
            }
        }
        for alias in r.directories.values().chain(r.default.iter()) {
            anyhow::ensure!(name_ok(alias), "invalid saved alias");
        }
        Ok(r)
    }
    fn lookup(&self, n: &str) -> Result<&str> {
        self.endpoints.get(n).map(String::as_str).ok_or_else(|| {
            if name_ok(n) {
                refusal("missing", "unknown remote (see bdp remote list)")
            } else {
                refusal("invalid", "invalid remote name")
            }
        })
    }
    fn protocol(&self, row: &mut Value, name: &str) {
        protocol_fields(
            row,
            self.preferences.get(name).copied(),
            !self.endpoints[name].starts_with("http")
                || self.pins.contains_key(name)
                || self.bindings.contains_key(name),
        );
    }
    fn entry(&self, name: &str) -> Result<Value> {
        let uri = self.lookup(name)?;
        let public = if uri.starts_with("http") {
            uri.to_owned()
        } else {
            format!("{}:", uri.split(':').next().unwrap())
        };
        let mut v = json!({"name":name,"uri":public,"userDefault":self.default.as_deref()==Some(name),
            "directoryDefault":matches!(self.nearest()?,Some((_,Selection::Named(n))) if n==name)});
        self.protocol(&mut v, name);
        if let Some(pins) = self.pins.get(name) {
            if let Some(scope) = &pins.scope {
                v["scope"] = json!(scope)
            }
            if let Some(project) = &pins.project_id {
                v["projectId"] = json!(project)
            }
        }
        if let Some(b) = self.bindings.get(name) {
            b.describe(&mut v);
            if !b.signed_out {
                if let Some(subject) = &b.helper_subject {
                    v["helperSubject"] = json!(subject);
                }
            }
            if b.method.as_deref() == Some("client_credentials") {
                v["grant"] = json!("Client credentials");
            }
        }
        Ok(v)
    }
    fn free(&self, n: &str) -> Result<()> {
        if !name_ok(n) {
            return Err(Refusal("invalid or reserved remote name".into()).into());
        }
        if self.endpoints.contains_key(n) {
            return Err(refusal("duplicate", "remote already exists"));
        }
        Ok(())
    }
    fn nearest(&self) -> Result<Option<(PathBuf, Selection<'_>)>> {
        if self.directories.is_empty() && self.anonymous.is_empty() {
            return Ok(None);
        }
        for d in std::env::current_dir()?.ancestors() {
            if let Some(n) = self.directories.get(d) {
                return Ok(Some((d.to_owned(), Selection::Named(n))));
            }
            if let Some(c) = self.anonymous.get(d) {
                return Ok(Some((d.to_owned(), Selection::Anonymous(c))));
            }
            // A connection at the workspace root applies inside it. Never cross
            // the root to inherit a different project's connection.
            for marker in [".git", ".beads"] {
                match d.join(marker).symlink_metadata() {
                    Ok(_) => return Ok(None),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }
        Ok(None)
    }
    fn unnamed_bindings(&self) -> impl Iterator<Item = &authn::Binding> {
        self.anonymous
            .values()
            .filter_map(|c| c.binding.as_ref())
            .chain(self.connection.iter().map(|(_, b)| b))
            .chain(self.urls.values().map(|(b, _)| b))
    }
    pub(super) fn directory(&self) -> Result<bool> {
        Ok(self.nearest()?.is_some())
    }

    pub(super) fn has_login(&self, raw: &str) -> bool {
        endpoint(raw).is_ok_and(|uri| self.urls.contains_key(&uri))
    }

    pub(super) fn selected(&self) -> Result<bool> {
        Ok(self.ambient()?.is_some()
            || self.directory()?
            || self
                .connection_target()?
                .is_some_and(|t| t.binding.is_some()))
    }

    fn ambient(&self) -> Result<Option<String>> {
        if ambient_off() {
            return Ok(None);
        }
        if let Ok(n) = std::env::var("BDP_REMOTE") {
            if !n.is_empty() {
                return Ok(Some(n));
            }
        }
        if std::env::var("BDP_SCOPE").is_ok_and(|s| !s.trim().is_empty()) {
            return Ok(None);
        }
        match self.nearest()? {
            Some((_, Selection::Named(n))) => Ok(Some(n.to_owned())),
            Some((_, Selection::Anonymous(_))) => Ok(None),
            None => Ok(if read_connection()?.is_some() {
                None
            } else {
                self.default.clone()
            }),
        }
    }
    // The registry snapshot used for anonymous discovery must still describe
    // this registration before any pin or login can be committed.
    fn unchanged(&self, current: &Self, n: &str) -> Result<()> {
        anyhow::ensure!(
            self.lookup(n)? == current.lookup(n)?
                && self.preferences.get(n) == current.preferences.get(n)
                && self.generations.get(n) == current.generations.get(n)
                && self.bindings.get(n) == current.bindings.get(n)
                && self.pins.get(n) == current.pins.get(n),
            "remote changed during verification"
        );
        Ok(())
    }
    async fn observe(&self, n: &str) -> Result<Option<discovery::Discovery>> {
        let url = self.lookup(n)?;
        if !url.starts_with("http") {
            return Ok(None);
        }
        // A bound exact resource can lack a public descriptor. Never bypass
        // a previously learned identity, even if metadata disappears.
        let info = match discovery::public(url).await {
            Ok(info) => info,
            Err(_)
                if self.bindings.contains_key(n)
                    && self
                        .pins
                        .get(n)
                        .is_none_or(|v| v == &discovery::Pins::default()) =>
            {
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        if let Some(pins) = self.pins.get(n) {
            pins.check(&info.pins).map_err(|_| {
                refusal(
                    "conflict",
                    "remote identity changed, remove and re-add explicitly",
                )
            })?;
        }
        Ok(info.verified.then_some(info))
    }
    async fn verify(&self, n: &str) -> Result<bool> {
        let Some(info) = self.observe(n).await? else {
            return Ok(false);
        };
        if self.pins.get(n) != Some(&info.pins) {
            let location = path()?;
            let _lock = lock(&location)?;
            let mut current = Self::load()?;
            self.unchanged(&current, n)?;
            current.pins.insert(n.into(), info.pins);
            current.save(&location)?;
        }
        Ok(info.current)
    }
    pub async fn select(
        &self,
        explicit: Option<&str>,
    ) -> Result<(Option<String>, Option<authn::Binding>)> {
        let (scope, binding, _) = self.dispatch_target(explicit).await?;
        Ok((scope, binding))
    }
    pub(super) async fn dispatch_target(
        &self,
        explicit: Option<&str>,
    ) -> Result<(Option<String>, Option<authn::Binding>, bool)> {
        let raw = match explicit {
            Some(n) => n.to_owned(),
            None if ambient_off() => return Ok((None, None, false)),
            None => match self.ambient()? {
                Some(n) => n,
                None => {
                    if !std::env::var("BDP_SCOPE").is_ok_and(|s| !s.trim().is_empty()) {
                        if let Some((_, Selection::Anonymous(c))) = self.nearest()? {
                            if let Some(uri) = c.store.strip_prefix("remote:") {
                                if self
                                    .url_binding(uri)
                                    .or_else(|| c.binding.clone())
                                    .is_some_and(|b| b.signed_out)
                                {
                                    return Err(Refusal(
                                        "signed out, run bdp remote login URL".into(),
                                    )
                                    .into());
                                }
                                let binding = self.url_binding(uri).or_else(|| c.binding.clone());
                                let current = if binding.is_none() {
                                    let info = discovery::public(uri).await?;
                                    c.pins.check(&info.pins)?;
                                    info.current
                                } else {
                                    c.pins.verify(uri).await?;
                                    false
                                };
                                if let Some((_, pins)) = self.urls.get(uri) {
                                    pins.check(&c.pins)?;
                                }
                                return Ok((Some(uri.into()), binding, current));
                            }
                            return Ok((Some(c.store.clone()), None, false));
                        }
                    }
                    if let Some(t) = self.connection_target()? {
                        if let Some(binding) = t.binding {
                            if binding.signed_out {
                                return Err(
                                    Refusal("signed out, run bdp remote login URL".into()).into()
                                );
                            }
                            if let Some((_, pins)) = self.urls.get(&t.resource) {
                                pins.verify(&t.resource).await?;
                            }
                            return Ok((Some(t.resource), Some(binding), false));
                        }
                    }
                    return Ok((None, None, false));
                }
            },
        };
        if raw.starts_with("http://") || raw.starts_with("https://") {
            let resource = endpoint(&raw)?;
            if !ambient_off() {
                if let Some((binding, pins)) = self.urls.get(&resource) {
                    if binding.signed_out {
                        return Err(Refusal("signed out, run bdp remote login URL".into()).into());
                    }
                    pins.verify(&resource).await?;
                    return Ok((Some(resource), Some(binding.clone()), false));
                }
            }
            return Ok((Some(resource), None, true));
        }
        let current = self.verify(&raw).await?;
        Ok((
            Some(self.lookup(&raw)?.into()),
            self.bindings.get(&raw).cloned(),
            current,
        ))
    }
    // A prior generation remains readable only while the selection matches.
    fn url_binding(&self, uri: &str) -> Option<authn::Binding> {
        self.urls.get(uri).map(|(b, _)| b.clone())
    }
    fn connection_target(&self) -> Result<Option<LoginTarget>> {
        if std::env::var("BDP_SCOPE").is_ok_and(|s| !s.trim().is_empty()) {
            return Ok(None);
        }
        if let Some((_, Selection::Anonymous(c))) = self.nearest()? {
            return Ok(c.store.strip_prefix("remote:").map(|uri| LoginTarget {
                name: None,
                resource: uri.into(),
                binding: self.url_binding(uri).or_else(|| c.binding.clone()),
                stamp: Some(c.stamp.clone()),
            }));
        }
        let Some(c) = read_connection()? else {
            return Ok(None);
        };
        let Some(uri) = c.store.strip_prefix("remote:") else {
            return Ok(None);
        };
        let resource = if uri.contains("://") {
            endpoint(uri)?
        } else {
            endpoint(&format!("http://{uri}"))?
        };
        let binding = self
            .connection
            .as_ref()
            .filter(|(stamp, b)| *stamp == c.connected_at && b.resource == resource)
            .map(|(_, b)| b.clone());
        Ok(Some(LoginTarget {
            name: None,
            binding: self.url_binding(&resource).or(binding),
            resource,
            stamp: Some(c.connected_at),
        }))
    }
    fn save(&self, path: &Path) -> Result<()> {
        let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
        let mut opts = fs::OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.write(true).create_new(true).open(&tmp)?;
        let result = (|| -> Result<()> {
            file.write_all(&serde_json::to_vec_pretty(self)?)?;
            file.sync_all()?;
            fs::rename(&tmp, path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }
}

fn lock(location: &Path) -> Result<fs::File> {
    fs::create_dir_all(location.parent().unwrap())?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(location.with_extension("lock"))?;
    file.lock()?;
    Ok(file)
}
pub(super) fn local_store(store: &str) -> bool {
    let backend = store.strip_prefix("rust:").unwrap_or(store);
    ["inmem:", "git:", "fs:", "issues:", "pg:", "v0:"]
        .iter()
        .any(|prefix| backend.starts_with(prefix))
}

// Resolve relative paths once so a descendant never opens a different store.
fn absolute_store(store: String, dir: &Path) -> Result<String> {
    let spec = store.strip_prefix("rust:").unwrap_or(&store);
    let (kind, raw) = spec.split_once(':').context("invalid local store")?;
    match kind {
        "git" | "issues" | "fs" => {
            let raw = match (kind, raw) {
                ("git", "") => ".",
                ("fs", "") => "bdp-store",
                ("issues", "") => anyhow::bail!("issues requires a directory"),
                _ => raw,
            };
            let path = dir.join(raw);
            Ok(format!(
                "rust:{kind}:{}",
                path.to_str().context("non-UTF-8 store path")?
            ))
        }
        "pg" if raw.to_ascii_lowercase().contains("password") || raw.contains('@') => {
            anyhow::bail!("cannot remember database credentials")
        }
        "v0" => Ok(format!("rust:v0:{}", endpoint(raw)?)),
        _ => Ok(store),
    }
}

fn public_store(store: &str) -> &str {
    let backend = store.strip_prefix("rust:").unwrap_or(store);
    // Older connection files could contain inline database or URL credentials.
    if backend.starts_with("pg:") {
        "pg:"
    } else if (backend.starts_with("remote:") || backend.starts_with("v0:"))
        && store.contains(['@', '?', '#'])
    {
        "[private endpoint]"
    } else {
        store
    }
}

pub async fn connect(
    mode: OutputMode,
    target: Option<String>,
    clear: bool,
    protocol: Option<String>,
) -> Result<()> {
    anyhow::ensure!(
        mode != OutputMode::Jsonl,
        "connect expects markdown or json"
    );
    let location = path()?;
    let preference = Preference::parse(protocol.as_deref()).map_err(|e| Refusal(e.to_string()))?;
    let write = clear || target.is_some();
    let _lock = write.then(|| lock(&location)).transpose()?;
    let mut r = Registry::load()?;
    let dir = std::env::current_dir()?;
    if clear {
        r.directories.remove(&dir);
        r.anonymous.remove(&dir);
    } else if let Some(text) = target {
        anyhow::ensure!(
            protocol.is_none() || (text.contains(':') && !local_store(&text)),
            "--protocol requires an HTTP(S) URL"
        );
        if !text.contains(':') {
            r.lookup(&text)?;
            if let Some(info) = r.observe(&text).await? {
                if info.current {
                    verify_current(r.lookup(&text)?).await?;
                }
                r.pins.insert(text.clone(), info.pins);
            }
            anyhow::ensure!(
                !r.anonymous.contains_key(&dir),
                "run bdp disconnect before selecting a name"
            );
            r.directories.insert(dir.clone(), text);
        } else {
            anyhow::ensure!(
                !r.directories.contains_key(&dir),
                "run bdp disconnect before attaching a URL or local store"
            );
            let (store, pins, preference, verified) = if local_store(&text) {
                let text = absolute_store(text, &dir)?;
                open_store(&text)
                    .await
                    .map_err(|_| anyhow!("cannot open local scope"))?;
                (text, discovery::Pins::default(), None, false)
            } else {
                let raw = text.strip_prefix("remote:").unwrap_or(&text);
                let uri = if raw.starts_with("https://") || raw.starts_with("http://") {
                    endpoint(raw)?
                } else if raw
                    .rsplit_once(':')
                    .is_some_and(|(_, port)| port.parse::<u16>().is_ok())
                    && !raw.contains('/')
                {
                    endpoint(&format!("http://{raw}"))?
                } else {
                    anyhow::bail!("connect expects a registered name or HTTP(S) URL")
                };
                let info = discovery::public(&uri).await?;
                if info.current {
                    verify_current(&uri).await?;
                }
                (
                    format!("remote:{uri}"),
                    info.pins,
                    Some(preference),
                    info.verified,
                )
            };
            r.anonymous.insert(
                dir.clone(),
                Anonymous {
                    preference,
                    verified,
                    store,
                    stamp: now_utc(),
                    pins,
                    binding: None,
                },
            );
        }
    }
    let value = match r.nearest()? {
        Some((root, Selection::Named(n))) => {
            let mut row = json!({"name":n,"directory":root});
            if r.lookup(n)?.starts_with("http") {
                r.protocol(&mut row, n);
            }
            row
        }
        Some((root, Selection::Anonymous(c))) => {
            let mut row =
                json!({"store":public_store(&c.store),"connectedAt":c.stamp,"directory":root});
            if c.store.starts_with("remote:") {
                protocol_fields(
                    &mut row,
                    c.preference,
                    c.verified || c.binding.is_some() || c.pins != discovery::Pins::default(),
                );
            }
            row
        }
        None => match read_connection()? {
            Some(c) => {
                json!({"store":public_store(&c.store),"connectedAt":c.connected_at,"path":connection_path()?})
            }
            None => Value::Null,
        },
    };
    if write {
        r.save(&location)?;
    }
    if value.is_null() {
        return ok_null();
    }
    print_value(mode, &value)
}

#[derive(Parser)]
#[command(
    name = "bdp remote",
    about = "Personal HTTP(S), pipe:, stdio: and uds: services. Use bdp remote NAME COMMAND to project one."
)]
struct Manage {
    /// Suppress successful human output. JSON output is unchanged.
    #[arg(short = 'q', long, global = true)]
    quiet: bool,
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    Add {
        name: String,
        #[arg(value_name = "URI")]
        url: String,
        #[arg(long,value_parser=["auto","bdp","v0"])]
        protocol: Option<String>,
    },
    Providers {
        name: Option<String>,
    },
    Login {
        #[command(flatten)]
        targets: Targets,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long, group = "method")]
        browser: bool,
        #[arg(long, group = "method")]
        device: bool,
        #[arg(long, group = "method")]
        with_token: bool,
        #[arg(long, group = "method")]
        token_env: Option<String>,
    },
    Status {
        name: Option<String>,
        #[arg(long)]
        check: bool,
    },
    Whoami {
        #[command(flatten)]
        targets: Targets,
    },
    Logout {
        #[command(flatten)]
        targets: Targets,
        #[arg(long)]
        revoke: bool,
    },
    List,
    Show {
        name: String,
    },
    #[command(hide = true)]
    Rename {
        old: String,
        new: String,
    },
    Remove {
        name: String,
        #[arg(long)]
        force: bool,
    },
    Default {
        name: Option<String>,
        #[arg(long, conflicts_with = "name")]
        clear: bool,
    },
}
#[derive(clap::Args)]
struct Targets {
    #[arg(conflicts_with = "all")]
    names: Vec<String>,
    #[arg(long)]
    all: bool,
}
struct LoginTarget {
    name: Option<String>,
    resource: String,
    binding: Option<authn::Binding>,
    stamp: Option<String>,
}
// One signal listener spans the whole batch, including network verification.
struct Batch {
    signal: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>,
    cancelled: bool,
}
impl Batch {
    fn new() -> Result<Self> {
        #[cfg(unix)]
        let signal = {
            use tokio::signal::unix::{signal, SignalKind};
            let mut term = signal(SignalKind::terminate())?;
            let mut interrupt = signal(SignalKind::interrupt())?;
            async move {
                tokio::select! {_=term.recv()=>(),_=interrupt.recv()=>()}
            }
        };
        #[cfg(not(unix))]
        let signal = async {
            let _ = tokio::signal::ctrl_c().await;
        };
        Ok(Self {
            signal: Box::pin(signal),
            cancelled: false,
        })
    }
    async fn run<T>(&mut self, work: impl std::future::Future<Output = T>) -> Option<T> {
        if self.cancelled {
            return None;
        }
        tokio::select! {biased;
            _=&mut self.signal=>{self.cancelled=true;None}
            result=authn::BATCH.scope((),work)=>Some(result)
        }
    }
}
fn cancelled_row() -> Value {
    json!({"error":{"code":"cancelled","message":"operation cancelled"}})
}

enum BindFailure {
    Configuration,
    Interaction(String),
    Cancelled,
    Rejected,
    Conflict,
    Unavailable,
}

impl From<anyhow::Error> for BindFailure {
    fn from(_: anyhow::Error) -> Self {
        Self::Unavailable
    }
}

impl LoginTarget {
    fn check_selection(&self, prior: &Registry, current: &Registry) -> Result<(), BindFailure> {
        if let Some(n) = &self.name {
            // This name existed during preflight. Removal is a conflict too.
            return prior
                .unchanged(current, n)
                .map_err(|_| BindFailure::Conflict);
        }
        if prior.urls.get(&self.resource) != current.urls.get(&self.resource) {
            return Err(BindFailure::Conflict);
        }
        if self.stamp.is_none() {
            return if self.binding.as_ref().is_some_and(|b| b.signed_out)
                && current.url_binding(&self.resource) == self.binding
            {
                Ok(())
            } else {
                Err(BindFailure::Conflict)
            };
        }
        let selected = current.connection_target()?.ok_or(BindFailure::Conflict)?;
        if selected.stamp != self.stamp
            || selected.resource != self.resource
            || selected.binding != self.binding
        {
            return Err(BindFailure::Conflict);
        }
        Ok(())
    }

    async fn verify_pins(&self, observed: Option<&discovery::Pins>) -> Result<(), BindFailure> {
        if let Some(pins) = observed {
            if pins.scope.is_some() || pins.project_id.is_some() {
                let current = discovery::public(&self.resource).await?;
                pins.check(&current.pins)
                    .map_err(|_| BindFailure::Conflict)?;
            }
        }
        Ok(())
    }

    async fn check_access(
        &self,
        candidate: &authn::Binding,
        observed: Option<&discovery::Pins>,
    ) -> Result<(), BindFailure> {
        // Verify the selected service separately from the helper exchange.
        let auth = candidate.activate(&self.resource)?;
        tokio::time::timeout(
            std::time::Duration::from_secs(35),
            bdp_protocol::RemoteScope::connect_protected(&self.resource, Box::new(auth)),
        )
        .await
        .map_err(|_| BindFailure::Unavailable)?
        .map_err(|e| match e {
            p::BdpError::Backend(msg)
                if matches!(
                    msg.as_str(),
                    "capabilities discovery failed: http 401"
                        | "capabilities discovery failed: http 403"
                ) =>
            {
                BindFailure::Rejected
            }
            _ => BindFailure::Unavailable,
        })?;
        self.verify_pins(observed).await?;
        Ok(())
    }
    async fn bind(
        &self,
        prior: &Registry,
        location: &Path,
        observed: Option<discovery::Pins>,
        candidate: &mut authn::Binding,
    ) -> Result<(), BindFailure> {
        // Check before sending credentials and again under the commit lock.
        // No protected discovery or provider cleanup runs under this lock.
        self.check_selection(prior, &Registry::load()?)?;
        self.verify_pins(observed.as_ref()).await?;
        self.check_access(candidate, observed.as_ref()).await?;
        candidate.capture_display().await;
        let _guard = lock(location)?;
        let mut fresh = Registry::load()?;
        self.check_selection(prior, &fresh)?;
        candidate.activate(&self.resource)?;
        if let Some(n) = &self.name {
            // Protected capabilities verified BDP even for a private root.
            fresh.pins.insert(n.clone(), observed.unwrap_or_default());
            fresh.bindings.insert(n.clone(), candidate.clone());
        } else {
            if self.stamp.is_some() {
                if let Some((dir, Selection::Anonymous(c))) = fresh.nearest()? {
                    if let Some(pins) = &observed {
                        pins.check(&c.pins).map_err(|_| BindFailure::Conflict)?;
                    }
                    fresh.anonymous.get_mut(&dir).unwrap().verified = true;
                }
            }
            for record in fresh.anonymous.values_mut() {
                if record
                    .binding
                    .as_ref()
                    .is_some_and(|b| b.resource == self.resource)
                {
                    record.binding = None;
                }
            }
            if fresh
                .connection
                .as_ref()
                .is_some_and(|(_, b)| b.resource == self.resource)
            {
                fresh.connection = None;
            }
            fresh.urls.insert(
                self.resource.clone(),
                (candidate.clone(), observed.unwrap_or_default()),
            );
        }
        fresh.save(location)?;
        Ok(())
    }

    fn row(&self, mode: OutputMode, mut value: Value) -> Value {
        if mode == OutputMode::Markdown {
            let name = self.name.as_deref().unwrap_or("current connection");
            let provider = value["providerName"]
                .as_str()
                .or_else(|| value["provider"].as_str())
                .or_else(|| self.binding.as_ref().map(|b| b.provider.as_str()))
                .unwrap_or("none");
            let subject = value["providerReportedSubject"].as_str();
            let mut text = if value["bound"] == true {
                let suffix = subject
                    .map(|s| format!(" as {s} (helper-reported)"))
                    .unwrap_or_default();
                format!("Logged in to {name} with {provider}{suffix}.")
            } else if value["removed"] == true {
                let suffix = self
                    .binding
                    .as_ref()
                    .and_then(|b| b.helper_subject.as_deref())
                    .map(|s| format!(" as {s} (helper-reported)"))
                    .unwrap_or_default();
                let mut text = format!("Logged out of {name} with {provider}{suffix}.");
                let others = value["aliases"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .filter(|n| *n != name)
                    .collect::<Vec<_>>();
                if !others.is_empty() {
                    text.push_str(&format!(" Also signed out of {}.", others.join(", ")));
                }
                if value["helperLogout"] == "skippedUntrusted" {
                    text.push_str(" Local only. Helper trust changed.");
                }
                if value["helperLogout"] == "unsupported" {
                    text.push_str(" Local only. Helper logout unsupported.");
                }
                text
            } else {
                format!("{name} ({provider})")
            };
            if let Some(message) = value["error"]["message"].as_str() {
                text.push_str(&format!("\nError: {message}"));
            }
            return json!(text);
        }
        if let Some(n) = &self.name {
            // This registry embeds the binding in each selection. Removing a
            // selection cannot leave a detached entry in a separate login book.
            if n == &self.resource {
                let count = if value.get("removed").is_some() {
                    "alsoRemoved"
                } else {
                    "unboundLogins"
                };
                value[count] = json!(0);
            }
            value["name"] = json!(n);
        }
        value
    }
}

fn placement(v: &Value) -> &'static str {
    match (v["userDefault"] == true, v["directoryDefault"] == true) {
        (true, true) => "user, directory",
        (true, false) => "user",
        (false, true) => "directory",
        _ => "none",
    }
}
fn providers(resource: Option<&str>, mode: OutputMode) -> Result<Value> {
    let catalog = authn::catalog(resource)?;
    if mode != OutputMode::Markdown {
        return Ok(catalog);
    }
    let mut rows = vec![("ID", "METHOD", "APPLIES TO")];
    for row in catalog.as_array().unwrap() {
        let scope = match (row["newLogin"].as_bool(), row["eligible"].as_bool()) {
            (Some(true), Some(false)) => "new login (unavailable here)",
            (Some(true), _) => "new login (--provider required)",
            (_, Some(true)) => "configured for this endpoint",
            (_, Some(false)) => "configured for other endpoints",
            (_, None) => "configured endpoints only",
        };
        rows.push((
            row["id"].as_str().unwrap(),
            row["methods"][0].as_str().unwrap(),
            scope,
        ));
    }
    let x = rows.iter().map(|r| r.0.len()).max().unwrap();
    let y = rows.iter().map(|r| r.1.len()).max().unwrap();
    Ok(json!(rows
        .iter()
        .map(|(id, method, scope)| format!("{id:x$}  {method:y$}  {scope}"))
        .collect::<Vec<_>>()
        .join("\n")))
}
fn table(rows: &[Value], identity: bool) -> Value {
    let mut data = vec![if identity {
        vec!["REMOTE", "PROVIDER", "IDENTITY", "SOURCE"]
    } else {
        vec!["NAME", "AUTH", "DEFAULT", "PROTOCOL", "ENDPOINT"]
    }];
    for row in rows {
        let name = row["name"].as_str().unwrap_or("current connection");
        let provider = row["providerName"].as_str().unwrap_or("none");
        data.push(if identity {
            let subject = row["helperSubject"].as_str();
            vec![
                name,
                provider,
                subject.unwrap_or("unknown"),
                row["error"]["message"]
                    .as_str()
                    .unwrap_or(if subject.is_some() {
                        "helper-reported"
                    } else {
                        "unknown"
                    }),
            ]
        } else {
            vec![
                name,
                if row["loginState"] == "signedOut" {
                    "signed out"
                } else {
                    provider
                },
                placement(row),
                protocol_label(row, false),
                row["uri"].as_str().unwrap_or("-"),
            ]
        });
    }
    let widths: Vec<_> = (0..data[0].len() - 1)
        .map(|i| data.iter().map(|r| r[i].chars().count()).max().unwrap())
        .collect();
    json!(data
        .iter()
        .map(|row| row
            .iter()
            .enumerate()
            .map(|(i, value)| {
                let width = widths.get(i).copied().unwrap_or_default();
                format!("{value:width$}")
            })
            .collect::<Vec<_>>()
            .join("  "))
        .collect::<Vec<_>>()
        .join("\n"))
}
fn protocol_label(row: &Value, detail: bool) -> &'static str {
    match (
        row["protocol"] == "bdp",
        row["protocolPreference"].as_str(),
        detail,
    ) {
        (true, Some("bdp"), true) => "BDP (forced)",
        (true, Some("auto"), true) => "BDP (auto-detected)",
        (false, Some("bdp"), true) => "BDP (forced, unverified)",
        (true, _, _) | (_, Some("bdp"), _) => "BDP",
        _ => "auto",
    }
}
fn show_entry(v: &Value) -> Value {
    let field = |k: &str| v[k].as_str().unwrap_or("unknown");
    let identity = v["helperSubject"]
        .as_str()
        .map(|s| format!("{s} (helper-reported)"))
        .unwrap_or_else(|| "unknown".into());
    let login = if v["loginState"] == "signedIn" {
        "signed in"
    } else {
        "signed out"
    };
    let mut text = format!(
        "Endpoint: {}\nProtocol: {}\nDefault: {}\nProject: {}\nProvider: {}\nConfiguration: {}\nIdentity: {identity}\nLogin: {login}",
        field("uri"),
        protocol_label(v, true),
        placement(v),
        field("projectId"),
        v["providerName"].as_str().unwrap_or("none"),
        v["provider"].as_str().unwrap_or("none"),
    );
    if let Some(grant) = v["grant"].as_str() {
        text.push_str(&format!("\nGrant: {grant}"));
    }
    json!(text)
}
impl Targets {
    // A URL may confirm an existing connection, never redirect login.
    fn login_targets(self, r: &Registry) -> Result<Vec<LoginTarget>> {
        if let [url] = self.names.as_slice() {
            if url.contains("://") {
                let expected = endpoint(url)?;
                let target = r
                    .connection_target()?
                    .filter(|t| t.resource == expected)
                    .or_else(|| {
                        r.url_binding(&expected)
                            .filter(|b| b.signed_out)
                            .map(|binding| LoginTarget {
                                name: None,
                                resource: expected,
                                binding: Some(binding),
                                stamp: None,
                            })
                    })
                    .ok_or_else(|| {
                        refusal("missing", "URL must match the connected HTTP service")
                    })?;
                return Ok(vec![target]);
            }
        }
        self.resolve(r)
    }

    // A URL addresses only an unnamed login. Never guess between different
    // directory accounts, consult a workspace, or promote a named binding.
    fn account_targets(self, r: &Registry) -> Result<Vec<LoginTarget>> {
        if !self.names.iter().any(|s| s.contains("://")) {
            return self.resolve(r);
        }
        if self.all || self.names.len() != 1 {
            return Err(Refusal("give one URL or remote names".into()).into());
        }
        let resource = endpoint(&self.names[0])?;
        if !resource.starts_with("http://") && !resource.starts_with("https://") {
            return Err(Refusal("expected an HTTP(S) service URL".into()).into());
        }
        let mut matches = r
            .unnamed_bindings()
            .filter(|b| b.resource == resource && !b.signed_out);
        let binding = matches.next();
        if let Some(b) = binding {
            if matches.any(|other| !b.same_account(other)) {
                return Err(refusal(
                    "conflict",
                    "multiple unnamed accounts, select a directory",
                ));
            }
        }
        Ok(vec![LoginTarget {
            name: Some(resource.clone()),
            binding: binding.cloned().or_else(|| r.url_binding(&resource)),
            resource,
            stamp: None,
        }])
    }

    fn resolve(self, r: &Registry) -> Result<Vec<LoginTarget>> {
        let mut names = if self.all {
            r.endpoints.keys().cloned().collect()
        } else if self.names.is_empty() {
            if ambient_off() {
                return Err(refusal(
                    "missing",
                    "BDP_NO_PERSONAL_REMOTES is set, give a name or URL",
                ));
            }
            match r.ambient()? {
                Some(n) => vec![n],
                None => return Ok(vec![r.connection_target()?.context("select a remote")?]),
            }
        } else {
            self.names
        };
        let mut seen = std::collections::BTreeSet::new();
        names.retain(|n| seen.insert(n.clone()));
        names
            .into_iter()
            .map(|n| {
                Ok(LoginTarget {
                    resource: r.lookup(&n)?.to_owned(),
                    binding: r.bindings.get(&n).cloned(),
                    name: Some(n),
                    stamp: None,
                })
            })
            .collect()
    }
}
pub fn management(words: &[String]) -> bool {
    words.first().is_some_and(|s| s == "remote")
        && words
            .get(1)
            .is_none_or(|v| VERBS.contains(&v.as_str()) || v.starts_with('-'))
}
pub async fn manage(words: Vec<String>, mode: OutputMode) -> Result<()> {
    let json = mode == OutputMode::Json
        || words
            .iter()
            .take_while(|s| *s != "--")
            .any(|s| s == "--json");
    match manage_inner(words, mode).await {
        Err(e) if json && !e.is::<Reported>() => {
            let error = match e.downcast_ref::<PublicError>() {
                Some(public) => public.0.clone(),
                None if e.is::<Refusal>() => {
                    json!({"code":"invalid","message":"invalid remote arguments"})
                }
                None => json!({"code":"unavailable","message":"remote operation unavailable"}),
            };
            print_read(&json!({"error":error}), OutputMode::Json)?;
            Err(e.context(Reported))
        }
        result => result,
    }
}

async fn manage_inner(words: Vec<String>, mode: OutputMode) -> Result<()> {
    let cli = match Manage::try_parse_from(words) {
        Ok(c) => c,
        // Clap diagnostics can include invalid credential values or private launch arguments.
        Err(e) if e.use_stderr() => {
            return Err(Refusal("invalid remote arguments, see bdp remote --help".into()).into());
        }
        Err(e) => {
            e.print()?;
            return Ok(());
        }
    };
    let mode = if cli.json { OutputMode::Json } else { mode };
    if mode == OutputMode::Jsonl && !matches!(cli.command, Command::List) {
        return Err(Refusal("JSONL requires remote list".into()).into());
    }
    let quiet = cli.quiet && mode == OutputMode::Markdown;
    if matches!(cli.command, Command::Providers { name: None }) {
        let catalog = providers(None, mode)?;
        return if quiet {
            Ok(())
        } else {
            print_read(&catalog, mode)
        };
    }
    let location = path()?;
    // Serialize account mutation across CLI processes without locking out
    // registration edits during interactive login or service verification.
    let _lifecycle = if matches!(cli.command, Command::Login { .. } | Command::Logout { .. }) {
        fs::create_dir_all(location.parent().unwrap())?;
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(location.with_extension("accounts.lock"))?;
        file.try_lock()
            .map_err(|_| refusal("conflict", "another account operation is active"))?;
        Some(file)
    } else {
        None
    };
    let write = !matches!(
        cli.command,
        Command::List
            | Command::Providers { .. }
            | Command::Status { .. }
            | Command::Whoami { .. }
            | Command::Show { .. }
            | Command::Default {
                name: None,
                clear: false,
                ..
            }
    );
    let save_once = write && !matches!(cli.command, Command::Login { .. });
    let _lock = save_once.then(|| lock(&location)).transpose()?;
    let mut r = Registry::load()?;
    let mut failed = false;
    let value = match cli.command {
        Command::Providers { name } => {
            let name = name.context("missing name")?;
            let resource = r.lookup(&name)?;
            providers(Some(resource), mode)?
        }
        Command::Login {
            targets,
            provider,
            browser,
            device,
            with_token,
            token_env,
        } => {
            if browser || device || with_token || token_env.is_some() {
                return Err(refusal(
                    "unsupported",
                    "select a configured helper with --provider",
                ));
            }
            let single_name = !targets.all && targets.names.len() == 1;
            let mut plans = vec![];
            for target in targets.login_targets(&r)? {
                let saved = target.binding.as_ref().map(|b| b.provider.as_str());
                let registered = target.name.as_deref().filter(|n| name_ok(n));
                let plan =
                    authn::choose(&target.resource, provider.as_deref().or(saved), registered)?;
                if plan.new_login() {
                    let verified = target
                        .binding
                        .as_ref()
                        .is_some_and(|b| b.new_login && !b.signed_out);
                    if !single_name || registered.is_none() || (provider.is_none() && !verified) {
                        let name = if single_name {
                            registered.unwrap_or("NAME")
                        } else {
                            "NAME"
                        };
                        let message = format!(
                            "Use bdp remote login {name} --provider ID for a new login. See bdp remote providers {name}"
                        );
                        return Err(refusal("invalid", &message));
                    }
                }
                plans.push((target, plan));
            }
            let mut rows = vec![];
            let mut batch = Batch::new()?;
            for (target, plan) in plans {
                let attempted = plan.provider().to_owned();
                let result = batch
                    .run(async {
                        let current = Registry::load().map_err(|_| BindFailure::Unavailable)?;
                        target.check_selection(&r, &current)?;
                        let approved = match &target.binding {
                            _ if provider.is_some() => true,
                            Some(previous) if plan.changed(previous) => {
                                return Err(BindFailure::Configuration);
                            }
                            Some(previous) => plan.matches(previous),
                            None => false,
                        };
                        let reuse = plan
                            .reuse(
                                current
                                    .bindings
                                    .values()
                                    .chain(current.unnamed_bindings()),
                                approved,
                            )
                            .map_err(|_| BindFailure::Configuration)?;
                        let observed = match &target.name {
                            Some(n) => match r.pins.get(n) {
                                Some(pins) => Some(pins.clone()),
                                None if plan.new_login()=>None,
                                None => discovery::public(&target.resource)
                                    .await
                                    .ok()
                                    .map(|d| d.pins),
                            },
                            None if target.stamp.is_none() => r.urls.get(&target.resource).map(|(_,pins)|pins.clone()),
                            None if r.urls.contains_key(&target.resource) => r.urls.get(&target.resource).map(|(_,pins)|pins.clone()),
                            None => match r.nearest()? {
                                Some((_, Selection::Anonymous(c))) => Some(c.pins.clone()),
                                _ => None,
                            },
                        };
                        let active=current.bindings.iter().find(|(_,b)|plan.matches(b)).map(|(n,_)|n.clone());
                        let (mut binding, action) = plan.login(reuse).await.map_err(|e| {
                            if e.is::<authn::Cancelled>() {
                                BindFailure::Cancelled
                            } else if e.is::<authn::InteractionRequired>() {
                                BindFailure::Interaction(if reuse{
                                    let command=active.map(|name|format!("remote logout {name}")).unwrap_or_else(||"remote logout from the active connection".into());
                                    format!("interaction required, run {command} first. This signs out all shared aliases")
                                }else{"interaction required, sign in with the configured helper".into()})
                            } else {
                                BindFailure::Unavailable
                            }
                        })?;
                        if let Err(failure)=target.bind(&r, &location, observed, &mut binding).await {
                            // A failed URL recovery must leave the helper ready for
                            // a new explicit login. Never mutate a shared session.
                            if action=="completed" && !reuse && target.name.is_none()
                                && target.binding.as_ref().is_some_and(|b| b.signed_out)
                                && !matches!(failure,BindFailure::Conflict) {
                                let _=binding.logout().await;
                            }
                            return Err(failure);
                        }
                        let mut row = json!({"provider":binding.provider,"bound":true,"helperLogin":action});
                        binding.describe(&mut row);
                        if mode == OutputMode::Markdown {
                            row["providerReportedSubject"] = json!(binding.helper_subject);
                        }
                        Ok::<_, BindFailure>(row)
                    })
                    .await;
                let row = match result {
                    Some(Ok(row)) => row,
                    failure => {
                        failed = true;
                        let reason = failure.and_then(Result::err);
                        let (code, message) = match reason.as_ref() {
                            Some(BindFailure::Conflict) => {
                                ("conflict", "login destination changed")
                            }
                            Some(BindFailure::Configuration) => (
                                "conflict",
                                "helper changed or configuration conflicts. After verifying an upgrade use remote login NAME --provider ID. For legacy pins or changed config run remote logout NAME first (affects shared aliases)",
                            ),
                            Some(BindFailure::Interaction(detail)) => {
                                ("unavailable", detail.as_str())
                            }
                            Some(BindFailure::Rejected) => {
                                ("rejected", "service rejected credential")
                            }
                            Some(BindFailure::Unavailable) => {
                                ("unavailable", "login verification or storage failed")
                            }
                            Some(BindFailure::Cancelled) | None => {
                                batch.cancelled = true;
                                ("cancelled", "login cancelled")
                            }
                        };
                        let mut row = json!({"error":{"code":code,"message":message}});
                        if mode == OutputMode::Markdown {
                            row["provider"] = json!(attempted);
                        }
                        row
                    }
                };
                rows.push(target.row(mode, row));
            }
            Value::Array(rows)
        }
        Command::Status { name, check } => {
            let n = match name {
                Some(n) => n,
                None => r
                    .ambient()?
                    .ok_or_else(|| refusal("missing", "select a named remote"))?,
            };
            let target = Targets {
                names: vec![n.clone()],
                all: false,
            }
            .resolve(&r)?
            .remove(0);
            let mut row = json!({"name":n,"checked":check});
            let active = target.binding.as_ref().filter(|b| !b.signed_out);
            if let Some(b) = active {
                b.describe(&mut row);
                row["method"] = json!(b.method.as_deref().unwrap_or("helper"));
            }
            if check {
                let result = async {
                    let b = active.ok_or(BindFailure::Unavailable)?;
                    let observed = r.pins.get(&n);
                    target.verify_pins(observed).await?;
                    target.check_access(b, observed).await?;
                    target.check_selection(&r, &Registry::load()?)
                }
                .await;
                match result {
                    Ok(()) => row["accepted"] = json!(true),
                    Err(reason) => {
                        failed = true;
                        let code = match reason {
                            BindFailure::Rejected => {
                                row["accepted"] = json!(false);
                                "rejected"
                            }
                            BindFailure::Conflict => "conflict",
                            _ => "unavailable",
                        };
                        row["error"] =
                            json!({"code":code,"message":"protected access check failed"});
                    }
                }
            }
            if mode == OutputMode::Markdown {
                let mut text = format!("Remote: {n}");
                if let Some(b) = active {
                    let method = b.method.as_deref().unwrap_or("helper");
                    text.push_str(&format!(
                        "\nProvider: {}\nConfiguration: {}\nMethod: {method}\nCredential source: {}",
                        row["providerName"].as_str().unwrap_or("unknown"), b.provider,
                        b.source_label()
                    ));
                    if method == "client_credentials" {
                        text.push_str("\nGrant: Client credentials");
                    }
                    if let Some(process_only) = b.process_only {
                        text.push_str(if process_only {
                            "\nCache policy: process only"
                        } else {
                            "\nCache policy: private disk when available"
                        });
                    }
                } else {
                    text.push_str("\nProvider: none");
                }
                let access = match row["accepted"].as_bool() {
                    Some(true) => "accepted",
                    Some(false) => "rejected",
                    None if !check => "not checked",
                    None if row["error"]["code"] == "conflict" => "unavailable (selection changed)",
                    None => "unavailable",
                };
                json!(format!("{text}\nAccess: {access}"))
            } else {
                row
            }
        }
        Command::Whoami { targets } => {
            let mut rows = vec![];
            let mut batch = Batch::new()?;
            for target in targets.account_targets(&r)? {
                let result = batch
                    .run(async {
                        match &target.binding {
                            Some(b) => b.identity().await,
                            None => Ok(json!({"kind":"unknown"})),
                        }
                    })
                    .await;
                let mut row = match result {
                    Some(Ok(row)) => row,
                    Some(Err(e)) if !e.is::<authn::Cancelled>() => {
                        failed = true;
                        json!({"kind":"unavailable","error":{"code":"unavailable","message":"identity unavailable"}})
                    }
                    _ => {
                        batch.cancelled = true;
                        failed = true;
                        json!({"kind":"unavailable","error":cancelled_row()["error"]})
                    }
                };
                if let Some(kind) = row.as_object_mut().unwrap().remove("kind") {
                    row["state"] = kind;
                }
                if row.get("providerName").is_none() {
                    if let Some(b) = &target.binding {
                        b.describe(&mut row);
                    } else {
                        row["loginState"] = json!("signedOut");
                    }
                }
                rows.push(target.row(OutputMode::Json, row));
            }
            if mode == OutputMode::Markdown {
                table(&rows, true)
            } else {
                Value::Array(rows)
            }
        }
        Command::Logout { targets, revoke } => {
            let mut rows = vec![];
            let mut batch = Batch::new()?;
            let mut done: Vec<(authn::Binding, Value)> = vec![];
            for target in targets.account_targets(&r)? {
                if batch.run(std::future::ready(())).await.is_none() {
                    failed = true;
                    rows.push(target.row(mode, json!({"removed":false,"aliases":[],"directories":[],"revocation":"notRequested",
                        "error":cancelled_row()["error"]})));
                    continue;
                }
                if target.name.as_deref() == Some(&target.resource)
                    && target.binding.as_ref().is_some_and(|b| b.signed_out)
                {
                    rows.push(target.row(mode,json!({"removed":false,"aliases":[],"directories":[],"revocation":"notRequested","loginState":"signedOut"})));
                    continue;
                }
                let Some(b) = target.binding.as_ref().filter(|b| !b.signed_out) else {
                    failed = true;
                    rows.push(target.row(mode, json!({"removed":false,"aliases":[],"directories":[],"revocation":"notRequested",
                        "error":{"code":"unavailable","message":"no selected login"}})));
                    continue;
                };
                if let Some((_, previous)) = done.iter().find(|(key, _)| key.same_account(b)) {
                    let mut copy = previous.clone();
                    b.describe(&mut copy);
                    copy["loginState"] = json!("signedOut");
                    rows.push(target.row(mode, copy));
                    continue;
                }
                // Persist sign-out before invoking the helper. On an unconfirmed
                // reply restore this account group under the same registry lock.
                let prior = r.clone();
                // One helper logout affects every reference to that exact
                // credential. Retain the choice for a later explicit login.
                let mut aliases = vec![];
                for (name, stored) in &mut r.bindings {
                    if stored.same_account(b) {
                        aliases.push(name.clone());
                        stored.sign_out();
                    }
                }
                let mut directories: Vec<_> = r
                    .directories
                    .iter()
                    .filter(|(_, n)| aliases.contains(n))
                    .map(|(dir, _)| dir.clone())
                    .collect();
                for (stored, _) in r.urls.values_mut() {
                    if stored.same_account(b) {
                        stored.sign_out();
                    }
                }
                for (dir, anonymous) in &mut r.anonymous {
                    if let Some(stored) = anonymous.binding.as_mut().filter(|v| v.same_account(b)) {
                        directories.push(dir.clone());
                        stored.sign_out();
                    }
                }
                if let Some((_, stored)) = r.connection.as_mut().filter(|(_, v)| v.same_account(b))
                {
                    stored.sign_out();
                }
                r.save(&location)?;
                let outcome = match batch.run(b.logout()).await {
                    Some(Ok(outcome)) => outcome,
                    err => {
                        r = prior;
                        r.save(&location)?;
                        failed = true;
                        let cancelled =
                            err.is_none_or(|e| e.is_err_and(|e| e.is::<authn::Cancelled>()));
                        batch.cancelled |= cancelled;
                        let problem = if cancelled {
                            cancelled_row()["error"].clone()
                        } else {
                            json!({"code":"unavailable","message":"logout incomplete"})
                        };
                        rows.push(target.row(
                            mode,
                            json!({"removed":false,"aliases":[],"directories":[],
                            "revocation":"notRequested","error":problem}),
                        ));
                        continue;
                    }
                };
                let mut row = json!({"removed":true,"aliases":aliases,"directories":directories,"helperLogout":outcome,
                    "revocation":if revoke{"unsupported"}else{"notRequested"}});
                if revoke {
                    failed = true;
                    row["error"] =
                        json!({"code":"unavailable","message":"logout or revocation incomplete"});
                }
                b.describe(&mut row);
                row["loginState"] = json!("signedOut");
                done.push((b.clone(), row.clone()));
                rows.push(target.row(mode, row));
            }
            Value::Array(rows)
        }
        Command::List => {
            let rows = r
                .endpoints
                .keys()
                .map(|n| r.entry(n))
                .collect::<Result<Vec<_>>>()?;
            if mode == OutputMode::Markdown {
                table(&rows, false)
            } else {
                Value::Array(rows)
            }
        }
        Command::Show { name } => {
            let row = r.entry(&name)?;
            if mode == OutputMode::Markdown {
                show_entry(&row)
            } else {
                row
            }
        }
        Command::Add {
            name,
            url,
            protocol,
        } => {
            let preference = Preference::parse(protocol.as_deref())?;
            r.free(&name)?;
            let url = endpoint(&url)?;
            if url.starts_with("http") {
                r.preferences.insert(name.clone(), preference);
            }
            r.generations.insert(name.clone(), new_idempotency_key());
            r.endpoints.insert(name.clone(), url);
            r.entry(&name)?
        }
        Command::Rename { old, new } => {
            r.free(&new)?;
            r.lookup(&old)?;
            if let Some(pref) = r.preferences.remove(&old) {
                r.preferences.insert(new.clone(), pref);
            }
            if let Some(b) = r.bindings.remove(&old) {
                r.bindings.insert(new.clone(), b);
            }
            if let Some(generation) = r.generations.remove(&old) {
                r.generations.insert(new.clone(), generation);
            }
            if let Some(pins) = r.pins.remove(&old) {
                r.pins.insert(new.clone(), pins);
            }
            let url = r.endpoints.remove(&old).unwrap();
            r.endpoints.insert(new.clone(), url);
            for label in r.directories.values_mut().chain(r.default.iter_mut()) {
                if *label == old {
                    *label = new.clone()
                }
            }
            json!(new)
        }
        Command::Remove { name, force } => {
            r.lookup(&name)?;
            let directories: Vec<_> = r
                .directories
                .iter()
                .filter(|(_, v)| *v == &name)
                .map(|(k, _)| k.clone())
                .collect();
            let user = r.default.as_ref() == Some(&name);
            if !force
                && r.default
                    .iter()
                    .chain(r.directories.values())
                    .any(|n| n == &name)
            {
                return Err(anyhow::Error::new(Refusal(format!(
                    "user default {user}, directories {directories:?}, clear or specify --force"
                )))
                .context(PublicError(json!({
                    "code":"referenced","message":"remote in use",
                    "directories":directories,"userDefault":user
                }))));
            }
            if r.default.as_ref() == Some(&name) {
                r.default = None
            }
            r.directories.retain(|_, v| v != &name);
            r.preferences.remove(&name);
            r.generations.remove(&name);
            r.pins.remove(&name);
            // Only retire the local selection. Removing a name must never
            // invoke an external helper or invalidate a shared account.
            let retired = r.bindings.remove(&name).is_some_and(|b| {
                !b.signed_out
                    && !r
                        .bindings
                        .values()
                        .chain(r.unnamed_bindings())
                        .any(|other| b.same_account(other))
            });
            r.endpoints.remove(&name);
            json!({"name":name,"userDefault":user,"directories":directories,"loginRemoved":retired})
        }
        Command::Default { name, clear } => {
            if let Some(n) = &name {
                r.lookup(n)?;
            }
            if clear || name.is_some() {
                r.default = name
            }
            r.default.as_ref().map_or(json!({}), |n| json!({"name":n}))
        }
    };
    if save_once {
        r.save(&location)?;
    }
    if !quiet || failed {
        print_read(&value, mode)?;
    }
    if failed {
        let err = anyhow::anyhow!("one or more remote operations failed");
        return Err(if mode == OutputMode::Json {
            err.context(Reported)
        } else {
            err
        });
    }
    Ok(())
}

pub(super) fn reference<'a>(text: &'a str) -> Result<(Option<&'a str>, wire::WireResourceId)> {
    let (alias, path) = match text.strip_prefix("//") {
        Some(s) => {
            let (alias, id) = s
                .split_once('/')
                .ok_or_else(|| Refusal("expected //NAME/id".into()))?;
            if !name_ok(alias) {
                return Err(Refusal("invalid remote name".into()).into());
            }
            (Some(alias), id)
        }
        None => (None, text),
    };
    let normalized = path.to_ascii_lowercase();
    if path.chars().any(char::is_control)
        || path.contains('\\')
        || ["%2f", "%5c", "%40", "%2e", "%25"]
            .iter()
            .any(|sep| normalized.contains(sep))
    {
        return Err(Refusal("ambiguous resource path".into()).into());
    }
    let (id, rev) = match path.split_once('@') {
        None => (path, None),
        Some((_, r)) if r.is_empty() || r.contains(['@', '/']) => {
            return Err(Refusal("expected one nonempty revision".into()).into());
        }
        Some((id, "current" | "unpinned")) => (id, None),
        Some((id, r)) => (id, Some(r.to_owned())),
    };
    if id.split('/').any(|s| matches!(s, "" | "." | "..")) {
        return Err(Refusal("invalid resource ID".into()).into());
    }
    Ok((
        alias,
        wire::WireResourceId {
            scope: None,
            id: id.into(),
            rev,
        },
    ))
}

/// Expand only parameters declared as references. No JSON tree walk or
/// rewriting of arbitrary strings, and no rerouting of the enclosing Call.
pub fn qualify(member: &Value, arguments: &mut serde_json::Map<String, Value>) -> Result<()> {
    for d in member["body"]["signature"]["parameters"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let Some(v) = d["name"].as_str().and_then(|key| arguments.get_mut(key)) else {
            continue;
        };
        let ty = &d["type"];
        let lumen = d
            .pointer("/metadata/lumen/type")
            .and_then(Value::as_str)
            .map(|t| t.split_whitespace().collect::<String>());
        let list = matches!(ty["kind"].as_str(), Some("array" | "set"))
            && ty["element"]["kind"] == "ref"
            || lumen.as_deref() == Some("[ResourceRef]");
        if !list && ty["kind"] != "ref" && lumen.as_deref() != Some("ResourceRef") {
            continue;
        }
        let element = if list { &ty["element"] } else { ty };
        let refs: &mut [Value] = if list {
            v.as_array_mut()
                .ok_or_else(|| Refusal("expected a resource reference collection".into()))?
        } else {
            std::slice::from_mut(v)
        };
        for obj in refs {
            let id = obj["id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| Refusal("expected a resource reference".into()))?;
            let shorthand = id.starts_with("//") || id.contains('@');
            if shorthand && obj.as_object().is_none_or(|o| o.len() != 1) {
                return Err(Refusal("conflicting resource reference components".into()).into());
            }
            let (alias, mut r) = if shorthand {
                reference(id)?
            } else {
                (
                    None,
                    serde_json::from_value::<wire::WireResourceId>(obj.clone())
                        .map_err(|_| Refusal("invalid resource reference".into()))?,
                )
            };
            if (ty["localOnly"] == true || element["localOnly"] == true)
                && (alias.is_some() || r.scope.is_some())
            {
                return Err(Refusal("expected a local reference".into()).into());
            }
            if (ty["pinned"] == true || element["pinned"] == true)
                && r.rev.as_deref().is_none_or(str::is_empty)
            {
                return Err(Refusal("expected a pinned reference".into()).into());
            }
            if !shorthand {
                continue;
            }
            if let Some(alias) = alias {
                let registry = Registry::load()?;
                let url = registry.lookup(alias)?;
                if !url.starts_with("http://") && !url.starts_with("https://") {
                    return Err(Refusal(
                        "local transports cannot be embedded in a reference".into(),
                    )
                    .into());
                }
                r.scope = Some(url.into())
            }
            *obj = serde_json::to_value(r)?;
        }
        if list && ty["kind"] == "set" {
            let mut seen = std::collections::HashSet::new();
            v.as_array_mut()
                .unwrap()
                .retain(|item| seen.insert(item.clone()));
        }
    }
    Ok(())
}

/// Resolve a set of operands before contacting any endpoint. Stage complete
/// results until every read has succeeded. A pin miss is terminal.
pub async fn mixed(
    words: &[String],
    scope: &Option<String>,
    store: &Option<String>,
    named: Option<&str>,
    mode: OutputMode,
) -> Result<bool> {
    let args = match words {
        [show, rest @ ..] if show == "show" => rest,
        [surface, core, show, rest @ ..]
            if matches!(surface.as_str(), "reflected" | "asdesired")
                && core == "core"
                && show == "show" =>
        {
            rest
        }
        _ => return Ok(false),
    };
    if !args
        .iter()
        .any(|x| x.starts_with("//") || x.starts_with("--target=//"))
    {
        return Ok(false);
    }
    let mut mode = mode;
    let mut operands = vec![];
    let mut json_flag = false;
    let mut literal = false;
    let mut args = args.iter();
    while let Some(word) = args.next() {
        if !literal && word == "--target" {
            operands.push(reference(
                args.next()
                    .ok_or_else(|| Refusal("missing target".into()))?,
            )?);
            continue;
        }
        if let Some(id) = word.strip_prefix("--target=").filter(|_| !literal) {
            operands.push(reference(id)?);
            continue;
        }
        if !literal && word == "--" {
            literal = true;
            continue;
        }
        if !literal && word == "--json" {
            if json_flag || mode == OutputMode::Jsonl || mode == OutputMode::Raw {
                return Err(Refusal("duplicate or conflicting --json".into()).into());
            }
            json_flag = true;
            mode = OutputMode::Json;
            continue;
        }
        if !literal && word.starts_with('-') {
            return Err(Refusal("qualified show takes IDs and an output mode".into()).into());
        }
        operands.push(reference(word)?);
    }
    let registry = Registry::load()?;
    // A fully addressed read needs no implicit fallback. Explicit selectors
    // must still be validated, even when no operand uses their destination.
    let (fallback, binding) = if store.is_none()
        && scope.is_none()
        && (named.is_some() || operands.iter().any(|(alias, _)| alias.is_none()))
    {
        registry.select(named).await?
    } else {
        (scope.clone(), None)
    };
    let registry = Registry::load()?;
    let mut verified = std::collections::BTreeSet::new();
    let mut plan = Vec::new();
    for (alias, r) in operands {
        let dest = if let Some(n) = alias {
            if verified.insert(n) {
                registry.verify(n).await?;
            }
            Destination::resolve(&Some(registry.lookup(n)?.into()), &None)?
        } else {
            Destination::resolve(&fallback, store)?
        };
        if !dest.target.starts_with("remote:") {
            return Err(Refusal("mixed show requires a service".into()).into());
        }
        plan.push((dest, r, alias));
    }
    let mut backends = BTreeMap::new();
    let mut documents = vec![];
    let mut blocks = vec![];
    let plural = plan.len() > 1;
    for (dest, r, alias) in plan {
        let target = alias;
        if !backends.contains_key(&target) {
            let Backend::Remote(mut remote) = dest
                .open(match alias {
                    Some(n) => registry.bindings.get(n),
                    None => binding.as_ref(),
                })
                .await?
            else {
                unreachable!()
            };
            let members = remote
                .installed_members()
                .await
                .map_err(be)?
                .ok_or_else(|| Refusal("scope lacks installed operations".into()))?;
            if !members
                .as_array()
                .into_iter()
                .flatten()
                .any(|o| super::dispatch::core_show(o))
            {
                return Err(Refusal("selected scope does not project Core show".into()).into());
            }
            // Require the response identity even for human-readable output.
            remote.set_output_format(OutputMode::Json.format()?);
            backends.insert(target, remote);
        }
        let remote = &backends[&target];
        let v = remote
            .show_document(r.clone(), None)
            .await
            .map_err(be)
            .with_context(|| format!("show {} from {}", r.id, alias.unwrap_or("selected scope")))?;
        if v["id"]["id"] != r.id || r.rev.is_some_and(|rev| v["id"]["rev"] != rev) {
            anyhow::bail!("response does not match requested resource or revision")
        }
        if mode == OutputMode::Markdown {
            let label = alias.unwrap_or("selected scope");
            let text = render_text(&v);
            blocks.push(if plural {
                format!("## {label}\n\n{text}")
            } else {
                text
            });
        } else {
            documents.push(v);
        }
    }
    if mode == OutputMode::Markdown {
        let pieces = blocks
            .iter()
            .map(|s| s.trim_end_matches('\n'))
            .collect::<Vec<_>>();
        print_text_read(bdp_protocol::client::TextRead::Markdown(
            pieces.join("\n\n") + "\n",
        ))?;
    } else if documents.len() == 1 && mode != OutputMode::Jsonl {
        print_read(&documents[0], mode)?
    } else {
        print_read(&Value::Array(documents), mode)?
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pinned_names_are_exact() {
        let (name, r) = reference("//west/issues/42@r1").unwrap();
        assert_eq!(name, Some("west"));
        assert_eq!(r.id, "issues/42");
        assert_eq!(r.rev.as_deref(), Some("r1"));
        for raw in ["doc", "doc@current", "doc@unpinned"] {
            assert_eq!(reference(raw).unwrap().1.rev, None)
        }
        for raw in [
            "//foo",
            "//east/",
            "///doc",
            "doc@",
            "doc@one@two",
            "//east/../foo",
            "//west/a%2Fb",
            "//west/a%40rev",
            "//west/a@b/c",
        ] {
            assert!(reference(raw).is_err())
        }
    }
    #[test]
    fn constrained_references_and_set_uniqueness() {
        let member = json!({"body":{"signature":{"parameters":[
          {"name":"links","type":{"kind":"set","element":{"kind":"ref","pinned":true}}},
          {"name":"parent","type":{"kind":"ref","localOnly":true}}
        ]}}});
        let mut good = json!({"links":[{"id":"a@r1"},{"id":"a","rev":"r1"},{"id":"b@r2"}]});
        qualify(&member, good.as_object_mut().unwrap()).unwrap();
        assert_eq!(
            good["links"],
            json!([{"id":"a","rev":"r1"},{"id":"b","rev":"r2"}])
        );
        for mut invalid in [
            json!({"links":[{"id":"a@current"}]}),
            json!({"links":[{"id":"a"}]}),
            json!({"links":[{"id":"a@r","rev":"r"}]}),
            json!({"links":["doc"]}),
            json!({"parent":{"scope":"https://remote.invalid","id":"a"}}),
        ] {
            assert!(qualify(&member, invalid.as_object_mut().unwrap()).is_err());
        }
    }
    #[test]
    fn plain_text_is_not_a_reference() {
        let decl = json!({"body":{"signature":{"parameters":[{"name":"title","type":{"kind":"scalar","of":"string"}},{"name":"links","type":{"kind":"array","element":{"kind":"ref"}}}]}}});
        let mut args = json!({"title":"//literal/doc@r7","links":[{"id":"doc@r1"}]});
        qualify(&decl, args.as_object_mut().unwrap()).unwrap();
        assert_eq!(
            args,
            json!({"title":"//literal/doc@r7","links":[{"id":"doc","rev":"r1"}]})
        )
    }
}

async fn verify_current(uri: &str) -> Result<()> {
    let target = store_spelling(uri);
    anyhow::ensure!(
        super::discovery::current(&target, None, &Default::default(), false)
            .await?
            .is_some(),
        "service changed during discovery"
    );
    Ok(())
}
