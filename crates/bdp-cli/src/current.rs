//! Ordinary commands after verifying the selected HTTP service.
mod collection;
mod sheet;
pub(super) use sheet::emit_show;
mod edits;
pub(super) use collection::emit_list;
pub(super) mod history;
use super::{Faulted, Result, write_bytes};
use bdp_cli::project::Refusal;
use bdp_protocol::{
    rc811::{Answer, operator::Route, transfer::Backup, upload::Upload},
    route::rc8::name_segment,
};
use clap::Parser;
use std::io::{IsTerminal, stdout};

#[derive(Parser)]
#[command(name = "bdp")]
enum Command {
    /// Write the current backup to stdout as JSON Lines.
    Export {
        #[arg(long, num_args=0..=1, require_equals=true, default_missing_value="true")]
        history: Option<bool>,
    },
    /// Submit one complete current backup, preserving its original bytes.
    Import {
        #[arg(long)]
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
    /// A complete Core selector including explicit empty arrays.
    #[arg(long,conflicts_with_all=["include","omit","expand"])]
    select: Option<String>,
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
        let raw = match self.select {
            Some(raw) => raw,
            None => {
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
            }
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

/// Only a positively identified legacy root returns false.
pub(super) async fn run(
    base: &str,
    words: &[String],
    format: Option<&str>,
    principal: Option<&str>,
    metadata: &bdp_protocol::rc811::Metadata,
    core: bool,
) -> Result<bool> {
    let route = if core {
        Route::package(base, &words[0]).await
    } else {
        Route::resolve(base, &words[0]).await
    };
    let mut selected = match route.map_err(anyhow::Error::msg)? {
        Route::Legacy => return Ok(false),
        Route::Refused(a) => {
            emit(a, false)?;
            return Ok(true);
        }
        Route::Current(c) => c,
    };
    let cmd = match Command::try_parse_from(
        std::iter::once("bdp").chain(words.iter().map(String::as_str)),
    ) {
        Ok(c) => c,
        Err(e) if e.use_stderr() => return Err(Refusal(e.to_string()).into()),
        Err(e) => {
            e.print()?;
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
        Command::Export { history } => {
            if history == Some(true) || !matches!(supplied, None | Some("jsonl")) {
                return Err(Refusal("expected current JSONL export".into()).into());
            }
            let plan = Backup::Export {
                explicit: history.is_some(),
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
            limit,
        } => {
            let select = projection.parse()?;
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
