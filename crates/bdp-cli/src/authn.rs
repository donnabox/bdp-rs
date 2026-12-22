//! The client owns selection. Only the pinned child handles credentials.
use super::*;
use bdp_protocol::RemoteScope;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{IsTerminal, Read},
    process::Stdio,
};

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub resource: String,
    pub provider: String,
    account: String,
    installation: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Installation {
    id: String,
    endpoint: String,
    sha256: String,
    methods: Vec<String>,
    resources: Vec<String>,
    issuer: Option<String>,
    #[serde(default)]
    files: BTreeMap<PathBuf, String>,
    // Trusted local installation policy, never inferred from wire data.
    #[serde(default, rename = "freshAccounts")]
    fresh_accounts: bool,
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
        use std::os::unix::fs::PermissionsExt;
        anyhow::ensure!(
            info.permissions().mode() & 0o077 == 0,
            "authn catalog must be private"
        );
    }
    let all: Vec<Installation> =
        serde_json::from_slice(&fs::read(file)?).map_err(|_| anyhow!("invalid authn catalog"))?;
    let mut ids = std::collections::BTreeSet::new();
    for i in &all {
        anyhow::ensure!(
            ids.insert(&i.id)
                && !i.id.is_empty()
                && i.id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && i.resources.iter().all(|r| trusted_resource(r))
                && i.methods
                    .iter()
                    .all(|m| matches!(m.as_str(), "browser" | "device" | "machine" | "provision"))
                && i.issuer.as_deref().is_none_or(trusted_resource)
                && (i.endpoint.starts_with("pipe:") || i.endpoint.starts_with("stdio:")),
            "invalid or duplicate authn installation"
        );
    }
    Ok(all)
}
pub fn catalog(resource: Option<&str>, issuers: Option<Vec<String>>) -> Result<Value> {
    let mut rows = vec![];
    for i in installations()? {
        let mut row = json!({"id":i.id,"implementation":i.endpoint.split(':').next(),"methods":i.methods,"reason":"installed"});
        if let Some(r) = resource {
            let eligible = i.resources.iter().any(|s| s == r)
                && i.issuer
                    .as_ref()
                    .is_none_or(|v| issuers.as_ref().is_none_or(|set| set.contains(v)));
            row["eligible"] = json!(eligible);
            row["reason"] = json!(if eligible {
                "approved resource"
            } else {
                "outside policy"
            });
        }
        rows.push(row)
    }
    Ok(Value::Array(rows))
}
#[derive(Debug)]
pub struct Cancelled;
impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("login cancelled")
    }
}
impl std::error::Error for Cancelled {}
pub struct Plan {
    installation: Installation,
    resource: String,
    method: String,
}
pub fn choose(resource: &str, id: Option<&str>, method: &str) -> Result<Plan> {
    let mut options = installations()?.into_iter().filter(|i| {
        id.is_none_or(|s| s == i.id)
            && i.resources.iter().any(|r| r == resource)
            && (method.is_empty() || i.methods.iter().any(|m| m == method))
    });
    let installation = options
        .next()
        .context("no trusted provider for this destination and method")?;
    let mut ids = vec![installation.id.clone()];
    ids.extend(options.map(|i| i.id));
    anyhow::ensure!(
        ids.len() == 1,
        "ambiguous providers {}, select --provider ID",
        ids.join(", ")
    );
    let method = if method.is_empty()
        && std::io::stdin().is_terminal()
        && installation.methods.iter().any(|m| m == "browser")
    {
        "browser"
    } else if method.is_empty()
        && std::io::stdin().is_terminal()
        && installation.methods.iter().any(|m| m == "device")
    {
        "device"
    } else if method.is_empty() && id.is_some() && installation.methods == ["machine"] {
        "machine"
    } else {
        method
    };
    anyhow::ensure!(
        !method.is_empty() && (method != "machine" || id.is_some()),
        "choose a login method and select machine providers explicitly"
    );
    if matches!(method, "browser" | "device" | "machine") {
        anyhow::ensure!(installation.issuer.is_some(), "trusted issuer required");
    }
    Ok(Plan {
        installation,
        resource: resource.into(),
        method: method.into(),
    })
}
const SIGNATURES: &[(&str, &[&str], &str)] = &[
    ("describe", &["resource"], "Offer"),
    (
        "login",
        &["resource", "input", "issuer?", "previousAccount?"],
        "LoginStep",
    ),
    (
        "authorize",
        &["target", "method", "proofUri", "rejection?"],
        "Authorization",
    ),
    ("identity", &["target"], "Identity"),
    ("logout", &["target", "revoke?"], "LogoutResult"),
    ("continueLogin", &["flow"], "LoginStep"),
    ("cancelLogin", &["flow"], "Receipt"),
];
impl Installation {
    fn pin(&self) -> String {
        digest(
            json!([self.endpoint, self.sha256, self.files, self.issuer])
                .to_string()
                .as_bytes(),
        )
    }
    async fn start(&self, resource: &str) -> Result<RemoteScope> {
        let dest = Destination::resolve(&Some(self.endpoint.clone()), &None)
            .map_err(|_| anyhow!("invalid authn launch"))?;
        use destination::Provider;
        let (argv, pair) = match dest.provider {
            Some(Provider::Stdio(a)) => (a, false),
            #[cfg(unix)]
            Some(Provider::Pair(a)) => (a, true),
            _ => anyhow::bail!("private child required"),
        };
        for (path, expected) in self
            .files
            .iter()
            .chain(std::iter::once((&PathBuf::from(&argv[0]), &self.sha256)))
        {
            anyhow::ensure!(
                path.is_absolute()
                    && digest(&fs::read(path).context("provider unavailable")?) == *expected,
                "provider pin mismatch"
            );
        }
        let mut c = tokio::process::Command::new(&argv[0]);
        c.current_dir("/")
            .env_clear()
            .args(&argv[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let scope = if pair {
            #[cfg(unix)]
            {
                RemoteScope::connect_usp(c).await
            }
            #[cfg(not(unix))]
            {
                anyhow::bail!("pipe requires Unix")
            }
        } else {
            RemoteScope::connect_stdio(c).await
        }
        .map_err(|_| anyhow!("provider unavailable"))?;
        let inventory = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            scope.installed_members(),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .flatten()
        .context("missing authn inventory")?;
        for (name, args, result) in SIGNATURES {
            let path = format!("sys/packages/authn/{name}");
            let mut rows = inventory
                .as_array()
                .into_iter()
                .flatten()
                .filter(|v| v["id"]["id"] == path);
            let row = rows.next().context("missing authn operation")?;
            anyhow::ensure!(
                rows.next().is_none()
                    && row["body"]["packageAuthority"] == json!({"id":"authn","rev":"0.1.0"})
                    && row["body"]["signature"] == json!({"parameters":args,"result":result}),
                "incompatible authn operation"
            );
        }
        let offer = invoke(&scope, "describe", json!({"resource":resource})).await?;
        anyhow::ensure!(
            offer["methods"] == json!(self.methods),
            "provider offer mismatch"
        );
        Ok(scope)
    }
}
async fn invoke(scope: &RemoteScope, name: &str, args: Value) -> Result<Value> {
    let op = p::ResourceId::head(
        p::Scope::This,
        p::Id(format!("sys/packages/authn/{name}").into()),
    );
    let request = p::Request(p::RawJson(json!({"arguments":args}).to_string().into()));
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(120),
        scope.private_authn(&op, request),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .and_then(|v| v.value)
    .context("private provider call failed")?;
    let p::Outcome::Ok(p::CallValue::Reply(p::Reply(raw))) = result.outcome else {
        anyhow::bail!("private provider refused request")
    };
    serde_json::from_slice(&raw.0).map_err(|_| anyhow!("invalid provider reply"))
}
// Interaction never goes through CLI output, diagnostics or a log.
fn present(step: &Value, issuer: Option<&str>) -> Result<()> {
    use std::io::Write;
    let uri = step["verificationUri"]
        .as_str()
        .context("missing verification URI")?;
    let code = step["userCode"].as_str().unwrap_or("");
    let trusted = url::Url::parse(issuer.context("missing issuer")?)?;
    let url = url::Url::parse(uri)?;
    anyhow::ensure!(
        url.origin() == trusted.origin()
            && url.username().is_empty()
            && url.password().is_none()
            && !uri.chars().chain(code.chars()).any(char::is_control),
        "invalid interaction"
    );
    #[cfg(unix)]
    {
        let mut tty = fs::OpenOptions::new().write(true).open("/dev/tty")?;
        writeln!(tty, "Open {uri}  {code}")?;
        Ok(())
    }
    #[cfg(not(unix))]
    anyhow::bail!("private terminal unavailable")
}
impl Plan {
    pub async fn verify_issuer(&self) -> Result<()> {
        if let Some(issuer) = &self.installation.issuer {
            let info = discovery::public(&self.resource).await?;
            anyhow::ensure!(
                info.issuers.is_none_or(|set| set.contains(issuer)),
                "issuer not approved for resource"
            );
        }
        Ok(())
    }
    pub fn creates_fresh_accounts(&self) -> bool {
        self.installation.fresh_accounts
    }
    pub async fn login(self) -> Result<Binding> {
        let i = self.installation;
        let scope = i.start(&self.resource).await?;
        let mut input = json!({"kind":self.method});
        if self.method == "provision" {
            anyhow::ensure!(
                !std::io::stdin().is_terminal(),
                "redirect one private token on stdin"
            );
            let mut secret = String::new();
            std::io::stdin().take(8193).read_to_string(&mut secret)?;
            if secret.ends_with('\n') {
                secret.pop();
            }
            anyhow::ensure!(
                !secret.is_empty()
                    && secret.len() < 8192
                    && secret.bytes().all(|b| b.is_ascii_graphic()),
                "invalid private input"
            );
            input["token"] = json!(secret);
        }
        let mut args = json!({"resource":self.resource,"input":input});
        if let Some(issuer) = &i.issuer {
            args["issuer"] = json!(issuer);
        }
        let mut step = tokio::select! {
            result=invoke(&scope,"login",args)=>result?,
            _=tokio::signal::ctrl_c()=>{
                // No flow handle exists yet. Stop the private child without
                // replaying an uncertain login or changing the saved account.
                let _=scope.close().await;
                return Err(Cancelled.into());
            }
        };
        let mut deadline: Option<time::OffsetDateTime> = None;
        while step["kind"] == "pending" {
            let handle = step["flow"]
                .as_str()
                .filter(|f| !f.is_empty())
                .context("missing pending flow")?;
            let flow = json!({"flow":handle});
            let wait = step["retryAfterSeconds"]
                .as_u64()
                .filter(|v| *v > 0)
                .context("invalid polling interval")?;
            let expiry = time::OffsetDateTime::parse(
                step["expiresAt"].as_str().unwrap_or(""),
                &time::format_description::well_known::Rfc3339,
            )
            .map_err(|_| anyhow!("invalid expiry"))?;
            // A continuation cannot extend the lifetime of the original flow.
            let expiry = deadline.map_or(expiry, |prior| prior.min(expiry));
            deadline = Some(expiry);
            if (expiry - time::OffsetDateTime::now_utc()).whole_seconds() <= wait as i64
                || wait > 3600
            {
                let _ = invoke(&scope, "cancelLogin", flow).await;
                anyhow::bail!("login expired");
            }
            if present(&step, i.issuer.as_deref()).is_err() {
                let _ = invoke(&scope, "cancelLogin", flow).await;
                anyhow::bail!("private user interaction unavailable");
            }
            tokio::select! {
                _=tokio::signal::ctrl_c()=>{
                    let _=invoke(&scope,"cancelLogin",flow).await;
                    return Err(Cancelled.into());
                }
                _=tokio::time::sleep(std::time::Duration::from_secs(wait))=>{}
            }
            anyhow::ensure!(time::OffsetDateTime::now_utc() < expiry, "login expired");
            step = tokio::select! {
                result=invoke(&scope,"continueLogin",flow.clone())=>result?,
                _=tokio::signal::ctrl_c()=>{
                    let _=invoke(&scope,"cancelLogin",flow).await;
                    return Err(Cancelled.into());
                }
            };
            // Polling may have started in time but finished after expiry.
            // Reject even a successful reply before accepting the new account.
            anyhow::ensure!(time::OffsetDateTime::now_utc() < expiry, "login expired");
        }
        anyhow::ensure!(step["kind"] == "complete", "login incomplete");
        let account = step["account"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("missing account")?
            .to_owned();
        scope
            .close()
            .await
            .map_err(|_| anyhow!("provider exit failed"))?;
        Ok(Binding {
            resource: self.resource,
            installation: i.pin(),
            provider: i.id,
            account,
        })
    }
}
pub struct Session {
    scope: RemoteScope,
    target: Value,
}
impl Binding {
    pub fn same_account(&self, other: &Self) -> bool {
        self.provider == other.provider
            && self.resource == other.resource
            && self.account == other.account
    }

    // Use the same protected discovery as a normal open. This exercises
    // authorize on the candidate, never an ambient or previously saved login.
    pub async fn verify_access(&self, resource: &str) -> Result<()> {
        let auth = self.activate(resource).await?;
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            RemoteScope::connect_protected(resource, Box::new(auth)),
        )
        .await
        .map_err(|_| anyhow!("login verification timed out"))?
        .map_err(|_| anyhow!("login verification failed"))?;
        Ok(())
    }

    pub async fn activate(&self, base: &str) -> Result<Session> {
        let i = installations()?
            .into_iter()
            .find(|i| {
                i.id == self.provider
                    && i.pin() == self.installation
                    && base == self.resource
                    && i.resources.contains(&self.resource)
            })
            .context("login no longer trusted")?;
        Ok(Session {
            scope: i.start(base).await?,
            target: json!({"resource":base,"account":self.account}),
        })
    }
    pub async fn identity(&self) -> Result<Value> {
        let s = self.activate(&self.resource).await?;
        let v = invoke(&s.scope, "identity", json!({"target":s.target})).await?;
        Ok(match v["kind"].as_str() {
            Some("identified") => {
                for field in ["issuer", "subject", "observedAt"] {
                    anyhow::ensure!(
                        v[field]
                            .as_str()
                            .is_some_and(|s| !s.is_empty() && !s.chars().any(char::is_control)),
                        "invalid identity evidence"
                    );
                }
                time::OffsetDateTime::parse(
                    v["observedAt"].as_str().unwrap(),
                    &time::format_description::well_known::Rfc3339,
                )
                .map_err(|_| anyhow!("invalid identity timestamp"))?;
                json!({"kind":"identified","issuer":v["issuer"],"subject":v["subject"],"observedAt":v["observedAt"]})
            }
            Some("signedOut") => json!({"kind":"signedOut"}),
            Some("unknown") => json!({"kind":"unknown"}),
            _ => anyhow::bail!("invalid identity reply"),
        })
    }
    pub async fn logout(&self, revoke: bool) -> Result<Value> {
        let s = self.activate(&self.resource).await?;
        let v = invoke(
            &s.scope,
            "logout",
            json!({"target":s.target,"revoke":revoke}),
        )
        .await?;
        anyhow::ensure!(
            v["removed"] == true
                && matches!(
                    v["revocation"].as_str(),
                    Some("notRequested" | "unsupported" | "revoked" | "failed")
                ),
            "logout incomplete"
        );
        Ok(json!({"removed":true,"revocation":v["revocation"]}))
    }
}
impl bdp_protocol::client::Authorizer for Session {
    fn authorize<'a>(
        &'a self,
        method: &'a str,
        uri: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, p::BdpError>> + Send + 'a>>
    {
        Box::pin(async move {
            let denied = || p::BdpError::Backend("credential unavailable".into());
            let v = invoke(
                &self.scope,
                "authorize",
                json!({"target":self.target,"method":method,"proofUri":uri}),
            )
            .await
            .map_err(|_| denied())?;
            if let Some(expiry) = v.get("expiresAt") {
                let deadline = time::OffsetDateTime::parse(
                    expiry.as_str().ok_or_else(denied)?,
                    &time::format_description::well_known::Rfc3339,
                )
                .map_err(|_| denied())?;
                if deadline <= time::OffsetDateTime::now_utc() {
                    return Err(denied());
                }
            }
            if v["presentation"]["kind"] != "bearer"
                || v["attempt"].as_str().is_none_or(str::is_empty)
            {
                return Err(denied());
            }
            v["presentation"]["token"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(denied)
        })
    }
}
