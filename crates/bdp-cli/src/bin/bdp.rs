//! `bdp` — the canonical Beads Protocol CLI: a generic, discovery-driven rep<T> HTTP client.
//!
//! It talks to ANY BDP backend over the wire (v0.2.3: rep<T>, Outcome{kind}, call-by-path). It
//! hardcodes NO pack — the operation catalog comes from discovery (`GET /:capabilities`), so the
//! Issue workflow is just `bdp call issue/claim --arguments '{"issue":{"id":"i1"}}'`, not a baked-in
//! `bdp claim`. The generic verbs (create/show/list/update/delete) are the core BDP primitives over
//! the rep<T> envelope; everything is pass-through JSON so the client is backend-agnostic.
//!
//! Connection: `--server URL` (global) › `$BDP_SERVER` › the saved default (`bdp connect URL`) ›
//! `http://127.0.0.1:8787`. Reuses the pin-agnostic raw HTTP transport from `bdp_protocol::http`.
//!
//! Wire contract: rep<T> = { id, type:PathString, authority?, body, metadata?, provenance?,
//! createdAt?, storageClass? }. Routes: POST / (create), GET /<id> (show), GET /?… (list),
//! PUT/PATCH/DELETE /<id>, POST /<op>:call (call). Full detail in the backend's WIRE-CONTRACT.

use std::io::Write as _;

use anyhow::{anyhow, bail, Context, Result};
use clap::{Parser, Subcommand};
use serde_json::{json, Value};

use bdp_protocol::http::{self, Outgoing};

const DEFAULT_SERVER: &str = "http://127.0.0.1:8787";

#[derive(Parser)]
#[command(name = "bdp", version, about = "Beads Protocol CLI — a generic, discovery-driven rep<T> client")]
struct Cli {
    /// Backend base URL (e.g. http://127.0.0.1:8787). Overrides $BDP_SERVER and the saved default.
    #[arg(long, global = true)]
    server: Option<String>,
    /// Emit raw JSON (not pretty-printed).
    #[arg(long, global = true)]
    raw: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Store the default backend after reading its discovery (or --clear to forget it).
    Connect {
        /// The backend base URL to save as the default. Omit to show the current default.
        url: Option<String>,
        /// Forget the saved default.
        #[arg(long)]
        clear: bool,
    },
    /// Read the backend's discovery document (GET /:capabilities): capabilities + op catalog.
    #[command(alias = "inspect", alias = "discover", name = "scope-inspect")]
    ScopeInspect,
    /// create — admit a new resource (POST /). The server mints the id unless --id is given.
    Create {
        /// The resource type path (e.g. issue/task).
        #[arg(long = "type")]
        type_: String,
        /// Exact caller-proposed id.
        #[arg(long)]
        id: Option<String>,
        /// The resource body as JSON (the domain payload). Default {}.
        #[arg(long, default_value = "{}")]
        body: String,
        /// Optional metadata JSON.
        #[arg(long)]
        metadata: Option<String>,
    },
    /// show — read a resource (GET /<id>), optionally a pinned --revision.
    Show {
        reference: String,
        #[arg(long)]
        revision: Option<String>,
    },
    /// list — current resources (GET /). Filters: --type, --where key=val (eq), --has FIELD.
    List {
        #[arg(long = "type")]
        type_: Option<String>,
        /// Repeatable `body.path=value` equality filter (e.g. --where body.status=open).
        #[arg(long = "where", value_name = "K=V")]
        where_: Vec<String>,
        /// Repeatable presence filter on a field path.
        #[arg(long)]
        has: Vec<String>,
        #[arg(long)]
        limit: Option<u32>,
    },
    /// update — edit a resource's body via object-edits, lowering to a root-addressed JSON Patch
    /// (PATCH /<id>). --set-property k=json (repeatable), --unset-property k, or a raw --patch.
    Update {
        reference: String,
        /// Repeatable `key=jsonvalue` set over /body (value parsed as JSON, else a string).
        #[arg(long = "set-property", value_name = "K=V")]
        set: Vec<String>,
        /// Repeatable key to remove from /body.
        #[arg(long = "unset-property", value_name = "K")]
        unset: Vec<String>,
        /// A raw JSON-Patch array (root-addressed: /body/…, /metadata/…). Exclusive with --set/--unset.
        #[arg(long)]
        patch: Option<String>,
        #[arg(long)]
        if_revision: Option<String>,
    },
    /// delete — retire a resource (DELETE /<id>). Requires --force (apply intent).
    Delete {
        reference: String,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        if_revision: Option<String>,
    },
    /// call — invoke an operation by its path (POST /<name>:call). --arguments is ONE JSON object
    /// {argName: value}, lowered to the wire Request's [{name,value}] list.
    Call {
        /// The operation path (e.g. issue/claim, issue/dep/add).
        name: String,
        /// The call arguments as a single JSON object. Default {}.
        #[arg(long, default_value = "{}")]
        arguments: String,
        /// Optional acting principal id (rides in request provenance; the actor for claim/etc).
        #[arg(long)]
        principal: Option<String>,
        /// async disposition (?mode=async). Default sync.
        #[arg(long)]
        r#async: bool,
    },
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let cli = Cli::parse();
    if let Err(e) = run(cli).await {
        eprintln!("bdp: {e:#}");
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> Result<()> {
    let pretty = !cli.raw;
    match &cli.cmd {
        Cmd::Connect { url, clear } => {
            if *clear {
                clear_default()?;
                println!("default backend cleared");
                return Ok(());
            }
            match url {
                Some(u) => {
                    // read discovery to validate before saving
                    let resp = get(u, "/:capabilities").await
                        .with_context(|| format!("connecting to {u}"))?;
                    if resp.status != 200 {
                        bail!("discovery failed: HTTP {} from {u}/:capabilities", resp.status);
                    }
                    save_default(u)?;
                    println!("connected — default backend saved: {u}");
                    emit(&resp.body, pretty)
                }
                None => {
                    println!("default backend: {}", resolve_server(&cli)?);
                    Ok(())
                }
            }
        }
        Cmd::ScopeInspect => {
            let server = resolve_server(&cli)?;
            let resp = get(&server, "/:capabilities").await?;
            finish(resp, pretty)
        }
        Cmd::Create { type_, id, body, metadata } => {
            let server = resolve_server(&cli)?;
            let body_v = parse_json(body, "--body")?;
            let mut req = json!({ "type": type_, "body": body_v });
            if let Some(i) = id {
                req["requestedId"] = json!({ "id": i });
            }
            if let Some(m) = metadata {
                req["metadata"] = parse_json(m, "--metadata")?;
            }
            let resp = post(&server, "/", &req, vec![]).await?;
            finish(resp, pretty)
        }
        Cmd::Show { reference, revision } => {
            let server = resolve_server(&cli)?;
            let path = match revision {
                Some(r) => format!("/{}?revision={}", enc(reference), enc(r)),
                None => format!("/{}", enc(reference)),
            };
            let resp = get(&server, &path).await?;
            finish(resp, pretty)
        }
        Cmd::List { type_, where_, has, limit } => {
            let server = resolve_server(&cli)?;
            let mut q: Vec<String> = Vec::new();
            if let Some(t) = type_ { q.push(format!("type={}", enc(t))); }
            for w in where_ {
                let (k, v) = w.split_once('=').ok_or_else(|| anyhow!("--where expects key=value, got '{w}'"))?;
                q.push(format!("where.{}={}", enc(k), enc(v)));
            }
            for h in has { q.push(format!("has={}", enc(h))); }
            if let Some(n) = limit { q.push(format!("limit={n}")); }
            let path = if q.is_empty() { "/".to_string() } else { format!("/?{}", q.join("&")) };
            let resp = get(&server, &path).await?;
            finish(resp, pretty)
        }
        Cmd::Update { reference, set, unset, patch, if_revision } => {
            let server = resolve_server(&cli)?;
            let patch_doc = build_patch(set, unset, patch.as_deref())?;
            let mut headers = vec![("content-type".to_string(), "application/json-patch+json".to_string())];
            if let Some(r) = if_revision { headers.push(("if-match".to_string(), format!("\"{r}\""))); }
            let resp = send(&server, "PATCH", &format!("/{}", enc(reference)),
                serde_json::to_vec(&patch_doc)?, headers).await?;
            finish(resp, pretty)
        }
        Cmd::Delete { reference, force, if_revision } => {
            let server = resolve_server(&cli)?;
            if !force {
                // apply intent required; a non-forced delete is a no-op preview here.
                println!("{}", json!({
                    "preview": "delete",
                    "reference": reference,
                    "note": "nothing deleted — re-run with --force to apply",
                }));
                return Ok(());
            }
            let mut headers = vec![];
            if let Some(r) = if_revision { headers.push(("if-match".to_string(), format!("\"{r}\""))); }
            let resp = send(&server, "DELETE", &format!("/{}", enc(reference)), vec![], headers).await?;
            finish(resp, pretty)
        }
        Cmd::Call { name, arguments, principal, r#async } => {
            let server = resolve_server(&cli)?;
            let args_obj = parse_json(arguments, "--arguments")?;
            let arguments = lower_arguments(&args_obj)?;
            let mut req = json!({ "arguments": arguments });
            if let Some(pr) = principal {
                req["provenance"] = json!({ "principals": [{ "id": pr }], "inception": "unknown", "committedAt": "" });
            }
            let path = if *r#async { format!("/{}:call?mode=async", enc_op(name)) } else { format!("/{}:call", enc_op(name)) };
            let resp = post(&server, &path, &req, vec![]).await?;
            finish(resp, pretty)
        }
    }
}

// ---- HTTP ----------------------------------------------------------------------

fn host_of(server: &str) -> Result<String> {
    let s = server.trim_end_matches('/');
    let s = s.strip_prefix("http://").or_else(|| s.strip_prefix("https://")).unwrap_or(s);
    if s.is_empty() { bail!("empty server URL"); }
    Ok(s.to_string())
}

async fn send(server: &str, method: &str, target: &str, body: Vec<u8>, headers: Vec<(String, String)>) -> Result<http::HttpResponse> {
    let host = host_of(server)?;
    let out = Outgoing { method, host: &host, target, headers, body };
    http::send(out).await.map_err(|e| anyhow!("request failed: {e}"))
}

async fn get(server: &str, path: &str) -> Result<http::HttpResponse> {
    send(server, "GET", path, vec![], vec![]).await
}

async fn post(server: &str, path: &str, body: &Value, mut headers: Vec<(String, String)>) -> Result<http::HttpResponse> {
    headers.push(("content-type".to_string(), "application/json".to_string()));
    send(server, "POST", path, serde_json::to_vec(body)?, headers).await
}

/// Print the response body (pretty by default) and exit non-zero on an HTTP error status.
fn finish(resp: http::HttpResponse, pretty: bool) -> Result<()> {
    emit(&resp.body, pretty)?;
    if resp.status >= 400 {
        std::process::exit(exit_for(resp.status));
    }
    Ok(())
}

fn emit(body: &[u8], pretty: bool) -> Result<()> {
    let out = std::io::stdout();
    let mut h = out.lock();
    match serde_json::from_slice::<Value>(body) {
        Ok(v) if pretty => writeln!(h, "{}", serde_json::to_string_pretty(&v)?)?,
        Ok(v) => writeln!(h, "{}", serde_json::to_string(&v)?)?,
        Err(_) => writeln!(h, "{}", String::from_utf8_lossy(body))?,
    }
    Ok(())
}

/// Map an HTTP error status to an exit code family: 4 = client/request, 5 = server, 3 = not impl.
fn exit_for(status: u16) -> i32 {
    match status {
        501 => 3,
        400..=499 => 4,
        _ => 5,
    }
}

// ---- request building ----------------------------------------------------------

/// Lower `--arguments '{"issue":{"id":"i1"}, "closeReason":"done"}'` to the wire Request's
/// `arguments: [{name, value}]` list. A bare JSON object's keys become arg names.
fn lower_arguments(obj: &Value) -> Result<Value> {
    let map = obj.as_object().ok_or_else(|| anyhow!("--arguments must be a JSON object {{name: value}}"))?;
    let list: Vec<Value> = map.iter().map(|(k, v)| json!({ "name": k, "value": v })).collect();
    Ok(Value::Array(list))
}

/// Build a root-addressed JSON Patch from object-edit flags or a raw --patch.
fn build_patch(set: &[String], unset: &[String], raw: Option<&str>) -> Result<Value> {
    if let Some(p) = raw {
        if !set.is_empty() || !unset.is_empty() {
            bail!("--patch is exclusive with --set-property/--unset-property");
        }
        let v = parse_json(p, "--patch")?;
        if !v.is_array() { bail!("--patch must be a JSON Patch array"); }
        return Ok(v);
    }
    if set.is_empty() && unset.is_empty() {
        bail!("update needs --set-property, --unset-property, or --patch");
    }
    let mut ops = Vec::new();
    for s in set {
        let (k, v) = s.split_once('=').ok_or_else(|| anyhow!("--set-property expects key=value, got '{s}'"))?;
        // value parsed as JSON, else treated as a string literal
        let val: Value = serde_json::from_str(v).unwrap_or_else(|_| json!(v));
        ops.push(json!({ "op": "add", "path": format!("/body/{}", k), "value": val }));
    }
    for k in unset {
        ops.push(json!({ "op": "remove", "path": format!("/body/{}", k) }));
    }
    Ok(Value::Array(ops))
}

fn parse_json(s: &str, flag: &str) -> Result<Value> {
    serde_json::from_str(s).with_context(|| format!("{flag} must be valid JSON"))
}

/// Percent-encode a path segment (ids). `enc_op` keeps `/` for multi-segment op paths.
fn enc(s: &str) -> String {
    http::pct_encode(s)
}
fn enc_op(s: &str) -> String {
    s.split('/').map(http::pct_encode).collect::<Vec<_>>().join("/")
}

// ---- saved default backend ------------------------------------------------------

fn resolve_server(cli: &Cli) -> Result<String> {
    if let Some(s) = &cli.server { return Ok(s.clone()); }
    if let Ok(s) = std::env::var("BDP_SERVER") { if !s.is_empty() { return Ok(s); } }
    if let Some(s) = load_default() { return Ok(s); }
    Ok(DEFAULT_SERVER.to_string())
}

fn config_path() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(std::path::Path::new(&home).join(".config").join("bdp").join("server"))
}

fn load_default() -> Option<String> {
    let p = config_path()?;
    std::fs::read_to_string(p).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn save_default(url: &str) -> Result<()> {
    let p = config_path().ok_or_else(|| anyhow!("no HOME to save the default backend"))?;
    if let Some(dir) = p.parent() { std::fs::create_dir_all(dir)?; }
    std::fs::write(&p, url).with_context(|| format!("writing {}", p.display()))?;
    Ok(())
}

fn clear_default() -> Result<()> {
    if let Some(p) = config_path() {
        let _ = std::fs::remove_file(p);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lower_arguments_to_name_value_list() {
        let obj = json!({ "issue": { "id": "i1" }, "closeReason": "done" });
        let lowered = lower_arguments(&obj).unwrap();
        let arr = lowered.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        // each element is {name, value}; a ref arg keeps its {id} object
        let issue = arr.iter().find(|a| a["name"] == "issue").unwrap();
        assert_eq!(issue["value"]["id"], "i1");
        let reason = arr.iter().find(|a| a["name"] == "closeReason").unwrap();
        assert_eq!(reason["value"], "done");
    }

    #[test]
    fn build_patch_from_set_and_unset() {
        let p = build_patch(&["status=\"in_progress\"".into(), "priority=3".into()], &["notes".into()], None).unwrap();
        let ops = p.as_array().unwrap();
        assert_eq!(ops.len(), 3);
        assert_eq!(ops[0], json!({ "op": "add", "path": "/body/status", "value": "in_progress" }));
        assert_eq!(ops[1], json!({ "op": "add", "path": "/body/priority", "value": 3 }));
        assert_eq!(ops[2], json!({ "op": "remove", "path": "/body/notes" }));
    }

    #[test]
    fn build_patch_bare_string_value_and_raw_exclusivity() {
        // a non-JSON value is taken as a string literal
        let p = build_patch(&["status=open".into()], &[], None).unwrap();
        assert_eq!(p[0]["value"], "open");
        // --patch is exclusive with --set
        assert!(build_patch(&["a=1".into()], &[], Some("[]")).is_err());
        // empty update is refused
        assert!(build_patch(&[], &[], None).is_err());
    }

    #[test]
    fn host_strips_scheme_and_trailing_slash() {
        assert_eq!(host_of("http://127.0.0.1:8787/").unwrap(), "127.0.0.1:8787");
        assert_eq!(host_of("https://example.test:9000").unwrap(), "example.test:9000");
        assert_eq!(host_of("127.0.0.1:7777").unwrap(), "127.0.0.1:7777");
    }

    #[test]
    fn enc_op_preserves_path_separators() {
        assert_eq!(enc_op("issue/dep/add"), "issue/dep/add");
        // a segment with a space is encoded, the slashes kept
        assert_eq!(enc_op("issue/claim next"), "issue/claim%20next");
    }
}
