//! Named grants are never looked up in Julian's unnamed host cache.
//! Hold the per-selection lock from lookup through mint and publication.
use super::{credential_file, Fields};
use anyhow::{ensure, Result};
use credential_file::{create, hex, random};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

pub fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}
fn reusable(lifetime: u64) -> u64 {
    let margin = (lifetime / 10).clamp(10, 60).min(lifetime.div_ceil(2));
    (lifetime - margin).min(86400)
}
pub fn refused(token: &str, req: &Value) -> bool {
    req["refresh"] == true && req["refused_token_sha256"] == hex(&Sha256::digest(token.as_bytes()))
}
pub struct Cache {
    _lock: File,
    entry: PathBuf,
    key: String,
}
impl Cache {
    #[cfg(not(unix))]
    pub fn open(_: &Fields, _: &str) -> Result<Self> {
        anyhow::bail!("no private cache")
    }
    #[cfg(unix)]
    pub fn open(f: &Fields, resource: &str) -> Result<Self> {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let uid = unsafe { libc::geteuid() };
        let dir = credential_file::private_dir("cc-bdp")?;
        let key = hex(&Sha256::digest(serde_json::to_vec(&(
            resource,
            &f["token_endpoint"],
            &f["client_id"],
            f.get("scope"),
            f.get("audience"),
            f.get("resource"),
            f.get("token_endpoint_auth_method"),
        ))?));
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(dir.join(format!("{key}.lock")))?;
        let m = lock.metadata()?;
        ensure!(
            m.is_file() && m.uid() == uid && m.mode() & 0o077 == 0,
            "unsafe lock"
        );
        lock.lock()?;
        let entry = dir.join(format!("{key}.json"));
        if entry.try_exists()? {
            credential_file::private(&entry)?;
        }
        Ok(Self {
            _lock: lock,
            entry,
            key,
        })
    }
    pub fn evict(&self, hash: &str) -> Result<()> {
        if self.entry.try_exists()? {
            let v: Value = serde_json::from_str(&credential_file::private(&self.entry)?)?;
            if v["access_token"]
                .as_str()
                .is_some_and(|t| hex(&Sha256::digest(t.as_bytes())) == hash)
            {
                self.clear()?;
            }
        }
        Ok(())
    }
    pub fn clear(&self) -> Result<()> {
        if let Err(e) = fs::remove_file(&self.entry) {
            ensure!(
                e.kind() == std::io::ErrorKind::NotFound,
                "cache removal failed"
            );
        }
        Ok(())
    }
    // A private random key per selection. Never store a reusable secret hash.
    pub fn tag(&self, secret: &str) -> Result<String> {
        credential_file::tag(&self.entry.with_extension("key"), secret.as_bytes())
    }
    pub fn read(&self, tag: &str, req: &Value) -> Option<Value> {
        let v: Value = serde_json::from_str(&credential_file::private(&self.entry).ok()?).ok()?;
        let lifetime = v["expires_in"].as_u64()?;
        let age = now().ok()?.checked_sub(v["issued"].as_u64()?)?;
        let token = v["access_token"].as_str()?;
        if v["selection"] != self.key
            || v["mac"] != tag
            || lifetime > 31536000
            || age >= reusable(lifetime)
            || refused(token, req)
        {
            return None;
        }
        Some(json!({"access_token":token,"expires_in":lifetime-age}))
    }
    pub fn save(&self, tag: &str, issued: u64, token: &Value) -> Result<()> {
        let mut v = token.clone();
        v["selection"] = json!(self.key);
        v["mac"] = json!(tag);
        v["issued"] = json!(issued);
        let tmp = self.entry.with_extension(random()?);
        let mut file = create(&tmp)?;
        let result = (|| {
            file.write_all(&serde_json::to_vec(&v)?)?;
            file.sync_all()?;
            fs::rename(&tmp, &self.entry)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }
}
#[test]
fn lifetime_margin() {
    assert_eq!(
        [1, 10, 60, 300, 900, 100000].map(reusable),
        [0, 5, 50, 270, 840, 86400]
    );
}
