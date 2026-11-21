//! `bdp` — the canonical Beads Protocol CLI: a generic, discovery-driven rep<T> HTTP client.
//!
//! Two layers, one coherent command tree (clap builder):
//!   * GENERIC verbs — the core BDP primitives over the rep<T> envelope: connect, scope-inspect,
//!     create, show, list, update, delete, call. These work against ANY rep<T> backend.
//!   * TYPED pack commands — generated AT RUNTIME from the backend's discovery
//!     (`GET /sys/capabilities` → `packs`): per-type property flags with CLI hints and per-operation
//!     signatures. So `bdp issue create "<title>" --priority 1 -a alice` and `bdp issue claim <ref>`
//!     and `bdp issue dep add <source> <target>` exist only because the connected service advertises
//!     the Issue pack — the CLI hardcodes NO pack. (Lydia-pinned discovery-signatures contract.)
//!
//! Connection: `--server URL` › `$BDP_SERVER` › saved default (`bdp connect URL`) › localhost:8787.

use std::io::Write as _;

use anyhow::{anyhow, bail, Context, Result};
use clap::{Arg, ArgAction, ArgMatches, Command};
use serde::Deserialize;
use serde_json::{json, Value};

use bdp_protocol::http::{self, Outgoing};

const DEFAULT_SERVER: &str = "http://127.0.0.1:8787";

// =============================================================================
// Discovery catalog DTOs (client-side mirror of what /sys/capabilities serves)
// =============================================================================

#[derive(Debug, Clone, Deserialize)]
struct Discovery {
    #[serde(default)]
    packs: Vec<Pack>,
}

#[derive(Debug, Clone, Deserialize)]
struct Pack {
    name: String,
    #[serde(default)]
    types: Vec<TypeDesc>,
    #[serde(default)]
    operations: Vec<OpDesc>,
}

#[derive(Debug, Clone, Deserialize)]
struct TypeDesc {
    r#type: String,
    #[serde(default)]
    properties: Vec<PropDesc>,
}

#[derive(Debug, Clone, Deserialize)]
struct PropDesc {
    name: String,
    #[serde(rename = "type", default)]
    r#type: String,
    #[serde(default)]
    required: bool,
    #[serde(default)]
    cli: CliHints,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct CliHints {
    alias: Option<String>,
    positional: Option<u32>,
    default: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
struct OpDesc {
    path: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    parameters: Vec<ParamDesc>,
}

#[derive(Debug, Clone, Deserialize)]
struct ParamDesc {
    name: String,
    #[serde(rename = "type", default)]
    r#type: String,
    #[serde(default)]
    required: bool,
    #[serde(default)]
    cli: CliHints,
}

/// Leak a dynamically-built string to `&'static str` for clap's builder (clap needs `'static`
/// names/help; these live for the whole process anyway).
fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

// =============================================================================
// main — assemble the command tree (static + discovered), parse, dispatch
// =============================================================================

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let argv: Vec<String> = std::env::args().collect();
    // Resolve the server from argv/$BDP_SERVER/saved-default BEFORE building the tree, so the
    // discovered pack commands appear in `--help` too.
    let server = preresolve_server(&argv);
    let packs = fetch_packs(&server).await; // best-effort; empty when the backend is unreachable

    let cmd = build_cli(&packs);
    let matches = cmd.get_matches_from(&argv);

    if let Err(e) = dispatch(&matches, &packs).await {
        eprintln!("bdp: {e:#}");
        std::process::exit(1);
    }
}

fn build_cli(packs: &[Pack]) -> Command {
    let mut cmd = Command::new("bdp")
        .version(env!("CARGO_PKG_VERSION"))
        .about("Beads Protocol CLI — generic rep<T> verbs + typed commands discovered from the service")
        .arg_required_else_help(true)
        .subcommand_required(true)
        .arg(Arg::new("server").long("server").global(true).help("Backend base URL (overrides $BDP_SERVER / saved default)"))
        .arg(Arg::new("raw").long("raw").global(true).action(ArgAction::SetTrue).help("Emit raw (not pretty) JSON"))
        .arg(Arg::new("principal").long("principal").global(true).help("Acting principal id (rides in a call's provenance)"));

    // ---- generic verbs (the core BDP primitives) ----
    cmd = cmd
        .subcommand(Command::new("connect").about("Save a default backend after reading its discovery")
            .arg(Arg::new("url").help("Backend base URL to save (omit to show current)"))
            .arg(Arg::new("clear").long("clear").action(ArgAction::SetTrue).help("Forget the saved default")))
        .subcommand(Command::new("scope-inspect").visible_alias("inspect").visible_alias("discover")
            .about("Read the backend's discovery document (capabilities + packs)"))
        .subcommand(Command::new("create").about("create — admit a new resource (generic)")
            .arg(Arg::new("type").long("type").required(true).help("Resource type path, e.g. issue/task"))
            .arg(Arg::new("id").long("id").help("Exact caller-proposed id"))
            .arg(Arg::new("body").long("body").default_value("{}").help("Body JSON"))
            .arg(Arg::new("metadata").long("metadata").help("Metadata JSON")))
        .subcommand(Command::new("show").about("show — read a resource (GET /<id>)")
            .arg(Arg::new("reference").required(true))
            .arg(Arg::new("revision").long("revision")))
        .subcommand(Command::new("list").about("list — current resources")
            .arg(Arg::new("type").long("type"))
            .arg(Arg::new("where").long("where").action(ArgAction::Append).value_name("K=V"))
            .arg(Arg::new("has").long("has").action(ArgAction::Append))
            .arg(Arg::new("limit").long("limit")))
        .subcommand(Command::new("update").about("update — object-edits → root-addressed JSON Patch")
            .arg(Arg::new("reference").required(true))
            .arg(Arg::new("set-property").long("set-property").action(ArgAction::Append).value_name("K=V"))
            .arg(Arg::new("unset-property").long("unset-property").action(ArgAction::Append).value_name("K"))
            .arg(Arg::new("patch").long("patch").help("Raw JSON-Patch array"))
            .arg(Arg::new("if-revision").long("if-revision")))
        .subcommand(Command::new("delete").about("delete — retire a resource (needs --force)")
            .arg(Arg::new("reference").required(true))
            .arg(Arg::new("force").long("force").action(ArgAction::SetTrue))
            .arg(Arg::new("if-revision").long("if-revision")))
        .subcommand(Command::new("call").about("call — invoke an operation by path (POST /<name>:call)")
            .arg(Arg::new("name").required(true).help("Operation path, e.g. issue/claim"))
            .arg(Arg::new("arguments").long("arguments").default_value("{}").help("One JSON object {name: value}"))
            .arg(Arg::new("async").long("async").action(ArgAction::SetTrue)));

    // ---- typed pack commands (generated from discovery) ----
    for pack in packs {
        cmd = cmd.subcommand(build_pack_cmd(pack));
    }
    cmd
}

/// Build the `bdp <pack>` subcommand: a typed `create` (from the base type's property hints) plus a
/// subcommand per operation (nested one level for `pack/<group>/<verb>` paths like `issue/dep/add`).
fn build_pack_cmd(pack: &Pack) -> Command {
    let mut c = Command::new(leak(pack.name.clone()))
        .about(leak(format!("The '{}' pack (discovered)", pack.name)))
        .subcommand_required(true)
        .arg_required_else_help(true);

    // typed `create` from the base (pack-named) type's properties
    if let Some(base) = pack.types.iter().find(|t| t.r#type == pack.name) {
        let mut create = Command::new("create").about(leak(format!("Create a '{}' (typed from the pack schema)", pack.name)))
            .arg(Arg::new("kind").long("kind").help(leak(format!("Concrete subtype leaf (default task), e.g. bug → {}/bug", pack.name))))
            .arg(Arg::new("id").long("id").help("Exact caller-proposed id"))
            .arg(Arg::new("metadata").long("metadata").help("Metadata JSON"));
        for p in &base.properties {
            create = create.arg(prop_arg(p));
        }
        c = c.subcommand(create);
    }

    // operations: group by the segment after the pack name
    use std::collections::BTreeMap;
    let mut groups: BTreeMap<String, Vec<&OpDesc>> = BTreeMap::new();
    let mut direct: Vec<&OpDesc> = Vec::new();
    for op in &pack.operations {
        let rest: Vec<&str> = op.path.split('/').skip(1).collect(); // after the pack name
        match rest.as_slice() {
            [_verb] => direct.push(op),
            [group, _verb] => groups.entry(group.to_string()).or_default().push(op),
            _ => direct.push(op), // deeper paths: fall back to a flat verb (joined)
        }
    }
    for op in direct {
        c = c.subcommand(op_cmd(op));
    }
    for (group, ops) in groups {
        let mut g = Command::new(leak(group.clone())).about(leak(format!("'{group}' operations"))).subcommand_required(true).arg_required_else_help(true);
        for op in ops {
            g = g.subcommand(op_cmd(op));
        }
        c = c.subcommand(g);
    }
    c
}

/// A clap Arg for a type property, honoring cli hints (positional index / alias letter / default).
fn prop_arg(p: &PropDesc) -> Arg {
    let name: &'static str = Box::leak(p.name.clone().into_boxed_str());
    let mut a = Arg::new(name);
    if let Some(pos) = p.cli.positional {
        a = a.index((pos + 1) as usize).required(p.required);
    } else {
        a = a.long(name);
        if let Some(al) = &p.cli.alias {
            if let Some(ch) = al.chars().next() {
                a = a.short(ch);
            }
        }
    }
    if let Some(d) = &p.cli.default {
        a = a.default_value(leak(json_scalar_to_string(d)));
    }
    a.help(leak(format!("{} ({})", p.name, p.r#type)))
}

/// The leaf command for one operation: positional params by cli.positional, the rest as flags.
fn op_cmd(op: &OpDesc) -> Command {
    let verb = op.path.rsplit('/').next().unwrap_or(&op.path).to_string();
    let mut c = Command::new(leak(verb)).about(leak(op.summary.clone()));
    for p in &op.parameters {
        let name: &'static str = leak(p.name.clone());
        let mut a = Arg::new(name);
        if let Some(pos) = p.cli.positional {
            a = a.index((pos + 1) as usize).required(p.required);
        } else {
            a = a.long(name);
        }
        c = c.arg(a.help(leak(format!("{} ({})", p.name, p.r#type))));
    }
    c
}

// =============================================================================
// dispatch
// =============================================================================

async fn dispatch(m: &ArgMatches, packs: &[Pack]) -> Result<()> {
    let server = resolve_server(m)?;
    let pretty = !m.get_flag("raw");
    let (name, sub) = m.subcommand().ok_or_else(|| anyhow!("no subcommand"))?;

    // a discovered pack?
    if let Some(pack) = packs.iter().find(|p| p.name == name) {
        return dispatch_pack(&server, pretty, pack, sub).await;
    }

    match name {
        "connect" => cmd_connect(m, sub, pretty).await,
        "scope-inspect" => finish(get(&server, "/sys/capabilities").await?, pretty),
        "create" => {
            let body = parse_json(sub.get_one::<String>("body").unwrap(), "--body")?;
            let mut req = json!({ "type": sub.get_one::<String>("type").unwrap(), "body": strip_ro(body) });
            if let Some(id) = sub.get_one::<String>("id") { req["requestedId"] = json!({ "id": id }); }
            if let Some(md) = sub.get_one::<String>("metadata") { req["metadata"] = parse_json(md, "--metadata")?; }
            finish(post(&server, "/", &req, vec![]).await?, pretty)
        }
        "show" => {
            let r = sub.get_one::<String>("reference").unwrap();
            let path = match sub.get_one::<String>("revision") {
                Some(rev) => format!("/{}?revision={}", enc(r), enc(rev)),
                None => format!("/{}", enc(r)),
            };
            finish(get(&server, &path).await?, pretty)
        }
        "list" => finish(get(&server, &list_path(sub)?).await?, pretty),
        "update" => {
            let r = sub.get_one::<String>("reference").unwrap();
            let set: Vec<String> = collect(sub, "set-property");
            let unset: Vec<String> = collect(sub, "unset-property");
            let patch_doc = build_patch(&set, &unset, sub.get_one::<String>("patch").map(String::as_str))?;
            let mut headers = vec![("content-type".into(), "application/json-patch+json".into())];
            if let Some(rev) = sub.get_one::<String>("if-revision") { headers.push(("if-match".into(), format!("\"{rev}\""))); }
            finish(send(&server, "PATCH", &format!("/{}", enc(r)), serde_json::to_vec(&patch_doc)?, headers).await?, pretty)
        }
        "delete" => {
            let r = sub.get_one::<String>("reference").unwrap();
            if !sub.get_flag("force") {
                println!("{}", json!({ "preview": "delete", "reference": r, "note": "nothing deleted — re-run with --force" }));
                return Ok(());
            }
            let mut headers = vec![];
            if let Some(rev) = sub.get_one::<String>("if-revision") { headers.push(("if-match".into(), format!("\"{rev}\""))); }
            finish(send(&server, "DELETE", &format!("/{}", enc(r)), vec![], headers).await?, pretty)
        }
        "call" => {
            let name = sub.get_one::<String>("name").unwrap();
            let args = parse_json(sub.get_one::<String>("arguments").unwrap(), "--arguments")?;
            finish(do_call(&server, name, lower_arguments(&args)?, sub.get_one::<String>("principal").map(String::as_str), sub.get_flag("async")).await?, pretty)
        }
        other => bail!("unknown command '{other}'"),
    }
}

/// Dispatch a discovered pack subcommand: `create` → POST /, an op → POST /<path>:call.
async fn dispatch_pack(server: &str, pretty: bool, pack: &Pack, sub: &ArgMatches) -> Result<()> {
    let (verb, leaf) = sub.subcommand().ok_or_else(|| anyhow!("'{}' needs a subcommand", pack.name))?;

    if verb == "create" {
        let base = pack.types.iter().find(|t| t.r#type == pack.name)
            .ok_or_else(|| anyhow!("pack '{}' has no base type", pack.name))?;
        let kind = leaf.get_one::<String>("kind").cloned().unwrap_or_else(|| "task".to_string());
        let ty = format!("{}/{}", pack.name, kind);
        let mut body = serde_json::Map::new();
        for p in &base.properties {
            if let Some(v) = leaf.get_one::<String>(&p.name) {
                body.insert(p.name.clone(), coerce(v, &p.r#type));
            }
        }
        let mut req = json!({ "type": ty, "body": Value::Object(body) });
        if let Some(id) = leaf.get_one::<String>("id") { req["requestedId"] = json!({ "id": id }); }
        if let Some(md) = leaf.get_one::<String>("metadata") { req["metadata"] = parse_json(md, "--metadata")?; }
        return finish(post(server, "/", &req, vec![]).await?, pretty);
    }

    // an operation: reconstruct its path and find it in the pack
    let (op_path, op_leaf) = match leaf.subcommand() {
        Some((inner_verb, inner)) => (format!("{}/{}/{}", pack.name, verb, inner_verb), inner),
        None => (format!("{}/{}", pack.name, verb), leaf),
    };
    let op = pack.operations.iter().find(|o| o.path == op_path)
        .ok_or_else(|| anyhow!("no operation '{op_path}'"))?;

    // build the arguments object from the op's declared parameters
    let mut args = serde_json::Map::new();
    for p in &op.parameters {
        if let Some(v) = op_leaf.get_one::<String>(&p.name) {
            // ref-typed params → {"id": v}; scalars coerced by declared type
            let val = if p.r#type.starts_with("ref<") { json!({ "id": v }) } else { coerce(v, &p.r#type) };
            args.insert(p.name.clone(), val);
        }
    }
    let arguments = lower_arguments(&Value::Object(args))?;
    let principal = op_leaf.get_one::<String>("principal").map(String::as_str);
    finish(do_call(server, &op_path, arguments, principal, false).await?, pretty)
}

async fn cmd_connect(top: &ArgMatches, sub: &ArgMatches, pretty: bool) -> Result<()> {
    if sub.get_flag("clear") {
        clear_default()?;
        println!("default backend cleared");
        return Ok(());
    }
    match sub.get_one::<String>("url") {
        Some(u) => {
            let resp = get(u, "/sys/capabilities").await.with_context(|| format!("connecting to {u}"))?;
            if resp.status != 200 { bail!("discovery failed: HTTP {} from {u}", resp.status); }
            save_default(u)?;
            println!("connected — default backend saved: {u}");
            emit(&resp.body, pretty)
        }
        None => {
            println!("default backend: {}", resolve_server(top)?);
            Ok(())
        }
    }
}

// =============================================================================
// HTTP + request building
// =============================================================================

fn host_of(server: &str) -> Result<String> {
    let s = server.trim_end_matches('/');
    let s = s.strip_prefix("http://").or_else(|| s.strip_prefix("https://")).unwrap_or(s);
    if s.is_empty() { bail!("empty server URL"); }
    Ok(s.to_string())
}

async fn send(server: &str, method: &str, target: &str, body: Vec<u8>, headers: Vec<(String, String)>) -> Result<http::HttpResponse> {
    let host = host_of(server)?;
    http::send(Outgoing { method, host: &host, target, headers, body }).await.map_err(|e| anyhow!("request failed: {e}"))
}

async fn get(server: &str, path: &str) -> Result<http::HttpResponse> {
    send(server, "GET", path, vec![], vec![]).await
}

async fn post(server: &str, path: &str, body: &Value, mut headers: Vec<(String, String)>) -> Result<http::HttpResponse> {
    headers.push(("content-type".into(), "application/json".into()));
    send(server, "POST", path, serde_json::to_vec(body)?, headers).await
}

async fn do_call(server: &str, op_path: &str, arguments: Value, principal: Option<&str>, is_async: bool) -> Result<http::HttpResponse> {
    let mut req = json!({ "arguments": arguments });
    if let Some(pr) = principal {
        req["provenance"] = json!({ "principals": [{ "id": pr }], "inception": "unknown", "committedAt": "" });
    }
    let path = if is_async { format!("/{}:call?mode=async", enc_op(op_path)) } else { format!("/{}:call", enc_op(op_path)) };
    post(server, &path, &req, vec![]).await
}

fn finish(resp: http::HttpResponse, pretty: bool) -> Result<()> {
    emit(&resp.body, pretty)?;
    if resp.status >= 400 { std::process::exit(exit_for(resp.status)); }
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

fn exit_for(status: u16) -> i32 {
    match status { 501 => 3, 400..=499 => 4, _ => 5 }
}

fn list_path(sub: &ArgMatches) -> Result<String> {
    let mut q: Vec<String> = Vec::new();
    if let Some(t) = sub.get_one::<String>("type") { q.push(format!("type={}", enc(t))); }
    for w in collect(sub, "where") {
        let (k, v) = w.split_once('=').ok_or_else(|| anyhow!("--where expects key=value, got '{w}'"))?;
        q.push(format!("where.{}={}", enc(k), enc(v)));
    }
    for h in collect(sub, "has") { q.push(format!("has={}", enc(&h))); }
    if let Some(n) = sub.get_one::<String>("limit") { q.push(format!("limit={n}")); }
    Ok(if q.is_empty() { "/".into() } else { format!("/?{}", q.join("&")) })
}

fn collect(sub: &ArgMatches, id: &str) -> Vec<String> {
    sub.get_many::<String>(id).map(|v| v.cloned().collect()).unwrap_or_default()
}

/// Lower `{argName: value}` to the wire Request's `[{name, value}]` list.
fn lower_arguments(obj: &Value) -> Result<Value> {
    let map = obj.as_object().ok_or_else(|| anyhow!("arguments must be a JSON object {{name: value}}"))?;
    Ok(Value::Array(map.iter().map(|(k, v)| json!({ "name": k, "value": v })).collect()))
}

fn build_patch(set: &[String], unset: &[String], raw: Option<&str>) -> Result<Value> {
    if let Some(p) = raw {
        if !set.is_empty() || !unset.is_empty() { bail!("--patch is exclusive with --set-property/--unset-property"); }
        let v = parse_json(p, "--patch")?;
        if !v.is_array() { bail!("--patch must be a JSON Patch array"); }
        return Ok(v);
    }
    if set.is_empty() && unset.is_empty() { bail!("update needs --set-property, --unset-property, or --patch"); }
    let mut ops = Vec::new();
    for s in set {
        let (k, v) = s.split_once('=').ok_or_else(|| anyhow!("--set-property expects key=value, got '{s}'"))?;
        let val: Value = serde_json::from_str(v).unwrap_or_else(|_| json!(v));
        ops.push(json!({ "op": "add", "path": format!("/body/{}", k), "value": val }));
    }
    for k in unset { ops.push(json!({ "op": "remove", "path": format!("/body/{}", k) })); }
    Ok(Value::Array(ops))
}

/// Coerce a CLI string to the JSON type the schema declares (number/bool stay typed; else string).
fn coerce(v: &str, ty: &str) -> Value {
    match ty {
        // prefer an integer so `priority 1` doesn't render as `1.0`
        "number" => v.parse::<i64>().map(|n| json!(n))
            .or_else(|_| v.parse::<f64>().map(|n| json!(n)))
            .unwrap_or_else(|_| json!(v)),
        "bool" => match v { "true" => json!(true), "false" => json!(false), _ => json!(v) },
        _ => json!(v),
    }
}

/// Read-only body members ignored on write (the backend strips them too; we avoid sending them).
fn strip_ro(mut body: Value) -> Value {
    const RO: &[&str] = &["isBlocked", "blockedByCount", "labels", "comments", "dependencies",
        "totalChildren", "closedChildren", "closeable", "createdBy", "closedBySession", "arrivalSeq",
        "leaseExpiresAt", "heartbeatAt", "leaseGrantedNode", "compactionLevel", "compactedAt"];
    if let Some(m) = body.as_object_mut() { for k in RO { m.remove(*k); } }
    body
}

fn parse_json(s: &str, flag: &str) -> Result<Value> {
    serde_json::from_str(s).with_context(|| format!("{flag} must be valid JSON"))
}

fn json_scalar_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn enc(s: &str) -> String { http::pct_encode(s) }
fn enc_op(s: &str) -> String { s.split('/').map(http::pct_encode).collect::<Vec<_>>().join("/") }

// =============================================================================
// server resolution + saved default
// =============================================================================

/// Pre-resolve the server from raw argv (before clap), so discovered pack commands are in `--help`.
fn preresolve_server(argv: &[String]) -> String {
    let mut i = 0;
    while i < argv.len() {
        if argv[i] == "--server" { if let Some(v) = argv.get(i + 1) { return v.clone(); } }
        if let Some(v) = argv[i].strip_prefix("--server=") { return v.to_string(); }
        i += 1;
    }
    std::env::var("BDP_SERVER").ok().filter(|s| !s.is_empty())
        .or_else(load_default)
        .unwrap_or_else(|| DEFAULT_SERVER.to_string())
}

fn resolve_server(m: &ArgMatches) -> Result<String> {
    if let Some(s) = m.get_one::<String>("server") { return Ok(s.clone()); }
    if let Ok(s) = std::env::var("BDP_SERVER") { if !s.is_empty() { return Ok(s); } }
    Ok(load_default().unwrap_or_else(|| DEFAULT_SERVER.to_string()))
}

async fn fetch_packs(server: &str) -> Vec<Pack> {
    match get(server, "/sys/capabilities").await {
        Ok(resp) if resp.status == 200 => serde_json::from_slice::<Discovery>(&resp.body).map(|d| d.packs).unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn config_path() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(std::path::Path::new(&home).join(".config").join("bdp").join("server"))
}
fn load_default() -> Option<String> {
    std::fs::read_to_string(config_path()?).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}
fn save_default(url: &str) -> Result<()> {
    let p = config_path().ok_or_else(|| anyhow!("no HOME to save the default backend"))?;
    if let Some(dir) = p.parent() { std::fs::create_dir_all(dir)?; }
    std::fs::write(&p, url).with_context(|| format!("writing {}", p.display()))?;
    Ok(())
}
fn clear_default() -> Result<()> {
    if let Some(p) = config_path() { let _ = std::fs::remove_file(p); }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lower_arguments_to_name_value_list() {
        let obj = json!({ "issue": { "id": "i1" }, "closeReason": "done" });
        let arr = lower_arguments(&obj).unwrap();
        let a = arr.as_array().unwrap();
        assert_eq!(a.len(), 2);
        assert_eq!(a.iter().find(|x| x["name"] == "issue").unwrap()["value"]["id"], "i1");
    }

    #[test]
    fn build_patch_set_unset() {
        let p = build_patch(&["status=\"wip\"".into(), "priority=3".into()], &["notes".into()], None).unwrap();
        let ops = p.as_array().unwrap();
        assert_eq!(ops[0], json!({ "op": "add", "path": "/body/status", "value": "wip" }));
        assert_eq!(ops[1]["value"], json!(3));
        assert_eq!(ops[2], json!({ "op": "remove", "path": "/body/notes" }));
        assert!(build_patch(&[], &[], None).is_err());
        assert!(build_patch(&["a=1".into()], &[], Some("[]")).is_err());
    }

    #[test]
    fn coerce_by_type() {
        assert_eq!(coerce("3", "number"), json!(3)); // integer, not 3.0
        assert_eq!(coerce("2.5", "number"), json!(2.5));
        assert_eq!(coerce("true", "bool"), json!(true));
        assert_eq!(coerce("hi", "string"), json!("hi"));
        assert_eq!(coerce("x", "number"), json!("x")); // non-numeric falls back to string
    }

    #[test]
    fn host_and_op_encoding() {
        assert_eq!(host_of("http://127.0.0.1:8787/").unwrap(), "127.0.0.1:8787");
        assert_eq!(enc_op("issue/dep/add"), "issue/dep/add");
    }

    #[test]
    fn strip_readonly_members() {
        let b = strip_ro(json!({ "title": "x", "isBlocked": true, "labels": [] }));
        assert_eq!(b, json!({ "title": "x" }));
    }
}
