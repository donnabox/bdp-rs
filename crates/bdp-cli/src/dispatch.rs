//! Bootstrap the connection before parsing operation-specific words and flags.
use super::*;
use bdp_cli::project::{Catalog, Refusal};
use serde_json::{Value, json};

/// clap normally exits 2 for usage errors. Keep its formatted diagnostics and
/// success exits for help, with the same usage status as projected commands.
fn client(args: Vec<std::ffi::OsString>) -> Result<Option<Cli>> {
    parsed(Cli::try_parse_from(args))
}

fn parsed(result: Result<Cli, clap::Error>) -> Result<Option<Cli>> {
    match result {
        Ok(cli) => Ok(Some(cli)),
        Err(e) if e.use_stderr() => Err(Refusal(e.to_string().trim_start_matches("error: ").trim_end().to_owned()).into()),
        Err(e) => {
            e.print()?;
            Ok(None)
        }
    }
}

/// Keep the original argv for clap. A remote operation's arguments are opaque until
/// reflect answers. Only client-owned global options are removed from those words.
pub(super) async fn start() -> Result<()> {
    let raw: Vec<_> = std::env::args_os().collect();
    controls(&raw)?;
    personal::start(raw).await
}

fn controls(raw: &[std::ffi::OsString]) -> Result<Option<bdp_protocol::rc811::Metadata>> {
    // Check before any discovery, including the projected command path.
    // Literal operands after the separator are never flags.
    let mut format_seen = false;
    let mut supplied = None;
    let mut controls = raw.iter().skip(1).take_while(|a| *a != "--");
    while let Some(arg) = controls.next() {
        match arg.to_str().and_then(|s| s.split('=').next()) {
            Some("--request-metadata") => {
                if supplied.is_some() { return Err(Refusal("duplicate --request-metadata".into()).into()); }
                let text = arg.to_str().unwrap().split_once('=').map(|(_,v)| v)
                    .or_else(|| controls.next()?.to_str())
                    .ok_or_else(|| Refusal("--request-metadata needs a JSON object".into()))?;
                supplied = Some(text.parse::<bdp_protocol::rc811::Metadata>().map_err(Refusal)?);
            }
            Some("--rc811") => return Err(Refusal("unknown option --rc811".into()).into()),
            Some("--output-mode") => return Err(Refusal("use --output-format instead of --output-mode".into()).into()),
            Some("--output-format") if format_seen => return Err(Refusal("duplicate --output-format".into()).into()),
            Some("--output-format") => format_seen = true,
            _ => {}
        }
    }
    Ok(supplied)
}

pub(super) async fn parse(mut raw: Vec<std::ffi::OsString>) -> Result<Option<Cli>> {
    let supplied = controls(&raw)?;
    let mut scope = None;
    let mut output = None;
    let mut principal = None;
    let mut attribution=attribution::Attribution::default();
    let mut core = None;
    let mut words = Vec::new();
    let mut args = raw.iter().enumerate().skip(1);
    while let Some((i, arg)) = args.next() {
        let s = arg.to_str().context("command arguments must be UTF-8")?;
        if s == "--" {
            words.push(s.to_owned());
            for (_, rest) in args {
                words.push(rest.to_str().context("operation arguments must be UTF-8")?.to_owned());
            }
            break;
        }
        let (key, inline) = s.split_once('=').map_or((s, None), |(k,v)| (k,Some(v)));
        if matches!(key,"--actor"|"--actor-id"|"--provenance") {
            let value=inline.or_else(||args.next()?.1.to_str().filter(|v|!v.starts_with("--"))).ok_or_else(||Refusal(format!("{key} needs a value")))?;
            let slot=match key {"--actor"=>&mut attribution.actor,"--actor-id"=>&mut attribution.actor_id,_=>&mut attribution.provenance};
            if slot.replace(value.to_owned()).is_some(){return Err(Refusal(format!("duplicate {key}")).into())}
            continue;
        }
        if key == "--request-metadata" {
            if inline.is_none() { args.next(); }
            continue;
        }
        if matches!(key, "--remote" | "-R" | "--output-format" | "--principal") {
            let value = inline.or_else(|| args.next()?.1.to_str().filter(|v| !v.starts_with('-')))
                .filter(|s| !s.is_empty()).ok_or_else(|| Refusal(format!("{key} needs a value")))?;
            let slot = match key { "--remote" | "-R" => &mut scope, "--principal" => &mut principal, _ => &mut output };
            if slot.replace(value.to_owned()).is_some() { return Err(Refusal(format!("duplicate {key}")).into()); }
            continue;
        }
        if core.is_none() && words.is_empty() {
            if matches!(s, "connect" | "disconnect" | "serve" | "service" | "types" | "operations" | "capabilities" | "call" | "scope") {
                return client(raw);
            }
            if s == "core" {
                core = Some(i);
                continue;
            }
        }
        words.push(s.to_owned());
    }
    if let Some(index) = core {
        raw.remove(index);
        raw[0] = "bdp core".into();
        // Only these operations have explicit package commands. Invoke is
        // dispatch semantics for root "call", never a Core command alias.
        let member = |name: &str| matches!(name,
            "show" | "list" | "create" | "update" | "delete" | "export" |
            "import" | "revisions" | "changes" | "types" | "operations");
        use clap::{CommandFactory, FromArgMatches};
        let root = Cli::command();
        let mut package = clap::Command::new("bdp core")
            .subcommand_required(true)
            .arg_required_else_help(true)
            .args(root.get_arguments().cloned())
            .subcommands(root.get_subcommands()
                .filter(|c| member(c.get_name())).cloned())
            .about("On current HTTP scopes, explicit Core operations require a verified installed member.")
            .after_help("Types, Operations, Revisions and Changes use dedicated GETs. Omit core for the ordinary intrinsic forms.");
        if matches!(words.as_slice(), [flag] if matches!(flag.as_str(), "--help" | "-h" | "help")) {
            print_help_text(&package.render_long_help().to_string())?;
            return Ok(None);
        }
        if matches!(words.first().map(String::as_str), Some("types" | "operations")) {
            let mut parsed = client(raw)?;
            if let Some(cli) = &mut parsed { cli.package_index = true; }
            return Ok(parsed);
        }
        if !words.first().is_some_and(|word| member(word)) {
            return parsed(package.try_get_matches_from(raw).and_then(|mut m| Cli::from_arg_matches_mut(&mut m)));
        }
    }
    // Explicit root help must work even when the remembered service is down.
    // Bare bdp and reflected help still show the live catalog.
    if let [flag] = words.as_slice() {
        match flag.as_str() {
            "help" | "-h" | "--help" => {
                let installed = match resolve_target(&scope).ok().flatten().and_then(|t|discovery::remote_url(&t)){
                    Some(base)=>reflection::root(&base).await.unwrap_or_default(),
                    None=>String::new(),
                };
                print_help_text(&format!("{}\n{installed}", include_str!("help.txt")))?;
                return Ok(None);
            }
            "-V" | "--version" => {
                print_help_text(concat!("bdp ", env!("CARGO_PKG_VERSION")))?;
                return Ok(None);
            }
            _ => {}
        }
    }
    // This is a client namespace only. Its children use the connected scope's
    // current reflection and never fall back to a similarly named built-in.
    let reflected = words.first().is_some_and(|w| w == "reflected");
    let surface = reflected || words.first().is_some_and(|w| w == "asdesired");
    if surface {
        words.remove(0);
    }
    let evidence=attribution.evidence(matches!(words.first().map(String::as_str),Some("create"|"update"|"delete")))?;
    let metadata = supplied.unwrap_or_default();
    let ordinary = !surface && matches!(words.first().map(String::as_str), Some("show" | "list" | "create" | "update" | "delete" | "export" | "import"));
    let journal = !surface && matches!(words.first().map(String::as_str), Some("revisions" | "changes"));
    if surface && !metadata.is_empty() {
        return Err(Refusal("projected route cannot carry request metadata".into()).into());
    }
    let Some(target) = resolve_target(&scope)? else {
        if !surface && words.is_empty() {
            return client(raw);
        }
        if ordinary && current::offline_help(&words,core.is_some())? { return Ok(None); }
        anyhow::bail!(NEED_TARGET);
    };
    if journal {
        if let Some(base) = discovery::remote_url(&target) {
            if current::history::run(&base, &words, output.as_deref(), principal.is_some() || attribution.explicit(), &metadata, core.is_some()).await? {
                return Ok(None);
            }
        }
        if words[0] == "changes" && metadata.is_empty() { return client(raw); }
    }
    if ordinary {
        if let Some(base) = discovery::remote_url(&target) {
            if current::run(&base, &words, output.as_deref(), evidence.as_deref(), principal.is_some(), &metadata, core.is_some()).await? {
                return Ok(None);
            }
        }
    }
    if !ordinary && !journal && !surface && core.is_none() {
        if let Some(base)=discovery::remote_url(&target) {
            if reflection::run(&base,&words,output.as_deref(),&attribution,principal.is_some(),&metadata).await? {return Ok(None);}
        }
    }
    if attribution.explicit() {return Err(Refusal("caller evidence requires a current POST Call".into()).into());}
    if !metadata.is_empty() { return Err(Refusal("legacy route cannot carry request metadata".into()).into()); }
    if core.is_some() { return client(raw); }
    if surface && !target.starts_with("remote:") {
        let namespace = if reflected { "reflected" } else { "asdesired" };
        return Err(Refusal(format!("{namespace} requires an HTTP scope with reflection")).into());
    }
    if !target.starts_with("remote:") {
        return client(raw);
    }
    let root = words.is_empty() || matches!(words.as_slice(), [w] if matches!(w.as_str(), "help" | "-h" | "--help"));
    let mode = <OutputMode as clap::ValueEnum>::from_str(output.as_deref().unwrap_or("markdown"), false)
        .map_err(|_| bdp_cli::project::Refusal("--output-format expects markdown, json, jsonl, page or sse where supported".into()))?;
    if matches!(mode, OutputMode::Page | OutputMode::Sse) { return Err(Refusal("format unavailable for legacy output".into()).into()); }
    let Backend::Remote(mut remote) = open_store(&target).await? else { unreachable!() };
    // Reflection can itself settle before the catalog parses the JSON flag.
    let discovery_mode = if output.is_none() && words.iter().take_while(|w| *w != "--").any(|w| w == "--json") {
        OutputMode::Json
    } else { mode };
    let installed = remote.installed_members().await.map_err(be)?;
    // Frozen Call requires a key. Set 1 leaves it optional, and an
    // unsupported key must be refused even for a single safe read.
    let legacy_keys = installed.as_ref().is_none_or(|rows| {
        rows.as_array().into_iter().flatten().any(|m| {
            let a = &m["body"]["packageAuthority"];
            a["id"] == "https://pkg.gastownhall.dev/core" &&
                a["rev"] == "71e0cc743517af5233f83bbafad309e82c92ad11"
        })
    });
    let members = if let Some(rows) = installed { rows } else {
        let Some(members) = invoke(discovery_mode, None, &remote, bdp_protocol::reflect::REFLECT_OP, Default::default(), None, true).await? else {
        return Ok(None);
        };
        members
    };
    if !surface && words == ["reflect"] {
        print_read(&members, mode)?;
        return Ok(None);
    }
    let catalog = Catalog::from_members(&members)?
        .with_default_type(std::env::var("BDP_DEFAULT_TYPE").ok())
        .for_execution();
    // Import and export are facade operations when advertised. The direct
    // variants remain reachable through core even when the facade owns them.
    if !surface && matches!(words.first().map(String::as_str), Some("import" | "export")) && !catalog.has_command(&words[0]) {
        return client(raw);
    }
    let help = words.iter().take_while(|w| *w != "--").position(|w| w == "-h" || w == "--help");
    if surface {
        let topic = if words.first().is_some_and(|w| w == "help") {
            Some(&words[1..help.unwrap_or(words.len())])
        } else if root {
            Some(&words[..0])
        } else {
            help.map(|i| &words[..i])
        };
        if let Some(topic) = topic {
            let text = if reflected { catalog.surface_help_for(topic, "bdp reflected")? } else { catalog.surface_help(topic)? };
            print_help_text(&text)?;
            return Ok(None);
        }
    }
    if root {
        println!("Usage: bdp [-R NAME|URI] <command> [arguments]\n\nReflected operations");
        for (name, path) in catalog.listing() {
            let summary = catalog.summary(path);
            println!("  {name:22} {path:30} {summary}");
        }
        let types: Vec<_> = members.as_array().into_iter().flatten()
            .filter(|m| m["type"].as_str().is_some_and(bdp_cli::project::is_bead_type))
            .filter_map(|m| m["body"]["memberName"].as_str())
            .collect();
        if !types.is_empty() {
            println!("\nReflected BeadTypes");
            for name in types {
                println!("  {name}");
            }
        }
        println!("\nClient commands\n  reflected <command>    Browse the reflected command tree (bdp reflected --help)\n  asdesired <command>    Browse the reflected command tree (bdp asdesired --help)\n  connect  serve  scope  call  changes  service  capabilities  types  operations\n  core <command>         Installed Core on current scopes (bdp core --help)\n\nUse bdp <command> --help for flags.");
    } else if words[0] == "help" {
        println!("{}", catalog.help(&words[1..])?);
    } else if let Some(i) = help {
        println!("{}", catalog.help(&words[..i])?);
    } else {
        let call = catalog.parse(&words)?;
        if call.json_output && output.is_some() && mode != OutputMode::Json {
            return Err(Refusal("--json conflicts with the selected --output-format".into()).into());
        }
        let mode = if call.json_output || (call.long_output && output.is_none()) { OutputMode::Json } else { mode };
        // Parse before sending the query. Only the installed parameters go on the wire.
        #[cfg(bdp_lumen)]
        let eval = call.eval.as_deref().map(lumen_parse::parse_expression).transpose()
            .map_err(|e| Refusal(format!("--eval at byte {}: {}", e.at, e.msg)))?;
        let selected = (output.is_some() || call.json_output).then(|| mode.format()).transpose()?;
        if let Some(format) = selected {
            remote.set_output_format(format);
        }
        let mut arguments = call.arguments;
        let member = members.as_array().into_iter().flatten()
            .find(|m| m["id"]["id"] == call.address);
        // Direct endpoints use the same declared reference rules as named remotes.
        if let Some(m) = member {
            remotes::qualify(m, &mut arguments)?;
        }
        let core_show = member.is_some_and(|m| {
            let body = &m["body"];
            body["memberName"] == "show"
                && body["packageAuthority"]["scope"] == "uri"
                && body["packageAuthority"]["id"] == "https://pkg.gastownhall.dev/core"
        });
        if core_show {
            if arguments
                .keys()
                .any(|k| !matches!(k.as_str(), "target" | "select"))
                || principal.is_some()
            {
                return Err(Refusal("Core show accepts only target and select".into()).into());
            }
            let target = arguments.get("target").context("missing target")?;
            let target = serde_json::from_value(target.clone())
                .map_err(|_| Refusal("expected a resource reference".into()))?;
            if mode == OutputMode::Markdown {
                print_text_read(remote.show_text(target, arguments.get("select")).await.map_err(be)?)?;
                return Ok(None);
            }
            if mode == OutputMode::Jsonl {
                return Err(Refusal("JSONL requires a collection".into()).into());
            }
            let value = remote
                .show_document(target, arguments.get("select"))
                .await
                .map_err(be)?;
            print_read(&value, mode)?;
        } else if mode == OutputMode::Jsonl && !member.is_some_and(|m| m["body"]["safe"] == true)
        {
            return Err(Refusal("unsupported output mode for this operation".into()).into());
        } else if let Some(value) = invoke(
            mode,
            selected,
            &remote,
            &call.address,
            arguments,
            principal.as_deref(),
            legacy_keys,
        )
        .await?
        {
            if let Some(m) = member {
                check_success(&m["body"]["signature"]["success"], &value)?;
            }
            #[cfg(bdp_lumen)]
            if let Some(expr) = eval {
                if !value.is_array() {
                    anyhow::bail!("--eval requires an array from Stdlib query");
                }
                let mut bindings = serde_json::Map::new();
                bindings.insert("rows".into(), value);
                let result = lumen_eval::evaluate(&expr, &bindings)
                    .map_err(|e| Refusal(format!("--eval: {}", e.detail())))?;
                print_read(&result, mode)?;
                return Ok(None);
            }
            print_read(&value, mode)?;
        }

    }
    if root || words[0] == "help" || help.is_some() {
        println!("\nGlobal options\n  -R, --remote NAME|URI\n  --principal <ID>       Acting principal for a projected call\n  --output-format <markdown|json|jsonl>  (default markdown)");
    }
    Ok(None)
}

// Help contains service-provided documentation. Keep control sequences out of
// terminals and allow large help pages to be piped through an early reader.
fn print_help_text(text: &str) -> Result<()> {
    use std::io::{ErrorKind, Write};
    let text = text.replace(|c: char| c.is_control() && c != '\n', " ");
    match writeln!(std::io::stdout().lock(), "{}", text.trim_end()) {
        Err(e) if e.kind() == ErrorKind::BrokenPipe => Ok(()),
        result => Ok(result?),
    }
}

/// Only success projects to a value. None means cancellation was already
/// rendered and dispatch must stop, including during the initial reflection.
async fn invoke(mode: OutputMode, selected: Option<bdp_protocol::client::OutputFormat>, scope: &bdp_protocol::RemoteScope, op: &str, arguments: serde_json::Map<String, Value>, principal: Option<&str>, legacy_keys: bool) -> Result<Option<Value>> {
    let mut req = json!({"arguments":arguments});
    if let Some(format) = selected {
        req["metadata"] = json!({"outputMode":format.name()});
    }
    if legacy_keys { req["idempotencyKey"] = new_idempotency_key().into(); }
    if let Some(id) = principal {
        req["provenance"] = json!({"principals": [{"id": id}]});
    }
    let request = p::Request(p::RawJson(Bytes::from(serde_json::to_vec(&req)?)));
    let mut document = None;
    let result = scope.call_with_body(&rid_of(op, None), request, &mut document).await;
    // Keep one complete document on stdout, separate from human diagnostics.
    // Rendering the typed outcome again would lose reasons and unknown arms.
    let outcome = match result {
        Ok(res) if res.not_implemented => {
            if let Some(body) = document { print_read(&body, mode)?; }
            return unimpl("call").map(|_| None);
        }
        Ok(res) => res.value.context("scope returned no call reply")?.outcome,
        Err(e) => {
            let legacy = op == bdp_protocol::reflect::REFLECT_OP && document.as_ref().is_some_and(|body|
                body["code"] == "malformed-request" && body["detail"].as_str().is_some_and(|d|
                    d.contains("arguments") && (d.contains("[]struct") || d.contains("array"))));
            if let Some(body) = document { print_read(&body, mode)?; }
            if legacy {
                return Err(be(e).context("Legacy reflection expects array arguments. Use bdp core list for primitive inventory or connect to a server with named Calls"));
            }
            return Err(be(e));
        }
    };
    let mut body = document.context("scope returned no call document")?;
    if !matches!(outcome, p::Outcome::Ok(_)) { print_read(&body, mode)?; }
    match outcome {
        p::Outcome::Ok(_) => Ok(Some(body["outcome"]["value"].take())),
        p::Outcome::Canceled => Ok(None),
        p::Outcome::Refused(_) => std::process::exit(4),
        p::Outcome::Fault(p::BdpError::Upstream { status: 405, code: "capability-not-supported", .. }) =>
            unimpl("call").map(|_| None),
        p::Outcome::Fault(e) => Err(be(e)),
    }
}

// Shallow checks only. Resolve known external references offline. A server
// supplying a schema URL must never cause another network request.
// Regenerate with scripts/result-shapes.py BDP_REPO > crates/bdp-cli/src/result-shapes.json
fn check_success(ty: &Value, result: &Value) -> Result<()> {
    if ty["kind"] != "json-type" || ty["jsonSchema"]["kind"] != "inline" {
        return Ok(());
    }
    let Some(schema) = ty["jsonSchema"]["text"].as_str()
        .and_then(|text| serde_json::from_str::<Value>(text).ok()) else { return Ok(()) };
    let known: Value = serde_json::from_str(include_str!("result-shapes.json"))?;
    let shape = match schema["$ref"].as_str().and_then(|s| s.split_once("#/$defs/")) {
        Some((id, name)) if id == known["id"] => &known["definitions"][name],
        Some(("", name)) => &schema["$defs"][name],
        _ => &schema,
    };
    let valid = match shape["type"].as_str() {
        Some("object") => result.is_object() && shape["required"].as_array().into_iter()
            .flatten().filter_map(Value::as_str).all(|key| result.get(key).is_some()),
        Some("array") => result.is_array(),
        Some("boolean") => result.is_boolean(),
        Some("string") => result.is_string(),
        Some("integer") => result.as_f64().is_some_and(|n| n.fract() == 0.0),
        Some("number") => result.is_number(),
        Some("null") => result.is_null(),
        _ => true,
    };
    anyhow::ensure!(valid, "success value contradicts the reflected result schema");
    Ok(())
}

#[cfg(test)]
mod success_tests {
    use super::*;

    #[test]
    fn cited_and_inline_result_checks_are_type_directed() {
        let ty = |schema: Value| json!({"kind":"json-type","jsonSchema":{"kind":"inline","text":schema.to_string()}});
        let cited = ty(json!({"$ref":"https://github.com/gastownhall/bdp/specs/generated/schema/proposed.schema.json#/$defs/ShowResult"}));
        assert!(check_success(&cited, &json!(false)).is_err());
        assert!(check_success(&cited, &json!({"found":[]})).is_err());
        assert!(check_success(&cited, &json!({"found":[],"missing":[]})).is_ok());
        assert!(check_success(&ty(json!({"type":"boolean"})), &json!(false)).is_ok());
        assert!(check_success(&ty(json!({"$ref":"https://other.invalid/#/$defs/ShowResult"})), &json!(false)).is_ok());
    }
}

mod reflection;

mod personal;
pub(super) use personal::core_show;
