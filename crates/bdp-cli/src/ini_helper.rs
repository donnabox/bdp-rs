//! Standalone beads.credential/v1 adapter. No credentials are returned on
//! argv, stderr or in errors.
#[allow(dead_code)] // The CLI alone builds a helper environment denylist.
mod credential_file;
mod machine_cache;
use anyhow::{ensure, Context, Result};
use credential_file::{
    Fields, Section, ENV_ERROR, FILE_ERROR, GRANT_ERROR, SECRET_ERROR, SECTION_ERROR,
};
use serde_json::{json, Value};
const VERSION: &str = "beads.credential/v1";

fn basic_component(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}
async fn grant(f: &Fields, resource: &str, req: &Value) -> Result<Value> {
    let secret = if let Some(file) = f.get("client_secret_file") {
        credential_file::private(std::path::Path::new(file)).context(FILE_ERROR)?
    } else {
        std::env::var(&f["client_secret_env"]).context(ENV_ERROR)?
    };
    let secret = secret
        .strip_suffix("\r\n")
        .or_else(|| secret.strip_suffix('\n'))
        .unwrap_or(&secret);
    ensure!(
        !secret.is_empty()
            && secret.len() <= 65536
            && !secret.starts_with('\u{feff}')
            && !secret.to_ascii_lowercase().starts_with("authorization:")
            && !secret.chars().any(|c| c.is_control() || c.is_whitespace()),
        SECRET_ERROR
    );
    let cache = if disk(f) {
        machine_cache::Cache::open(f, resource).ok()
    } else {
        None
    };
    let cached = cache.as_ref().and_then(|c| Some((c, c.tag(secret).ok()?)));
    if let Some((c, tag)) = &cached {
        if let Some(token) = c.read(tag, req) {
            return Ok(token);
        }
        c.clear()?;
    }
    let issued = machine_cache::now()?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .no_proxy()
        .timeout(std::time::Duration::from_secs(15))
        .build()?;
    let mut post = client
        .post(&f["token_endpoint"])
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json");
    let mut form = url::form_urlencoded::Serializer::new(String::new());
    form.append_pair("grant_type", "client_credentials");
    for k in ["scope", "audience", "resource"] {
        if let Some(v) = f.get(k).filter(|s| !s.is_empty()) {
            form.append_pair(k, v);
        }
    }
    if f.get("token_endpoint_auth_method")
        .is_some_and(|v| v == "client_secret_post")
    {
        form.append_pair("client_id", &f["client_id"])
            .append_pair("client_secret", secret);
    } else {
        post = post.basic_auth(
            basic_component(&f["client_id"]),
            Some(basic_component(secret)),
        );
    }
    let mut res = post.body(form.finish()).send().await?;
    ensure!(res.status() == 200, "grant rejected");
    let mut body = Vec::new();
    while let Some(chunk) = res.chunk().await? {
        ensure!(body.len() + chunk.len() <= 65536, "oversized grant");
        body.extend_from_slice(&chunk);
    }
    #[derive(serde::Deserialize)]
    struct Token {
        access_token: String,
        token_type: String,
        #[serde(default = "default_lifetime")]
        expires_in: u64,
    }
    fn default_lifetime() -> u64 {
        60
    }
    let t: Token = serde_json::from_slice(&body)?;
    ensure!(
        t.token_type.eq_ignore_ascii_case("bearer") && (1..=31536000).contains(&t.expires_in),
        "invalid grant"
    );
    ensure!(
        regex::Regex::new(r"^[A-Za-z0-9._~+/-]+=*$")?.is_match(&t.access_token),
        "invalid token"
    );
    let token = json!({"access_token":t.access_token,"expires_in":t.expires_in});
    // Returning the same value preserves the original HTTP 401. The
    // transport compares tokens before replay and the client does not save it.
    if machine_cache::refused(&t.access_token, req) {
        return Ok(token);
    }
    if let Some((c, tag)) = cached {
        let _ = c.save(&tag, issued, &token);
    }
    Ok(token)
}
fn disk(f: &Fields) -> bool {
    f.get("token_cache").is_none_or(|s| s == "disk")
}
async fn execute() -> Result<Value> {
    let args: Vec<_> = std::env::args().collect();
    ensure!(args.len() == 2, "action required");
    let raw = std::env::var("BEADS_CREDENTIAL_REQUEST")?;
    ensure!(raw.len() <= 8192, "oversized request");
    let v: Value = serde_json::from_str(&raw)?;
    ensure!(
        v["apiVersion"] == VERSION && v["kind"] == "CredentialRequest" && v["action"] == args[1],
        "invalid request"
    );
    let resource = v["resource"].as_str().context("missing resource")?;
    let url = url::Url::parse(resource)?;
    let origin = format!(
        "{}://{}:{}",
        url.scheme(),
        url.host().context("host")?,
        url.port_or_known_default().context("port")?
    );
    ensure!(
        v["origin"] == origin
            && url.query().is_none()
            && url.fragment().is_none()
            && url.username().is_empty()
            && url.password().is_none(),
        "invalid audience"
    );
    let cfg = &v["config"];
    let mut sections = credential_file::load(Some(resource))?
        .into_iter()
        .filter(|s| cfg["section"] == s.id);
    let section: Section = sections.next().context("missing section")?;
    ensure!(
        sections.next().is_none()
            && cfg["pin"] == section.fingerprint(resource)?
            && cfg["account"] == section.account(),
        "stale source"
    );
    if let Some(target) = section.endpoint.as_ref() {
        let parsed = url::Url::parse(target)?;
        let normalized = if parsed.path() == "/" && !target.ends_with('/') {
            parsed.as_str().trim_end_matches('/')
        } else {
            parsed.as_str()
        };
        ensure!(resource == normalized, "wrong mount");
    }
    if args[1] == "logout" && section.method() == "client_credentials" && disk(&section.fields) {
        let cache = machine_cache::Cache::open(&section.fields, resource)?;
        if let Some(hash) = cfg["evict_sha256"].as_str() {
            cache.evict(hash)?;
        } else {
            cache.clear()?;
        }
        return Ok(json!({"kind":"Status"}));
    }
    if args[1] == "login" || args[1] == "logout" {
        return Ok(json!({"kind":"CredentialError","error":"unsupported_action"}));
    }
    ensure!(
        args[1] == "get" && v["interactive"] == false,
        "expected noninteractive get"
    );
    let mut out = match section.method() {
        "password" => json!({"access_token":section.fields["password"]}),
        "client_credentials" => match grant(&section.fields, resource, &v).await {
            Ok(token) => token,
            Err(e) => {
                let (code, detail) = match e.to_string().as_str() {
                    FILE_ERROR => ("temporarily_unavailable", FILE_ERROR),
                    ENV_ERROR => ("temporarily_unavailable", ENV_ERROR),
                    SECRET_ERROR => ("invalid_request", SECRET_ERROR),
                    _ => ("temporarily_unavailable", GRANT_ERROR),
                };
                return Ok(
                    json!({"kind":"CredentialError","error":code,"error_description":detail}),
                );
            }
        },
        _ => anyhow::bail!("unexpected method"),
    };
    out["provider"] = match section.method() {
        "password" => json!({"id":"password","name":"Static password"}),
        _ => json!({"id":"client_credentials","name":"OAuth 2.0"}),
    };
    out["kind"] = json!("Credential");
    Ok(out)
}
#[tokio::main(flavor = "current_thread")]
async fn main() {
    let mut result = execute()
        .await
        .unwrap_or_else(|_| json!({"kind":"CredentialError","error":"invalid_request","error_description":SECTION_ERROR}));
    result["apiVersion"] = json!(VERSION);
    println!("{result}");
    if result["kind"] == "CredentialError" {
        std::process::exit(1)
    }
}
