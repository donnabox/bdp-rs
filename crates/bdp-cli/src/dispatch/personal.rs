use super::*;
async fn parse(mut raw: Vec<std::ffi::OsString>) -> Result<Option<Cli>> {
    let mut named = None;
    let mut scope = None;
    let mut store = None;
    let mut output = None;
    let mut principal = None;
    let mut words = Vec::new();
    let mut args = raw.iter().enumerate().skip(1);
    while let Some((_, arg)) = args.next() {
        let s = arg.to_str().context("command arguments must be UTF-8")?;
        if s == "--" {
            words.push(s.to_owned());
            for (_, rest) in args {
                words.push(
                    rest.to_str()
                        .context("operation arguments must be UTF-8")?
                        .to_owned(),
                );
            }
            break;
        }
        let (key, inline) = s.split_once('=').map_or((s, None), |(k, v)| (k, Some(v)));
        if matches!(
            key,
            "--remote" | "-R" | "--scope" | "--store" | "--output-format" | "--principal"
        ) {
            let value = inline
                .or_else(|| args.next()?.1.to_str().filter(|v| !v.starts_with('-')))
                .filter(|s| !s.is_empty())
                .ok_or_else(|| Refusal(format!("{key} needs a value")))?;
            let slot = match key {
                "-R" | "--remote" => &mut named,
                "--scope" => &mut scope,
                "--store" => &mut store,
                "--principal" => &mut principal,
                _ => &mut output,
            };
            if slot.replace(value.to_owned()).is_some() {
                return Err(Refusal(format!("duplicate {key}")).into());
            }
            continue;
        }
        if words.is_empty() && matches!(s, "connect" | "disconnect" | "serve") {
            return client(raw);
        }
        words.push(s.to_owned());
    }
    let requested_mode = || {
        <OutputMode as clap::ValueEnum>::from_str(output.as_deref().unwrap_or("markdown"), false)
            .map_err(|_| Refusal("expected markdown, json or jsonl".into()))
    };
    if words.first().is_some_and(|s| s == "remote") {
        if named.is_some() || scope.is_some() || store.is_some() {
            return Err(Refusal("conflicting remote selectors".into()).into());
        }
        if remotes::management(&words) {
            if principal.is_some() {
                return Err(Refusal("unsupported remote management flag".into()).into());
            }
            remotes::manage(words, requested_mode()?).await?;
            return Ok(None);
        }
        words.remove(0);
        named = Some(words.remove(0));
    }
    if named.is_some() {
        if scope.is_some() || store.is_some() {
            return Err(Refusal("conflicting remote selectors".into()).into());
        }
        if words.is_empty()
            || matches!(words.as_slice(),[w] if matches!(w.as_str(),"help"|"-h"|"--help"))
        {
            words = vec!["reflected".into(), "--help".into()];
        }
    }
    // Explicit root help must work even when the remembered service is down.
    // Bare bdp and reflected help still show the live catalog.
    if let [flag] = words.as_slice() {
        match flag.as_str() {
            "help" | "-h" | "--help" => {
                print_help_text(include_str!("../help.txt"))?;
                return Ok(None);
            }
            "-V" | "--version" => {
                print_help_text(concat!("bdp ", env!("CARGO_PKG_VERSION")))?;
                return Ok(None);
            }
            _ => {}
        }
    }
    if words
        .iter()
        .any(|w| w.starts_with("//") || w.starts_with("--target=//"))
        && (words.first().is_some_and(|w| w == "show") || words.get(2).is_some_and(|w| w == "show"))
    {
        if principal.is_some() {
            return Err(Refusal("qualified show does not accept principal".into()).into());
        }
        if remotes::mixed(&words, &scope, &store, named.as_deref(), requested_mode()?).await? {
            return Ok(None);
        }
    }
    let explicit = scope.is_some() || store.is_some();
    if matches!(words.as_slice(), [core, verb, ..] if core=="core" && matches!(verb.as_str(),"update"|"delete"|"show"))
        && words.iter().any(|w| w.starts_with("//"))
    {
        let mut argv = vec!["bdp core".into()];
        if let Some(mode) = &output {
            argv.push(format!("--output-format={mode}").into());
        }
        argv.extend(words[1..].iter().map(std::ffi::OsString::from));
        let Some(mut cli) = client(argv)? else {
            return Ok(None);
        };
        let (id, pin) = match &mut cli.cmd {
            Cmd::Show {
                reference,
                revision,
                ..
            } => (reference, Some(revision)),
            Cmd::Update { id, .. } | Cmd::Delete { id, .. } => (id, None),
            _ => unreachable!(),
        };
        if id.starts_with("//") {
            let (alias, r) = remotes::reference(id)?;
            if principal.is_some() || explicit || named.is_some() && named.as_deref() != alias {
                return Err(Refusal("conflicting qualified target".into()).into());
            }
            match pin {
                Some(revision) if revision.is_none() => *revision = r.rev,
                _ if id.contains('@') => {
                    return Err(Refusal("unsupported target revision".into()).into());
                }
                _ => {}
            }
            (cli.scope, cli.login) = remotes::Registry::load()?.select(alias).await?;
            *id = r.id;
            return Ok(Some(cli));
        }
    }
    if matches!(
        words.first().map(String::as_str),
        Some("connect" | "disconnect" | "serve")
    ) || words.first().is_some_and(|w| w == "core")
        && words
            .get(1)
            .is_some_and(|w| matches!(w.as_str(), "serve" | "connect" | "disconnect" | "call"))
    {
        return Err(Refusal("invalid remote command".into()).into());
    }
    let route = write_target(&words)?;
    if let Some((_, raw)) = &route {
        let (alias, _) = remotes::reference(raw)?;
        if explicit || named.is_some() && named.as_deref() != alias || raw.contains('@') {
            return Err(
                Refusal("conflicting qualified write or unsupported revision".into()).into(),
            );
        }
        named = alias.map(str::to_owned);
    }

    let mut login = None;
    if scope.is_none()
        && store.is_none()
        && (named.is_some() || (!remotes::ambient_off() && connection_path().is_ok()))
    {
        let (selected, binding, current) = remotes::Registry::load()?
            .dispatch_target(named.as_deref())
            .await?;
        if current {
            if binding.is_some() || route.is_some() {
                return Err(Refusal(
                    "current transport does not support this personal binding".into(),
                )
                .into());
            }
            let mut argv = vec![
                raw[0].clone(),
                format!("--scope={}", selected.context("missing current URL")?).into(),
            ];
            if let Some(mode) = output {
                argv.push(format!("--output-format={mode}").into());
            }
            if let Some(id) = principal {
                argv.push(format!("--principal={id}").into());
            }
            argv.extend(words.into_iter().map(std::ffi::OsString::from));
            hints::start(argv).await?;
            return Ok(None);
        }
        scope = selected;
        login = binding;
    }

    // Rebuild direct primitive argv with the resolved destination, keeping literal operands.
    let direct = words.first().is_some_and(|s| {
        matches!(
            s.as_str(),
            "core"
                | "service"
                | "types"
                | "operations"
                | "capabilities"
                | "call"
                | "scope"
                | "changes"
        )
    });
    if direct || matches!(words.first().map(String::as_str), Some("import" | "export")) {
        raw.truncate(1);
        for (key, v) in [
            ("--scope", &scope),
            ("--store", &store),
            ("--output-format", &output),
        ] {
            if let Some(value) = v {
                raw.push(format!("{key}={value}").into());
            }
        }
        if words[0] == "core" {
            words.remove(0);
            raw[0] = "bdp core".into();
        }
        let mut direct_words = words.clone();
        if let Some(id) = &principal {
            if direct_words.first().is_none_or(|w| w != "call") {
                return Err(Refusal("--principal requires a Call".into()).into());
            }
            direct_words.insert(1, format!("--principal={id}"));
        }
        raw.extend(direct_words.into_iter().map(std::ffi::OsString::from));
        if direct {
            let mut parsed = client(raw)?;
            if let Some(c) = &mut parsed {
                c.login = login;
            }
            return Ok(parsed);
        }
    }
    // This is a client namespace only. Its children use the connected scope's
    // current reflection and never fall back to a similarly named built-in.
    let reflected = words.first().is_some_and(|w| w == "reflected");
    let surface = reflected || words.first().is_some_and(|w| w == "asdesired");
    if surface {
        words.remove(0);
    }
    let destination = Destination::resolve(&scope, &store)?;
    if surface && !destination.target.starts_with("remote:") {
        let namespace = if reflected { "reflected" } else { "asdesired" };
        return Err(Refusal(format!(
            "{namespace} requires an HTTP scope with reflection"
        ))
        .into());
    }
    if !destination.target.starts_with("remote:") {
        let mut parsed = client(raw)?;
        if let Some(c) = &mut parsed {
            c.scope = scope;
        }
        return Ok(parsed);
    }
    let root = words.is_empty()
        || matches!(words.as_slice(), [w] if matches!(w.as_str(), "help" | "-h" | "--help"));
    if !surface
        && root
        && scope.is_none()
        && store.is_none()
        && read_connection()?.is_none()
        && std::env::var("BDP_SCOPE")
            .unwrap_or_default()
            .trim()
            .is_empty()
    {
        return client(raw);
    }
    let mode =
        <OutputMode as clap::ValueEnum>::from_str(output.as_deref().unwrap_or("markdown"), false)
            .map_err(|_| {
            bdp_cli::project::Refusal("--output-format expects markdown, json or jsonl".into())
        })?;
    let Backend::Remote(mut remote) = destination.open(login.as_ref()).await? else {
        unreachable!()
    };
    let invocation = Invocation {
        raw,
        words,
        principal,
        mode,
        route,
        explicit_output: output.is_some(),
        target: destination.target,
        root,
        reflected,
        surface,
        child: destination.provider.is_some() || login.is_some(),
    };
    let result = project(&mut remote, invocation).await;
    finish_remote(remote, result).await
}

// Only Core target slots select a service. Confirm the interpretation against
// the installed signature before dispatch, even if a service shadows the verb.
fn write_target(words: &[String]) -> Result<Option<(String, String)>> {
    let (verb, args) = match words {
        [surface, core, v, args @ ..]
            if matches!(surface.as_str(), "asdesired" | "reflected") && core == "core" =>
        {
            (v, args)
        }
        [v, args @ ..] => (v, args),
        _ => return Ok(None),
    };
    if !matches!(verb.as_str(), "update" | "delete")
        || !args
            .iter()
            .any(|s| s.starts_with("//") || s.starts_with("--target=//"))
    {
        return Ok(None);
    }
    let mut tokens = args.iter();
    let mut targets = Vec::new();
    while let Some(word) = tokens.next() {
        match word.as_str() {
            "--" => {
                targets.extend(tokens.map(String::as_str));
                break;
            }
            "--json" | "--upsert" | "--cascade" | "--dry-run" => {}
            "--target" => targets.push(
                tokens
                    .next()
                    .ok_or_else(|| Refusal("missing target".into()))?
                    .as_str(),
            ),
            w if w.starts_with("--target=") => targets.push(&w[9..]),
            w if w.starts_with("--") && w.contains('=') => {}
            w if w.starts_with("--") => {
                tokens.next();
            }
            w => targets.push(w),
        }
    }
    if !targets.iter().any(|t| t.starts_with("//")) {
        return Ok(None);
    }
    if targets.len() != 1 {
        return Err(Refusal("expected one qualified write target".into()).into());
    }
    Ok(Some((verb.clone(), targets[0].to_owned())))
}

struct Invocation {
    route: Option<(String, String)>,
    raw: Vec<std::ffi::OsString>,
    words: Vec<String>,
    principal: Option<String>,
    mode: OutputMode,
    explicit_output: bool,
    target: String,
    root: bool,
    reflected: bool,
    surface: bool,
    child: bool,
}

async fn project(
    remote: &mut bdp_protocol::RemoteScope,
    invocation: Invocation,
) -> Result<Option<Cli>> {
    let Invocation {
        raw,
        words,
        principal,
        mode,
        route,
        explicit_output,
        target,
        root,
        reflected,
        surface,
        child,
    } = invocation;
    // Reflection can itself settle before the catalog parses the JSON flag.
    let discovery_mode = if !explicit_output
        && words
            .iter()
            .take_while(|w| *w != "--")
            .any(|w| w == "--json")
    {
        OutputMode::Json
    } else {
        mode
    };
    let installed = remote.installed_members().await.map_err(be)?;
    // Frozen Call requires a key. Set 1 leaves it optional, and an
    // unsupported key must be refused even for a single safe read.
    let legacy_keys = installed.as_ref().is_none_or(|rows| {
        rows.as_array().into_iter().flatten().any(|m| {
            let a = &m["body"]["packageAuthority"];
            a["id"] == "https://pkg.gastownhall.dev/core"
                && a["rev"] == "71e0cc743517af5233f83bbafad309e82c92ad11"
        })
    });
    let members = if let Some(rows) = installed {
        rows
    } else {
        let Some(members) = invoke(
            discovery_mode,
            None,
            remote,
            bdp_protocol::reflect::REFLECT_OP,
            Default::default(),
            None,
            true,
        )
        .await?
        else {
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
    if !surface
        && matches!(words.first().map(String::as_str), Some("import" | "export"))
        && !catalog.has_command(&words[0])
    {
        // Direct import/export must continue on the already activated child.
        if child {
            if let Some(cli) = client(raw)? {
                run_cmd(
                    remote,
                    cli.cmd,
                    &target,
                    cli.output_mode,
                    !remote.accepts_unkeyed_calls(),
                )
                .await?;
            }
            return Ok(None);
        }
        return client(raw);
    }
    let help = words
        .iter()
        .take_while(|w| *w != "--")
        .position(|w| w == "-h" || w == "--help");
    if surface {
        let topic = if words.first().is_some_and(|w| w == "help") {
            Some(&words[1..help.unwrap_or(words.len())])
        } else if root {
            Some(&words[..0])
        } else {
            help.map(|i| &words[..i])
        };
        if let Some(topic) = topic {
            let text = if reflected {
                catalog.surface_help_for(topic, "bdp reflected")?
            } else {
                catalog.surface_help(topic)?
            };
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
        let types: Vec<_> = members
            .as_array()
            .into_iter()
            .flatten()
            .filter(|m| {
                m["type"]
                    .as_str()
                    .is_some_and(bdp_cli::project::is_bead_type)
            })
            .filter_map(|m| m["body"]["memberName"].as_str())
            .collect();
        if !types.is_empty() {
            println!("\nReflected BeadTypes");
            for name in types {
                println!("  {name}");
            }
        }
        println!(
            "\nClient commands\n  reflected <command>    Browse the reflected command tree (bdp reflected --help)\n  asdesired <command>    Browse the reflected command tree (bdp asdesired --help)\n  connect  disconnect  serve  scope  call  changes  service  capabilities  types  operations\n  core <command>         Direct primitives (bdp core --help)\n\nUse bdp <command> --help for flags."
        );
    } else if words[0] == "help" {
        println!("{}", catalog.help(&words[1..])?);
    } else if let Some(i) = help {
        println!("{}", catalog.help(&words[..i])?);
    } else {
        let call = catalog.parse(&words)?;
        if call.json_output && explicit_output && mode != OutputMode::Json {
            return Err(
                Refusal("--json conflicts with the selected --output-format".into()).into(),
            );
        }
        let mode = if call.json_output || (call.long_output && !explicit_output) {
            OutputMode::Json
        } else {
            mode
        };
        // Parse before sending the query. Only the installed parameters go on the wire.
        #[cfg(bdp_lumen)]
        let eval = call
            .eval
            .as_deref()
            .map(lumen_parse::parse_expression)
            .transpose()
            .map_err(|e| Refusal(format!("--eval at byte {}: {}", e.at, e.msg)))?;
        let selected = (explicit_output || call.json_output)
            .then(|| mode.format())
            .transpose()?;
        if let Some(format) = selected {
            remote.set_output_format(format);
        }
        let mut arguments = call.arguments;
        let member = members
            .as_array()
            .into_iter()
            .flatten()
            .find(|m| m["id"]["id"] == call.address);
        if let Some((verb, raw)) = route {
            if !member.is_some_and(|m| core_member(m, &verb))
                || arguments.get("target") != Some(&json!({"id":raw}))
            {
                return Err(
                    Refusal("qualified target does not match Core operation".into()).into(),
                );
            }
            arguments.insert(
                "target".into(),
                json!({"id":remotes::reference(&raw)?.1.id}),
            );
        } else if member.is_some_and(|m| core_member(m, "delete") || core_member(m, "update"))
            && arguments.get("target").is_some_and(|t| {
                t["id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("//") || id.contains('@'))
            })
        {
            return Err(Refusal("unsupported Core write target".into()).into());
        }
        if let Some(m) = member {
            remotes::qualify(m, &mut arguments)?;
        }

        let core_show = member.is_some_and(core_show);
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
                print_text_read(
                    remote
                        .show_text(target, arguments.get("select"))
                        .await
                        .map_err(be)?,
                )?;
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
        } else if mode == OutputMode::Jsonl && !member.is_some_and(|m| m["body"]["safe"] == true) {
            return Err(Refusal("unsupported output mode for this operation".into()).into());
        } else if let Some(value) = invoke(
            mode,
            selected,
            remote,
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
        println!(
            "\nGlobal options\n  -R, --remote NAME|URI\n  --principal <ID>       Acting principal for a projected call\n  --output-format <markdown|json|jsonl>  (default markdown)"
        );
    }
    Ok(None)
}

// Help contains service-provided documentation. Keep control sequences out of
// terminals and allow large help pages to be piped through an early reader.
pub(crate) fn core_show(m: &Value) -> bool {
    core_member(m, "show")
}

fn core_member(m: &Value, verb: &str) -> bool {
    let body = &m["body"];
    body["memberName"] == verb
        && body["packageAuthority"]["scope"] == "uri"
        && body["packageAuthority"]["id"] == "https://pkg.gastownhall.dev/core"
}
// Resolve personal destinations before service-specific flag discovery. Keep the
// existing verified HTTP path for anonymous URLs, including explicit -R URLs.
pub(super) async fn start(mut raw: Vec<std::ffi::OsString>) -> Result<()> {
    let mut selector = None;
    let mut legacy = false;
    let mut private = false;
    let mut command = None;
    let mut qualified = false;
    let mut idx = 1;
    while idx < raw.len() {
        let text = raw[idx].to_str().context("expected UTF-8 arguments")?;
        if text == "--" {
            qualified |= raw[idx + 1..]
                .iter()
                .any(|v| v.to_str().is_some_and(|v| v.starts_with("//")));
            break;
        }
        let (key, inline) = text
            .split_once('=')
            .map_or((text, None), |(k, v)| (k, Some(v)));
        if matches!(
            key,
            "--remote"
                | "-R"
                | "--scope"
                | "--store"
                | "--output-format"
                | "--request-metadata"
                | "--principal"
                | "--actor"
                | "--actor-id"
                | "--provenance"
        ) {
            let start = idx;
            let value = if let Some(v) = inline {
                v
            } else {
                idx += 1;
                raw.get(idx)
                    .and_then(|v| v.to_str())
                    .filter(|v| !v.starts_with('-'))
                    .ok_or_else(|| Refusal(format!("{key} requires a value")))?
            };
            if matches!(key, "-R" | "--remote") {
                if value.is_empty() || selector.replace((start, idx, value.to_string())).is_some() {
                    return Err(Refusal("expected one remote".into()).into());
                }
            }
            if matches!(key, "--scope" | "--store") {
                legacy = true;
                private |= key == "--scope" && transport(value);
            }
        } else {
            if command.is_none() && !key.starts_with('-') {
                command = Some(key);
            }
            qualified |= text.starts_with("//") || text.starts_with("--target=//");
        }
        idx += 1;
    }
    if selector.is_some() && legacy {
        return Err(Refusal("use -R or --remote without --store or --scope".into()).into());
    }
    if command == Some("serve")
        && raw
            .iter()
            .take_while(|v| *v != "--")
            .any(|v| v == "--help" || v == "-h")
        || matches!(raw.get(1..),Some([a,b]) if a=="help" && b=="serve")
    {
        use clap::CommandFactory;
        let root = Cli::command();
        let mut serve = root
            .find_subcommand("serve")
            .unwrap()
            .clone()
            .bin_name("bdp serve")
            .arg(
                root.get_arguments()
                    .find(|a| a.get_id() == "store")
                    .unwrap()
                    .clone(),
            );
        serve.print_long_help()?;
        println!();
        return Ok(());
    }
    if matches!(command, Some("serve" | "connect" | "disconnect")) {
        if selector.is_some() {
            return Err(Refusal("unexpected remote selector".into()).into());
        }
        return run(raw).await;
    }
    let namespace = command == Some("remote");
    let explicit = selector.is_some() || legacy || namespace;
    // Only selectors within one family can override each other. Check this
    // before reading the registry, starting a private child or probing a URL.
    let ambient = !explicit && !qualified && !remotes::ambient_off() && command.is_some();
    let old_env = std::env::var_os("BDP_SCOPE")
        .is_some_and(|s| s.to_str().is_none_or(|v| !v.trim().is_empty()));
    let new_env =
        !remotes::ambient_off() && std::env::var_os("BDP_REMOTE").is_some_and(|s| !s.is_empty());
    if (old_env && selector.is_some()) || (new_env && legacy) || (ambient && old_env && new_env) {
        return Err(Refusal(
            "cannot mix --scope or BDP_SCOPE with -R, --remote or BDP_REMOTE".into(),
        )
        .into());
    }
    let has_url_login = |value: &str| -> Result<bool> {
        if remotes::ambient_off() || !value.starts_with("http") {
            return Ok(false);
        }
        if let Ok(file) = connection_path() {
            if file.with_file_name("remotes.json").try_exists()? {
                return Ok(remotes::Registry::load()?.has_login(value));
            }
        }
        Ok(false)
    };
    let mut personal = namespace || private || qualified;
    if ambient {
        let env = std::env::var_os("BDP_REMOTE")
            .unwrap_or_default()
            .into_string()
            .map_err(|_| Refusal("invalid BDP_REMOTE".into()))?;
        if !env.is_empty() {
            if transport(&env) {
                return Err(Refusal("private transport requires explicit selection".into()).into());
            }
            if endpoint(&env) && !has_url_login(&env)? {
                raw.insert(1, format!("--scope={env}").into());
            } else {
                personal = true;
            }
        } else if !old_env {
            if let Ok(p) = connection_path() {
                if p.with_file_name("remotes.json").try_exists()? {
                    personal = remotes::Registry::load()?.selected()?;
                }
            }
        }
    }
    if let Some((first, last, value)) = selector {
        if !namespace
            && !qualified
            && (endpoint(&value) || transport(&value))
            && !has_url_login(&value)?
        {
            private = transport(&value);
            personal = private;
            raw.splice(first..=last, [format!("--scope={value}").into()]);
        } else {
            personal = true;
        }
    }
    if !personal {
        return hints::start(raw).await;
    }
    if let Some(mut cli) = parse(raw).await? {
        cli.personal = true;
        return run_parsed(cli).await;
    }
    Ok(())
}

fn endpoint(value: &str) -> bool {
    ["http://", "https://", "rust:"]
        .iter()
        .any(|s| value.starts_with(s))
}
fn transport(value: &str) -> bool {
    ["pipe:", "stdio:", "uds:", "usp:"]
        .iter()
        .any(|s| value.starts_with(s))
}
