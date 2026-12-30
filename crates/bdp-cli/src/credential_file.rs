//! Local selection metadata shared with the standalone credentials executable.
//! Never serialize a Section or its password into the registry or a request.
use anyhow::{ensure, Context, Result};
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};
use std::{
    fs::{File, OpenOptions},
    io::Write,
};

// Only fixed diagnostics may cross the adapter boundary. Never interpolate
// a path, variable name, provider response or configuration value.
pub const FILE_ERROR: &str = "client_secret_file unavailable or not private";
pub const ENV_ERROR: &str = "client_secret_env unavailable";
pub const SECRET_ERROR: &str = "invalid client secret contents";
pub const GRANT_ERROR: &str = "token_endpoint grant unavailable";
pub const SECTION_ERROR: &str = "invalid request or changed credentials section";

pub type Fields = BTreeMap<String, String>;
pub struct Section {
    pub id: String,
    pub endpoint: Option<String>,
    pub fields: Fields,
}
impl Section {
    pub fn method(&self) -> &str {
        self.fields
            .get("method")
            .map(String::as_str)
            .unwrap_or("password")
    }
    pub fn account(&self) -> &str {
        match self.method() {
            "helper" => self
                .fields
                .get("helper.account")
                .map(String::as_str)
                .unwrap_or(""),
            "client_credentials" => &self.fields["client_id"],
            _ => "password",
        }
    }
    pub fn fingerprint(&self, resource: &str) -> Result<String> {
        if self.method() == "password" {
            let path = private_dir("bdp-pins")?.join("password.key");
            return tag(
                &path,
                &serde_json::to_vec(&(&self.id, resource, &self.fields["password"]))?,
            );
        }
        let mut public = self.fields.clone();
        public.remove("password");
        Ok(hex(&Sha256::digest(serde_json::to_vec(&public)?)))
    }
    fn validate(&self) -> Result<()> {
        let f = &self.fields;
        let required = |key: &str| {
            f.get(key)
                .filter(|s| !s.is_empty())
                .context("missing required field")
        };
        match self.method() {
            "helper" => {
                required("helper")?;
                ensure!(
                    !self.account().is_empty()
                        && f.keys()
                            .all(|k| matches!(k.as_str(), "method" | "helper" | "password")
                                || k.starts_with("helper.") && k.len() > 7),
                    "invalid helper settings"
                );
            }
            "client_credentials" => {
                ensure!(
                    f.keys().all(|k| matches!(
                        k.as_str(),
                        "method"
                            | "password"
                            | "client_id"
                            | "client_secret_env"
                            | "client_secret_file"
                            | "token_endpoint"
                            | "token_endpoint_auth_method"
                            | "token_cache"
                            | "scope"
                            | "resource"
                            | "audience"
                            | "dpop"
                    )),
                    "unknown machine setting"
                );
                required("client_id")?;
                let u = url::Url::parse(required("token_endpoint")?)?;
                ensure!(
                    u.host().is_some()
                        && u.username().is_empty()
                        && u.password().is_none()
                        && u.fragment().is_none()
                        && (u.scheme() == "https"
                            || u.scheme() == "http"
                                && matches!(
                                    u.host_str(),
                                    Some("localhost" | "127.0.0.1" | "[::1]")
                                )),
                    "invalid token endpoint"
                );
                ensure!(
                    f.contains_key("client_secret_env") ^ f.contains_key("client_secret_file"),
                    "choose one secret source"
                );
                if let Some(path) = f.get("client_secret_file") {
                    ensure!(
                        Path::new(path).is_absolute(),
                        "absolute secret file required"
                    );
                }
                if let Some(key) = f.get("client_secret_env") {
                    let upper = key.to_ascii_uppercase();
                    ensure!(
                        regex::Regex::new("^[A-Za-z_][A-Za-z0-9_]*$")?.is_match(key)
                            && !["BD_", "BDP_", "BEADS_", "DYLD_", "LD_"]
                                .iter()
                                .any(|p| upper.starts_with(p))
                            && !matches!(
                                upper.as_str(),
                                "GT_ROOT"
                                    | "DOLT_REMOTE_USER"
                                    | "DOLT_REMOTE_PASSWORD"
                                    | "HOME"
                                    | "PATH"
                            ),
                        "invalid secret variable"
                    );
                }
                if let Some(r) = f.get("resource") {
                    ensure!(
                        url::Url::parse(r)?.fragment().is_none(),
                        "invalid OAuth resource"
                    );
                }
                ensure!(
                    f.get("token_endpoint_auth_method").is_none_or(|v| matches!(
                        v.as_str(),
                        "client_secret_basic" | "client_secret_post"
                    )) && f.get("dpop").is_none_or(|v| v == "never")
                        && f.get("token_cache")
                            .is_none_or(|v| matches!(v.as_str(), "disk" | "process")),
                    "unsupported machine setting"
                );
            }
            "password" if !f.contains_key("method") => {
                required("password")?;
                ensure!(f.len() == 1, "invalid password section");
            }
            _ => anyhow::bail!("unknown credential method"),
        }
        Ok(())
    }
}

pub fn path() -> Option<PathBuf> {
    std::env::var_os("BEADS_CREDENTIALS_FILE")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/beads/credentials"))
        })
}
pub fn private(path: &Path) -> Result<String> {
    ensure!(path.is_absolute(), "absolute path required");
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = opts.open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= 1024 * 1024,
        "invalid credentials file"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
            "private file required"
        );
    }
    Ok(std::io::read_to_string(file)?)
}

pub fn load(resource: Option<&str>) -> Result<Vec<Section>> {
    let Some(path) = path() else {
        return Ok(vec![]);
    };
    let text = match private(&path) {
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|x| x.kind() == std::io::ErrorKind::NotFound) =>
        {
            return Ok(vec![])
        }
        other => other?,
    };
    parse(&text, resource)
}

// Julian's scanner strips inline # comments and considers the bracketed
// IPv6 spelling before its legacy bare equivalent. Only legacy passwords
// merge repeated headers and keep the first value. Method blocks and
// named sections must be unambiguous.
fn parse(text: &str, resource: Option<&str>) -> Result<Vec<Section>> {
    let mut hosts = vec![];
    if let Some(url) = resource {
        let url = url::Url::parse(url)?;
        if let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default()) {
            hosts.push(format!("{host}:{port}"));
            if let Some(ip) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                hosts.push(format!("{ip}:{port}"));
            }
        }
    }
    #[derive(Default)]
    struct Block {
        fields: Fields,
        duplicate: bool,
        bom: bool,
    }
    let mut named = BTreeMap::new();
    let mut legacy = [Vec::new(), Vec::new()];
    let mut current: Option<&mut Block> = None;
    for (index, raw) in text.lines().enumerate() {
        let bom = index == 0 && raw.starts_with('\u{feff}');
        let raw = if bom { &raw[3..] } else { raw };
        let line = raw.split('#').next().unwrap().trim();
        if let Some(name) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            current = if let Some(id) = name
                .strip_prefix("remote \"")
                .and_then(|s| s.strip_suffix('"'))
            {
                ensure!(
                    id != "credentials" && !named.contains_key(id),
                    "reserved or duplicate section"
                );
                Some(named.entry(id.to_owned()).or_insert_with(Block::default))
            } else if let Some(i) = hosts.iter().position(|h| h == name) {
                legacy[i].push(Block {
                    bom,
                    ..Default::default()
                });
                legacy[i].last_mut()
            } else {
                None
            };
        } else if !line.is_empty() {
            let Some(block) = current.as_deref_mut() else {
                continue;
            };
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            ensure!(
                !key.is_empty() && !value.trim().chars().any(char::is_control),
                "invalid key"
            );
            if block.fields.contains_key(key) {
                block.duplicate = true;
            } else {
                block.fields.insert(key.to_owned(), value.trim().to_owned());
            }
        }
    }
    let mut out = vec![];
    let mut blocks = legacy.iter().flatten().filter(|b| !b.fields.is_empty());
    if blocks.clone().any(|b| b.fields.contains_key("method")) {
        let block = blocks.next().unwrap();
        ensure!(
            blocks.next().is_none() && !block.duplicate,
            "ambiguous method section"
        );
        named.insert(
            "credentials".into(),
            Block {
                fields: block.fields.clone(),
                ..Default::default()
            },
        );
    } else {
        for group in legacy {
            let mut merged = Fields::new();
            for block in group.into_iter().filter(|b| !b.bom) {
                for (k, v) in block.fields {
                    merged.entry(k).or_insert(v);
                }
            }
            if merged.contains_key("password") {
                named.insert(
                    "credentials".into(),
                    Block {
                        fields: merged,
                        ..Default::default()
                    },
                );
                break;
            }
        }
    }
    for (id, block) in named {
        ensure!(!block.duplicate, "duplicate key");
        let mut fields = block.fields;
        let endpoint = if id == "credentials" {
            resource.map(str::to_owned)
        } else {
            Some(fields.remove("endpoint").context("missing endpoint")?)
        };
        let section = Section {
            id,
            endpoint,
            fields,
        };
        section.validate()?;
        out.push(section);
    }
    Ok(out)
}

// Include secret references in sections for other hosts in the denylist.
pub fn secret_variables() -> Result<Vec<String>> {
    let Some(path) = path() else {
        return Ok(vec![]);
    };
    let text = match private(&path) {
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|x| x.kind() == std::io::ErrorKind::NotFound) =>
        {
            return Ok(vec![])
        }
        other => other?,
    };
    Ok(text
        .lines()
        .filter_map(|line| {
            let (key, value) = line.split('#').next()?.split_once('=')?;
            key.trim()
                .eq_ignore_ascii_case("client_secret_env")
                .then(|| value.trim().to_ascii_uppercase())
        })
        .collect())
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
pub fn random() -> Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("randomness unavailable"))?;
    Ok(hex(&bytes))
}
#[cfg(unix)]
pub fn create(path: &Path) -> Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    Ok(OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?)
}
#[cfg(not(unix))]
pub fn create(_: &Path) -> Result<File> {
    anyhow::bail!("no private cache")
}

#[cfg(not(unix))]
pub fn private_dir(_: &str) -> Result<PathBuf> {
    anyhow::bail!("private storage unavailable")
}
#[cfg(unix)]
pub fn private_dir(namespace: &str) -> Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let source = path().context("missing path")?;
    let parent = source.parent().context("missing directory")?;
    let uid = unsafe { libc::geteuid() };
    let meta = parent.symlink_metadata()?;
    ensure!(
        meta.is_dir() && meta.uid() == uid && meta.mode() & 0o022 == 0,
        "unsafe parent"
    );
    let auth = parent.join("auth");
    let dir = auth.join(namespace);
    for p in [&auth, &dir] {
        if let Err(e) = fs::DirBuilder::new().mode(0o700).create(p) {
            ensure!(
                e.kind() == std::io::ErrorKind::AlreadyExists,
                "cannot create directory"
            );
        }
        let meta = p.symlink_metadata()?;
        ensure!(
            meta.is_dir() && meta.uid() == uid && meta.mode() & 0o077 == 0,
            "unsafe directory"
        );
    }
    if let Ok(mut file) = create(&auth.join(".gitignore")) {
        file.write_all(b"*\n")?;
    }
    Ok(dir)
}

// Publish only complete keys. Concurrent processes converge on the winner.
pub fn tag(path: &Path, secret: &[u8]) -> Result<String> {
    if !path.try_exists()? {
        let tmp = path.with_extension(random()?);
        let mut file = create(&tmp)?;
        let result = (|| -> Result<()> {
            file.write_all(random()?.as_bytes())?;
            file.sync_all()?;
            if let Err(e) = fs::hard_link(&tmp, path) {
                ensure!(
                    e.kind() == std::io::ErrorKind::AlreadyExists,
                    "cannot publish private key"
                );
            }
            Ok(())
        })();
        fs::remove_file(tmp)?;
        result?;
    }
    let key = private(path)?;
    ensure!(key.len() == 64, "invalid key");
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes())?;
    mac.update(secret);
    Ok(hex(&mac.finalize().into_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn julian_host_blocks() {
        let url = Some("https://[::1]/a");
        let bare = "[::1:443]\npassword = first # comment\npassword = later\n";
        assert_eq!(parse(bare, url).unwrap()[0].fields["password"], "first");
        let both = format!("{bare}[[::1]:443]\npassword = preferred\n");
        assert_eq!(
            parse(&both, url).unwrap()[0].fields["password"],
            "preferred"
        );
        assert!(parse(
            &format!("{bare}[[::1]:443]\nmethod = helper\nhelper = demo\nhelper.account = first"),
            url
        )
        .is_err());
        assert!(parse(&format!("\u{feff}{bare}"), url).unwrap().is_empty());
        assert!(parse(
            "[remote \"work\"]\nendpoint=https://example.test\npassword=a\npassword=b",
            url
        )
        .is_err());
    }
}
