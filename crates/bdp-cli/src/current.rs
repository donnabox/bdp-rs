//! Ordinary commands after verifying the selected HTTP service.
mod collection;
mod sheet;
pub(super) use sheet::emit_show;
mod edits;
mod filter;
mod list_flags;
pub(super) use collection::emit_list;
pub(super) mod history;
use super::{write_bytes, Faulted, Result};
use bdp_cli::project::Refusal;
use bdp_protocol::{
    rc811::{operator::Route, transfer::Backup, upload::Upload, Answer},
    route::rc8::name_segment,
};
use clap::Parser;
use std::io::{stdout, IsTerminal};

#[derive(Parser)]
#[command(name = "bdp")]
enum Command {
    /// Write a current backup to stdout as JSON Lines.
    Export {
        #[arg(long, num_args=0..=1, require_equals=true, default_missing_value="true")]
        /// Only --history=false is supported here.
        history: Option<bool>,
        /// Data-only backups are partial transfers requiring matching installed packages.
        /// Omit or set false for a whole backup. Incompatible with --history=true.
        #[arg(long, num_args=0..=1, require_equals=true, default_missing_value="true")]
        data_only: Option<bool>,
    },
    /// Submit a whole or data-only current file unchanged. Data-only files require
    /// matching packages. Ad hoc types keep their names subject to destination admission.
    Import {
        /// Read stdin when omitted or set to -.
        #[arg(long, default_value = "-")]
        file: std::path::PathBuf,
        #[arg(long, value_parser=["fail", "skip", "replace"])]
        conflict: Option<String>,
        #[arg(long, num_args=0..=1, require_equals=true, default_missing_value="true")]
        dry_run: Option<bool>,
    },
    /// Read one or more local IDs, optionally pinned as id@revision.
    Show {
        #[arg(required_unless_present = "target", conflicts_with = "target")]
        ids: Vec<String>,
        #[arg(long)]
        target: Option<String>,
        #[command(flatten)]
        projection: Projection,
    },
    /// Create through the verified installed Core operation.
    Create(edits::Create),
    /// Apply independent body and metadata edits in one installed Call.
    Update(edits::Update),
    /// Preview retirement through installed Core. Only --dry-run=false commits.
    Delete {
        #[command(flatten)]
        guard: Guard,
        #[arg(long)]
        /// Commit with the actual preview token unchanged on the same scope and target.
        /// It guards affected incarnations. Keep --if-revision and cascade consent separate.
        /// After a 412, preview and review the deletion again.
        if_affected: Option<String>,
        #[arg(long, num_args=0..=1, require_equals=true, default_missing_value="true")]
        cascade: Option<bool>,
        #[arg(long, num_args=0..=1, require_equals=true, default_missing_value="true")]
        dry_run: Option<bool>,
    },
    /// Read the ordinary population, using installed Core List when visible.
    List {
        #[command(flatten)]
        projection: Projection,
        #[arg(long)]
        include_system: bool,
        /// Request ascending local ID order within this result window.
        #[arg(long, conflicts_with = "sort")]
        scan: bool,
        /// Exclude IDs at or below this decoded local ID.
        #[arg(long, requires = "scan")]
        after_id: Option<String>,
        /// Match this type and its refinements.
        #[arg(long="type")]
        type_name:Option<String>,
        /// Restrict the match to the exact type.
        #[arg(long)]
        exact_type:Option<String>,
        /// Qualify the type with its package authority.
        #[arg(long)]
        authority:Option<String>,
        /// Match rows with PATH OP JSON. Repeat to require every condition.
        #[arg(long = "where", value_name = "TEST")]
        predicates: Vec<String>,
        /// Ordered CSV keys, each a body-relative field[:desc] or a JSON SortKey.
        #[arg(long)]
        sort: Vec<String>,
        #[arg(long)]
        limit: Option<u64>,
    },
}

#[derive(clap::Args)]
struct Guard {
    #[arg(required_unless_present = "target", conflicts_with = "target")]
    id: Option<String>,
    #[arg(long)]
    target: Option<String>,
    #[arg(long)]
    if_revision: Option<String>,
    /// Supply the complete Core Filter as JSON.
    #[arg(long)]
    precondition: Option<String>,
}

impl Guard {
    fn fields(self) -> Result<Vec<String>> {
        let (id, pin) = reference(
            self.id
                .or(self.target)
                .ok_or_else(|| Refusal("missing target".into()))?,
        )?;
        if pin.is_some() || self.if_revision.as_deref() == Some("") {
            return Err(
                Refusal("use an unpinned target and a nonempty --if-revision".into()).into(),
            );
        }
        let mut fields = vec![format!(r#""target":{}"#, serde_json::json!({"id":id}))];
        if let Some(rev) = self.if_revision {
            fields.push(format!(r#""ifRevision":{}"#, serde_json::to_string(&rev)?));
        }
        if let Some(raw) = self.precondition {
            serde_json::from_str::<&serde_json::value::RawValue>(&raw)
                .map_err(|_| Refusal("invalid precondition".into()))?;
            fields.push(format!(r#""precondition":{raw}"#));
        }
        Ok(fields)
    }
}

#[derive(clap::Args)]
struct Projection {
    /// Include this JSON Pointer from the envelope (repeatable).
    #[arg(long)]
    include: Vec<String>,
    /// Omit this JSON Pointer after inclusion (repeatable).
    #[arg(long)]
    omit: Vec<String>,
    /// Expand one direct reference property (repeatable).
    #[arg(long)]
    expand: Vec<String>,
}

impl Projection {
    fn parse(self) -> Result<Option<serde_json::Value>> {
        use bdp_protocol::rc811::{binding::Failure, selector::Selector};
        let raw = {
            let mut fields = serde_json::Map::new();
            for (key, values) in [
                ("include", self.include),
                ("omit", self.omit),
                ("expand", self.expand),
            ] {
                if !values.is_empty() {
                    fields.insert(key.into(), values.into());
                }
            }
            if fields.is_empty() {
                return Ok(None);
            }
            serde_json::Value::Object(fields).to_string()
        };
        // Unsupported is the local provider's expansion restriction. The
        // selected remote binding has its own independent expansion offer.
        match Selector::parse(&raw) {
            Ok(_) | Err(Failure::Unsupported) => Ok(Some(serde_json::from_str(&raw)?)),
            _ => Err(Refusal("invalid read selector".into()).into()),
        }
    }
}

fn reference(s: String) -> Result<(String, Option<String>)> {
    let (id, rev) = s
        .split_once('@')
        .map_or((s.as_str(), None), |(id, rev)| (id, Some(rev)));
    if !id.split('/').all(name_segment) || rev == Some("") {
        return Err(Refusal("expected a local ID or ID@revision".into()).into());
    }
    Ok((id.into(), rev.map(str::to_owned)))
}

pub(super) fn emit(answer: Answer, markdown: bool) -> Result<()> {
    let status = answer.terminal_fault.unwrap_or(answer.status);
    if markdown && status == 200 && stdout().is_terminal() {
        super::print_text_read(bdp_protocol::client::TextRead::Markdown(String::from_utf8(
            answer.bytes,
        )?))?;
    } else {
        write_bytes(&answer.bytes)?;
        // Empty, completed finite item streams contain no record separator.
        if !answer.bytes.is_empty()
            && (!markdown || status != 200)
            && !answer.bytes.ends_with(b"\n")
        {
            write_bytes(b"\n")?;
        }
    }
    if status != 200 {
        return Err(Faulted {
            status,
            message: format!("read failed with status {status}"),
        }
        .into());
    }
    Ok(())
}

fn help_notes(name: &str, core: bool, selected: Option<&bdp_protocol::rc811::operator::Selected>) {
    if let Some(about) = selected.and_then(|s| s.installed_about()) {
        println!("\n{about}");
    }
    let prefix = if core { "bdp core" } else { "bdp" };
    match name {
        "list" | "show" => {
            println!(
                "\nChoose fields with --include and --omit. Matching rows is a separate List operation.\nWhole resources are the default. On supported routes, repeat each flag for more fields.\nExpand authorized local references first, then include fields, then omit fields. The id and type remain.\n  {prefix} {name} --include /id\n  {prefix} {name} --expand owner --expand author --include /body/title --include /body/count --omit /body/count --omit /body/private"
            );
            if name == "list" {
                println!(
                    "\nMatch rows with --where. Join tests with lowercase 'and' or repeat --where. Every test must match before sorting and limits.\n  {prefix} list --where 'count = 43'\n  {prefix} list --where 'count >= 43 and metadata.team = \"export\"'\nInspect conditions and selector limits with bdp operations. Empty conditions disable predicates. Intrinsic List returns whole resources and supports direct scalar body equality only."
                );
                if let Some(route) = selected {
                    if route.installed_list() {
                        if !route.can_select_list() {
                            println!("Selection is unavailable on this installed List.");
                        }
                        if !route.comparisons() {
                            println!("--where is unavailable on this installed List.");
                        }
                    } else {
                        println!("This scope uses intrinsic List.");
                    }
                }
            }
        }
        "delete" => {
            println!(
                "\nPreview first. Nothing changes until you request --dry-run=false. Review all affected beads and give cascade consent separately."
            );
            match selected.map(|r| r.affected_guard()) {
                Some(false) => println!(
                    "This operation provides no token. --if-affected is unavailable and membership may change."
                ),
                Some(true) => println!("Use --if-affected with the token returned by the preview."),
                None => println!(
                    "Check the operation's ifAffected limit. Without support there is no token and membership may change."
                ),
            }
        }
        "export" => println!(
            "\nData-only export requires a matching service offer. Historical export is unavailable."
        ),
        _ => {}
    }
}

pub(super) fn offline_help(words: &[String], core: bool) -> Result<bool> {
    let [name, flag] = words else {
        return Ok(false);
    };
    if !matches!(flag.as_str(), "-h" | "--help") {
        return Ok(false);
    }
    let mut command = syntax();
    let Some(child) = command.find_subcommand_mut(name) else {
        return Ok(false);
    };
    child.print_long_help()?;
    help_notes(name, core, None);
    Ok(true)
}

/// Only a positively identified legacy root returns false.
pub(super) async fn run(
    base: &str,
    words: &[String],
    format: Option<&str>,
    principal: Option<&str>,
    legacy_principal: bool,
    metadata: &bdp_protocol::rc811::Metadata,
    core: bool,
) -> Result<bool> {
    let route = if core {
        Route::package(base, &words[0]).await
    } else {
        Route::resolve(base, &words[0]).await
    };
    let mut selected = match route.map_err(|e| {
        if core && e == "no visible Core member" {
            anyhow::Error::new(Refusal(e))
        } else {
            anyhow::Error::msg(e)
        }
    })? {
        Route::Legacy => return Ok(false),
        Route::Refused(a) => {
            emit(a, false)?;
            return Ok(true);
        }
        Route::Current(c) => c,
    };
    if legacy_principal {
        return Err(Refusal("use --actor-id instead of --principal".into()).into());
    }
    let (words,mut conditions)=list_flags::parse(words,&selected).await?;
    let cmd = match Command::try_parse_from(
        std::iter::once("bdp").chain(words.iter().map(String::as_str)),
    ) {
        Ok(c) => c,
        Err(e) if e.use_stderr() => return Err(Refusal(e.to_string()).into()),
        Err(e) => {
            e.print()?;
            help_notes(&words[0], core, Some(&selected));
            return Ok(true);
        }
    };
    if !matches!(cmd, Command::Show { .. }) {
        selected
            .caller(metadata, principal, None)
            .map_err(Refusal)?;
    }
    let supplied = format;
    let format = format.unwrap_or(
        if stdout().is_terminal()
            && (matches!(&cmd, Command::Show { .. }) || selected.installed_list())
        {
            "markdown"
        } else {
            "json"
        },
    );
    if matches!(cmd, Command::List { .. }) {
        if !matches!(format, "json" | "markdown" | "page" | "jsonl")
            && !(format == "sse" && selected.installed_list())
        {
            return Err(Refusal("invalid List output format".into()).into());
        }
    } else if !matches!(cmd, Command::Export { .. }) && !matches!(format, "json" | "markdown") {
        return Err(Refusal("expected json or markdown".into()).into());
    }
    let markdown = format == "markdown";
    match cmd {
        Command::Export { history, data_only } => {
            if data_only == Some(true) {
                if history == Some(true) {
                    return Err(
                        Refusal("--history and --data-only cannot both be true".into()).into(),
                    );
                }
                if !selected.data_only_offered() {
                    return Err(Refusal("data-only export unavailable".into()).into());
                }
            }
            if history == Some(true) || !matches!(supplied, None | Some("jsonl")) {
                return Err(Refusal("expected current JSONL export".into()).into());
            }
            let plan = Backup::Export {
                explicit: history.is_some(),
                data_only,
            };
            emit(
                selected.backup(plan).await.map_err(anyhow::Error::msg)?,
                false,
            )?;
            return Ok(true);
        }
        Command::Import {
            file,
            conflict,
            dry_run,
        } => {
            if format != "json" {
                return Err(Refusal("expected JSON import report".into()).into());
            }
            let bytes = if file.as_os_str() == "-" {
                use std::io::Read;
                let mut bytes = Vec::new();
                std::io::stdin().lock().read_to_end(&mut bytes)?;
                bytes
            } else {
                std::fs::read(file)?
            };
            let upload = Upload::new(bytes, conflict, dry_run).map_err(anyhow::Error::msg)?;
            if upload.data_only() && !selected.data_only_offered() {
                return Err(Refusal("data-only import unavailable".into()).into());
            }
            emit(
                selected
                    .backup(Backup::Import(upload))
                    .await
                    .map_err(anyhow::Error::msg)?,
                false,
            )?;
            return Ok(true);
        }
        Command::Show {
            ids,
            target,
            projection,
        } => {
            let select = projection.parse()?;
            selected
                .caller(metadata, principal, select.as_ref())
                .map_err(Refusal)?;
            if select
                .as_ref()
                .is_some_and(|s| s["expand"].as_array().is_some_and(|v| !v.is_empty()))
                && !selected.can_expand_show()
            {
                return Err(Refusal("Show expansion is not offered".into()).into());
            }
            let refs = ids
                .into_iter()
                .chain(target)
                .map(reference)
                .collect::<Result<Vec<_>>>()?;
            if !selected.supports_pins() && refs.iter().any(|(_, pin)| pin.is_some()) {
                anyhow::bail!("scope does not offer versioned reads");
            }
            let mut missing = None;
            for (id, pin) in refs {
                let a = selected
                    .show_selected(id, pin, markdown, select.as_ref())
                    .await
                    .map_err(anyhow::Error::msg)?;
                let miss = matches!(a.status, 404 | 410);
                if let Err(e) = emit_show(a, markdown) {
                    if !miss || !e.is::<Faulted>() {
                        return Err(e);
                    }
                    missing = Some(e);
                }
            }
            if let Some(e) = missing {
                return Err(e);
            }
        }
        Command::Update(input) => {
            let answer = selected
                .write(&input.arguments()?, format)
                .await
                .map_err(anyhow::Error::msg)?;
            emit(answer, markdown)?;
        }
        Command::Create(input) => {
            let answer = selected
                .write(&input.arguments()?, format)
                .await
                .map_err(anyhow::Error::msg)?;
            emit(answer, markdown)?;
        }
        Command::Delete {
            guard,
            if_affected,
            cascade,
            dry_run,
        } => {
            let mut fields = guard.fields()?;
            fields.push(format!(r#""dryRun":{}"#, dry_run.unwrap_or(true)));
            if let Some(value) = cascade {
                fields.push(format!(r#""cascade":{value}"#));
            }
            if let Some(token) = if_affected {
                if !selected.affected_guard() {
                    return Err(Refusal("--if-affected unavailable on this Delete".into()).into());
                }
                fields.push(format!(
                    r#""ifAffected":{}"#,
                    serde_json::to_string(&token)?
                ));
            }
            let raw = format!("{{{}}}", fields.join(","));
            let a = selected
                .write(&raw, format)
                .await
                .map_err(anyhow::Error::msg)?;
            emit(a, markdown)?;
        }
        Command::List {
            projection,
            include_system,
            sort,
            limit, scan, after_id, ..
        } => {
            let select = projection.parse()?;
            if scan && selected.installed_list() {
                selected.sort_by(vec![serde_json::json!({"field":["id","id"],"direction":"asc"})]).map_err(Refusal)?;
                if let Some(id) = &after_id {
                    if !id.split('/').all(bdp_protocol::route::rc8::name_segment) {
                        return Err(Refusal("invalid local ID".into()).into());
                    }
                    conditions.push(serde_json::json!({"kind":"compare","field":["id","id"],"op":"gt","value":id}));
                }
            }
            if !conditions.is_empty() {
                selected
                    .filter_by(conditions)
                    .map_err(Refusal)?;
            }
            if scan && !selected.installed_list() {
                selected.scan_by_id(after_id.as_deref()).map_err(Refusal)?;
            }
            if !sort.is_empty() {
                selected.sort_by(sort_keys(&sort)?).map_err(Refusal)?;
            }
            if select.is_some() && !selected.can_select_list() {
                return Err(Refusal("List selection unavailable".into()).into());
            }
            if !selected.installed_list()
                && stdout().is_terminal()
                && (supplied.is_none() || markdown)
            {
                let a = selected
                    .terminal_population(include_system, limit, markdown)
                    .await
                    .map_err(anyhow::Error::msg)?;
                if a.status != 200 {
                    emit(a, false)?;
                } else {
                    write_bytes(collection::table(std::str::from_utf8(&a.bytes)?)?.as_bytes())?;
                }
                return Ok(true);
            }
            let a = selected
                .list_selected(include_system, limit, format, select)
                .await
                .map_err(anyhow::Error::msg)?;
            emit_list(a, markdown)?;
        }
    }
    Ok(true)
}

fn sort_keys(flags: &[String]) -> Result<Vec<serde_json::Value>> {
    use bdp_cli::project::{csv_list, sort_key};
    let mut keys = Vec::new();
    for flag in flags {
        let fields = csv_list(flag).map_err(Refusal)?;
        if fields.is_empty() {
            return Err(Refusal("empty --sort".into()).into());
        }
        for field in fields {
            let raw = field.trim();
            if raw.starts_with('{') {
                keys.push(edits::parse(raw)?);
            } else {
                let path = raw.split(':').next().unwrap_or_default();
                if raw.contains(['{', '}', '[', ']'])
                    || raw.ends_with(':')
                    || path.split(['.', '/']).all(str::is_empty)
                {
                    return Err(Refusal("invalid --sort key".into()).into());
                }
                keys.push(sort_key(raw, "--sort")?);
            }
        }
    }
    Ok(keys)
}

#[test]
fn ordered_csv_sort_keys() {
    let exact = r#""{""field"":[""id"",""id""],""direction"":""asc""}""#;
    let expected = serde_json::json!([
        {"field":["body","title"],"direction":"desc"},
        {"field":["id","id"],"direction":"asc"}
    ]);
    for flags in [
        vec![format!("title:desc,{exact}")],
        vec!["title:desc".into(), exact.into()],
    ] {
        assert_eq!(
            serde_json::Value::Array(sort_keys(&flags).unwrap()),
            expected
        );
    }
    for bad in [
        "",
        " {bad",
        "[]",
        "field:",
        ":desc",
        r#""{""field"":[],""field"":[]}""#,
    ] {
        assert!(sort_keys(&[bad.into()]).is_err());
    }
}

pub(crate) fn syntax() -> clap::Command {
    <Command as clap::CommandFactory>::command()
}
