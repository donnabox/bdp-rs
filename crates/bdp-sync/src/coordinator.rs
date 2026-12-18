//! Loopback transport, binding verification and crash recovery. No domain decisions.
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub struct Endpoint {
    base: String,
    client: reqwest::Client,
    scope: String,
    pub members: BTreeMap<String, Value>,
}
pub fn local_path(id: &str) -> bool {
    id.split('/').all(|s| {
        !matches!(s, "" | "." | "..")
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_~.".contains(&b))
    })
}

pub fn resolve(
    catalog: &Value,
    authority: &Value,
    version: &str,
    required: &[&str],
) -> Result<BTreeMap<String, Value>> {
    let mut members = BTreeMap::new();
    let mut paths = BTreeSet::new();
    for op in catalog.as_array().ok_or("invalid catalog")? {
        let body = &op["body"];
        if &body["packageAuthority"] != authority {
            continue;
        }
        let name = body["memberName"].as_str().ok_or("missing name")?;
        if !required.contains(&name) {
            continue;
        }
        let path = op["id"]["id"].as_str().ok_or("missing operation id")?;
        if op["id"].get("scope").is_some()
            || !local_path(path)
            || !paths.insert(path)
            || body["limitsFor"] != version
            || members.insert(name.to_owned(), op.clone()).is_some()
        {
            return Err("ambiguous or unverified installation".into());
        }
    }
    if members.len() != required.len() {
        return Err("missing binding".into());
    }
    Ok(members)
}
impl Endpoint {
    pub async fn discover(
        port: u16,
        expected: &str,
        authority: &Value,
        version: &str,
        required: &[&str],
    ) -> Result<Self> {
        let base = format!("http://127.0.0.1:{port}");
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(60))
            .build()?;
        let descriptor = decode(client.get(&base).send().await?).await?;
        if expected.is_empty() || descriptor["scope"] != expected || descriptor["base"] != base {
            return Err("scope or base changed".into());
        }
        let catalog = decode(client.get(format!("{base}/-/operations")).send().await?).await?;
        let members = resolve(&catalog, authority, version, required)?;
        Ok(Self {
            base,
            client,
            scope: expected.into(),
            members,
        })
    }
    async fn send(&self, name: &str, request: &Value) -> Result<Value> {
        let path = self.members.get(name).ok_or("unbound operation")?["id"]["id"]
            .as_str()
            .unwrap();
        let reply = decode(
            self.client
                .post(format!("{}/{path}/-/call", self.base))
                .header("Content-Type", "application/json")
                .body(request.to_string())
                .send()
                .await?,
        )
        .await?;
        if reply["outcome"]["kind"] != "success" {
            return Err("operation did not succeed".into());
        }
        Ok(reply["outcome"]
            .get("value")
            .ok_or("missing value")?
            .clone())
    }
    pub async fn read(&self, name: &str, args: Value) -> Result<Value> {
        if self.members[name]["body"]["safe"] != true {
            return Err("unverified read".into());
        }
        self.send(name, &request(args)).await
    }
}
fn request(args: Value) -> Value {
    json!({"arguments":args,"idempotencyKey":Uuid::new_v4().to_string()})
}
async fn decode(response: reqwest::Response) -> Result<Value> {
    if response.status() != 200 {
        return Err(format!("service returned {}", response.status()).into());
    }
    Ok(serde_json::from_slice(&response.bytes().await?)?)
}

#[derive(Serialize, Deserialize)]
pub struct Intent {
    pub side: usize,
    pub member: String,
    pub request: Value,
    pub context: Value,
    receipt: Option<Value>,
}
#[derive(Serialize, Deserialize)]
struct State<T> {
    binding: Value,
    pub data: T,
    pending: Option<Intent>,
}
pub struct Coordinator<T> {
    pub endpoints: [Endpoint; 2],
    dir: PathBuf,
    _lock: File,
    state: State<T>,
    pub writes: usize,
}
impl<T: Serialize + DeserializeOwned + Default> Coordinator<T> {
    pub fn open(dir: &Path, endpoints: [Endpoint; 2], init: bool) -> Result<Self> {
        if endpoints[0].scope == endpoints[1].scope {
            return Err("same scope".into());
        }
        if init {
            fs::create_dir(dir)?;
        }
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("lock"))?;
        lock.try_lock()?;
        // Ports may change. Keep scope, authority, routes and restrictions pinned.
        let binding = json!(endpoints.each_ref().map(|e| json!([
            e.scope,
            e.members
                .iter()
                .map(|(name, m)| json!([name, m["id"]["id"], m["body"]]))
                .collect::<Vec<_>>()
        ])));
        let state = if init {
            State {
                binding: binding.clone(),
                data: T::default(),
                pending: None,
            }
        } else {
            serde_json::from_slice(&fs::read(dir.join("state.json"))?)?
        };
        if state.binding != binding {
            return Err("installation changed".into());
        }
        let this = Self {
            endpoints,
            dir: dir.into(),
            _lock: lock,
            state,
            writes: 0,
        };
        if init {
            this.save()?;
            File::open(
                dir.parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or(Path::new(".")),
            )?
            .sync_all()?;
        }
        Ok(this)
    }
    fn save(&self) -> Result<()> {
        let tmp = self.dir.join("next");
        let mut f = File::create(&tmp)?;
        f.write_all(&serde_json::to_vec(&self.state)?)?;
        f.sync_all()?;
        fs::rename(tmp, self.dir.join("state.json"))?;
        File::open(&self.dir)?.sync_all()?;
        Ok(())
    }
    pub fn has_pending(&self) -> bool {
        self.state.pending.is_some()
    }
    pub fn data(&self) -> &T {
        &self.state.data
    }
    pub fn checkpoint(&mut self, data: T) -> Result<()> {
        if self.state.pending.is_some() {
            return Err("pending intent".into());
        }
        self.state.data = data;
        self.save()
    }
    pub async fn write(
        &mut self,
        side: usize,
        member: &str,
        args: Value,
        context: Value,
        apply: fn(&mut T, &Intent, &Value) -> Result<()>,
    ) -> Result<()> {
        if self.state.pending.is_some() {
            return Err("pending intent".into());
        }
        self.state.pending = Some(Intent {
            side,
            member: member.into(),
            request: request(args),
            context,
            receipt: None,
        });
        self.save()?;
        self.recover(true, apply).await
    }
    pub async fn recover(
        &mut self,
        confirmed_journal: bool,
        apply: fn(&mut T, &Intent, &Value) -> Result<()>,
    ) -> Result<()> {
        let Some(pending) = self.state.pending.as_mut() else {
            return Ok(());
        };
        if pending.receipt.is_none() {
            if !confirmed_journal {
                return Err("uncertain outcome: verify journal continuity before replay".into());
            }
            let value = self.endpoints[pending.side]
                .send(&pending.member, &pending.request)
                .await?;
            self.writes += 1;
            pending.receipt = Some(value);
            self.save()?;
        }
        let intent = self.state.pending.as_ref().unwrap();
        apply(
            &mut self.state.data,
            intent,
            intent.receipt.as_ref().unwrap(),
        )?;
        self.state.pending = None;
        self.save()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_ambiguous_missing_foreign_and_unverified() {
        let a = json!({"id":"package","scope":"uri","rev":"pin"});
        let member = json!({"id":{"id":"custom/route"},"body":{"memberName":"read","packageAuthority":a,"limitsFor":"1"}});
        let lookup = |catalog: Value| resolve(&catalog, &a, "1", &["read"]);
        assert!(lookup(json!([member])).is_ok());
        assert!(lookup(json!([member, member])).is_err());
        for (pointer, value) in [
            ("/id/id", json!("../escape")),
            ("/id/scope", json!("remote")),
            ("/body/limitsFor", json!("2")),
            ("/body/packageAuthority/rev", json!("other")),
        ] {
            let mut bad = member.clone();
            let (obj, key) = pointer.rsplit_once('/').unwrap();
            bad.pointer_mut(obj).unwrap()[key] = value;
            assert!(lookup(json!([bad])).is_err());
        }
    }
}
