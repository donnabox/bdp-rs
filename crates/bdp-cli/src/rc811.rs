//! Explicit first-argument opt-in. Never consult or mutate the saved connection.
pub(super) mod local;
use super::{Faulted, Result};
use bdp_protocol::rc811::{self, Read};
use clap::{CommandFactory, Parser, Subcommand};
use rc811::{call::Catalog, transfer::Backup};

#[derive(Parser)]
#[command(
    name = "bdp --rc811",
    about = "Experimental RC8.1.1 anonymous scope access"
)]
struct Options {
    #[arg(long)]
    scope: String,
    /// Select an explicitly supported wire representation before dispatch.
    #[arg(long, global = true)]
    output_format: Option<String>,
    #[command(subcommand)]
    action: Action,
}
#[derive(Subcommand)]
enum Action {
    /// Address an exact ordinary Operation in the supplied installation.
    Call {
        path: String,
        #[command(flatten)]
        binding: Binding,
        #[arg(long)]
        arg: Vec<String>,
        #[arg(long)]
        arg_json: Vec<String>,
        #[arg(long)]
        get: bool,
    },
    /// Use an installed Core operation or its specialized backup route.
    Core {
        member: String,
        /// For invoke only, the actual local, unpinned target operation ID.
        target: Option<String>,
        #[command(flatten)]
        binding: Binding,
        #[arg(long)]
        arguments: Option<String>,
        /// Only for installed Export.
        #[arg(long,action=clap::ArgAction::Set)]
        history: Option<bool>,
        /// Only for installed Import. Omitting dry-run commits.
        #[arg(long)]
        file: Option<std::path::PathBuf>,
        #[arg(long, requires = "file")]
        conflict: Option<String>,
        #[arg(long, requires="file",action=clap::ArgAction::Set)]
        dry_run: Option<bool>,
        /// Use GET for round-trippable Show or List arguments only.
        #[arg(long)]
        get: bool,
    },
    /// Experimental loopback reads on a dedicated PG database, no legacy scopes.
    Serve {
        #[arg(long, default_value = "/")]
        mount: String,
        #[arg(long, default_value_t = 0)]
        port: u16,
        /// Enable the anonymous writable profile on a fresh dedicated database.
        #[arg(long, requires_all=["extension_sha256","allow_writes"])]
        installation: Option<std::path::PathBuf>,
        #[arg(long, requires = "installation")]
        extension_sha256: Option<String>,
        #[arg(long, requires = "installation")]
        allow_writes: bool,
        /// First opening only. Never adopt or replace a prior workspace.
        #[arg(long, requires = "installation")]
        initialize: bool,
        /// Require a separately pinned graph catalog. Read-only by default.
        #[arg(long, requires = "installation")]
        graph_catalog_sha256: Option<String>,
        /// Enable installed Calls on the separately verified graph workspace.
        #[arg(long, requires = "graph_catalog_sha256")]
        graph_writes: bool,
        /// Dedicated disposable store only. Expose complete invocation
        /// outcomes to every local reader. Requires a fresh installation.
        #[arg(long, requires = "graph_writes")]
        trace_calls: bool,
        /// Local test receipts for a dedicated installed listener. New file
        /// in a trusted absolute owner-only directory. Unix only.
        #[arg(long, requires="installation", conflicts_with_all=["initialize","graph_catalog_sha256"])]
        export_evidence: Option<std::path::PathBuf>,
    },
    /// Submit one current file to an atomic destination. Omitted dry-run commits.
    Import {
        #[arg(long)]
        file: std::path::PathBuf,
        #[arg(long)]
        conflict: Option<String>,
        #[arg(long,action=clap::ArgAction::Set)]
        dry_run: Option<bool>,
    },
    /// Export a complete current JSON Lines backup.
    Export {
        #[arg(long,action=clap::ArgAction::Set)]
        history: Option<bool>,
    },
    /// Catch up from a scope-local checkpoint as finite JSON Lines.
    Changes {
        /// Follow verified SSE events until interrupted or the requested limit.
        #[arg(long)]
        follow: bool,
        #[arg(long)]
        epoch: Option<String>,
        #[arg(long)]
        after: Option<u64>,
        #[arg(long)]
        limit: Option<std::num::NonZeroU64>,
    },
    Scope,
    Types,
    Operations,
    /// Read the complete retained history including tombstones.
    Revisions {
        id: String,
    },
    Show {
        id: String,
    },
    List {
        #[arg(long)]
        include_system: bool,
        #[arg(long)]
        limit: Option<u64>,
        #[arg(long)]
        page_size: Option<std::num::NonZeroU32>,
    },
    /// Resume an intrinsic List using its exact next URL.
    Page {
        next: String,
    },
}

#[derive(clap::Args)]
struct Binding {
    #[arg(long, requires = "extension_sha256", conflicts_with = "core_map")]
    installation: Option<std::path::PathBuf>,
    #[arg(long, requires = "installation")]
    extension_sha256: Option<String>,
    /// Independently approved, scope-specific installation manifest.
    #[arg(long, requires = "core_map_sha256")]
    core_map: Option<std::path::PathBuf>,
    #[arg(long, requires = "core_map")]
    core_map_sha256: Option<String>,
}

impl Binding {
    fn plan(
        self,
        scope: &str,
        operand: String,
        literal: bool,
        raw: &str,
        get: bool,
    ) -> Result<rc811::call::Plan> {
        use rc811::call::Plan;
        let plan = match self.load(scope)? {
            Catalog::Operator(map) => Plan::scoped(*map, &operand, literal, raw, get),
            Catalog::Fixed(catalog) if literal => Plan::addressed(*catalog, operand, raw, get),
            Catalog::Fixed(catalog) => Plan::new(*catalog, &operand, raw, get),
        };
        Ok(plan.unwrap_or_else(|e| usage(e)))
    }

    fn load(self, scope: &str) -> Result<Catalog> {
        use rc811::operator::Operator;
        use std::io::Read as _;
        if let Some(path) = self.core_map {
            if !path.symlink_metadata()?.is_file() {
                anyhow::bail!("expected regular operator file");
            }
            let mut bytes = Vec::new();
            std::fs::File::open(path)?
                .take(4 * 1024 * 1024 + 1)
                .read_to_end(&mut bytes)?;
            let pin = self
                .core_map_sha256
                .unwrap_or_else(|| usage("missing operator digest".into()));
            let map = Operator::load(scope, &bytes, &pin).unwrap_or_else(|e| usage(e));
            Ok(Catalog::Operator(Box::new(map)))
        } else {
            let path = self
                .installation
                .unwrap_or_else(|| usage("expected installation or core map".into()));
            let pin = self
                .extension_sha256
                .unwrap_or_else(|| usage("missing extension digest".into()));
            let catalog = bdp_cli::workspace::open::documents(&path, &pin)?;
            Ok(Catalog::Fixed(Box::new(catalog)))
        }
    }
}

fn upload(
    file: std::path::PathBuf,
    conflict: Option<String>,
    dry_run: Option<bool>,
) -> rc811::upload::Upload {
    std::fs::read(file)
        .map_err(|e| e.to_string())
        .and_then(|data| rc811::upload::Upload::new(data, conflict, dry_run))
        .unwrap_or_else(|reason| usage(reason))
}

fn usage(reason: String) -> ! {
    let _ = Options::command()
        .error(clap::error::ErrorKind::InvalidValue, reason)
        .print();
    std::process::exit(1)
}

fn arguments(text: &[String], json: &[String]) -> Result<String, String> {
    let mut fields = Vec::new();
    for (inputs, typed) in [(text, false), (json, true)] {
        for input in inputs {
            let (name, value) = input.split_once('=').ok_or("expected name=value")?;
            let raw = if typed {
                serde_json::from_str::<&serde_json::value::RawValue>(value)
                    .map_err(|_| "invalid --arg-json")?
                    .get()
                    .to_owned()
            } else {
                serde_json::Value::from(value).to_string()
            };
            fields.push(format!("{}:{raw}", serde_json::Value::from(name)));
        }
    }
    // Plan checks duplicate keys recursively before any JSON conversion.
    Ok(format!("{{{}}}", fields.join(",")))
}

pub async fn run() -> Result<()> {
    let argv: Vec<_> = std::env::args_os().skip(1).collect();
    // clap propagates a global value from a subcommand to its parent,
    // overwriting a previous occurrence on the other side of the path.
    if argv
        .iter()
        .skip(1)
        .take_while(|a| *a != "--")
        .filter(|a| {
            *a == "--output-format" || a.as_encoded_bytes().starts_with(b"--output-format=")
        })
        .count()
        > 1
    {
        usage("duplicate --output-format".into())
    }
    let args = Options::try_parse_from(argv).unwrap_or_else(|e| {
        let _ = e.print();
        std::process::exit(if e.use_stderr() { 1 } else { 0 });
    });
    let markdown = args.output_format.as_deref() == Some("markdown");
    if let Some(requested) = &args.output_format {
        let available = match &args.action {
            Action::Show { .. } | Action::List { .. } | Action::Page { .. } if markdown => {
                "markdown"
            }
            Action::Core { member, .. } if member == "export" => "jsonl",
            Action::Core { member, .. } if member == "import" => "json",
            Action::Call { .. } | Action::Core { .. } => requested,
            Action::Serve { .. } => usage("output format is for client commands".into()),
            Action::Changes { follow: true, .. } => "sse",
            Action::Changes { .. } if requested == "sse" => "sse",
            Action::Changes { .. } | Action::Export { .. } => "jsonl",
            Action::List {
                page_size: Some(_), ..
            }
            | Action::Page { .. } => "page",
            _ => "json",
        };
        if requested != available {
            usage(format!("this mode requires --output-format {available}"))
        }
    }
    let read = match args.action {
        Action::Call {
            path,
            binding,
            arg,
            arg_json,
            get,
        } => {
            let raw = arguments(&arg, &arg_json).unwrap_or_else(|e| usage(e));
            let plan = binding.plan(&args.scope, path, true, &raw, get)?;
            Read::Installed(Box::new(plan))
        }
        Action::Core {
            member,
            target,
            binding,
            arguments,
            history,
            file,
            conflict,
            dry_run,
            get,
        } => match member.as_str() {
            "invoke" if target.is_none() => usage("missing Invoke target".into()),
            name if name != "invoke" && target.is_some() => usage("unexpected target".into()),
            "export" | "import" => {
                if get || arguments.is_some() {
                    usage("use backup flags instead of Call options".into());
                }
                let plan = match (member.as_str(), history, file) {
                    ("export", None | Some(false), None) => Backup::Export {
                        explicit: history.is_some(),
                    },
                    ("import", None, Some(path)) => Backup::Import(upload(path, conflict, dry_run)),
                    _ => usage("expected current export or import --file".into()),
                };
                Read::Backup(binding.load(&args.scope)?, plan)
            }
            _ => {
                if file.is_some() || history.is_some() {
                    usage("unexpected backup options".into());
                }
                let plan = binding.plan(
                    &args.scope,
                    target.unwrap_or_else(|| member.clone()),
                    member == "invoke",
                    arguments.as_deref().unwrap_or("{}"),
                    get,
                )?;
                Read::Installed(Box::new(plan))
            }
        },
        Action::Serve {
            mount,
            port,
            installation,
            extension_sha256,
            initialize,
            graph_catalog_sha256,
            graph_writes,
            trace_calls,
            export_evidence,
            allow_writes: _,
        } => {
            let catalog = installation
                .zip(extension_sha256)
                .map(|(dir, digest)| {
                    bdp_cli::workspace::open::checked_documents(
                        &dir,
                        &digest,
                        graph_catalog_sha256.as_deref(),
                    )
                })
                .transpose()?;
            return local::serve(
                &args.scope,
                &mount,
                port,
                catalog,
                initialize,
                graph_writes,
                trace_calls,
                export_evidence,
            )
            .await;
        }
        Action::Import {
            file,
            conflict,
            dry_run,
        } => Read::Import(upload(file, conflict, dry_run)),
        Action::Export { history } => Read::Export { history },
        Action::Changes {
            follow,
            epoch,
            after,
            limit,
        } => {
            let checkpoint = rc811::changes::Checkpoint {
                epoch,
                after,
                limit,
            };
            if !checkpoint.valid() {
                Options::command()
                    .error(
                        clap::error::ErrorKind::InvalidValue,
                        "expected an epoch with a positive position",
                    )
                    .print()?;
                std::process::exit(1)
            }
            if follow || args.output_format.as_deref() == Some("sse") {
                Read::Follow(checkpoint, |frame| {
                    use std::io::Write;
                    let mut out = std::io::stdout().lock();
                    out.write_all(frame)?;
                    out.flush()
                })
            } else {
                Read::Changes(checkpoint)
            }
        }
        Action::Scope => Read::Scope,
        Action::Types => Read::Types,
        Action::Operations => Read::Operations,
        Action::Revisions { id } => Read::Revisions(id),
        Action::Show { id } => {
            let (id, revision) = id
                .split_once('@')
                .map_or((id.as_str(), None), |(a, b)| (a, Some(b)));
            if !id.split('/').all(bdp_protocol::route::rc8::name_segment) || revision == Some("") {
                Options::command()
                    .error(
                        clap::error::ErrorKind::InvalidValue,
                        "expected ID or ID@revision",
                    )
                    .print()?;
                std::process::exit(1)
            }
            Read::Show {
                id: id.to_owned(),
                revision: revision.map(str::to_owned),
            }
        }
        Action::List {
            include_system,
            limit,
            page_size,
        } => Read::List {
            include_system,
            limit,
            page_size,
        },
        Action::Page { next } => Read::ListPage(next),
    };
    let (read, presentation) = match read {
        Read::Installed(plan) => {
            let requested = args.output_format.as_deref().unwrap_or("json");
            let plan = plan.output(requested).unwrap_or_else(|e| usage(e));
            (Read::Installed(Box::new(plan)), requested != "json")
        }
        other => (other, false),
    };
    let scope = args.scope;
    let lines = matches!(
        read,
        Read::Changes(_)
            | Read::Follow(..)
            | Read::Export { .. }
            | Read::Backup(_, Backup::Export { .. })
    );
    let answer = if markdown && !presentation {
        rc811::read_markdown(&scope, read).await
    } else {
        rc811::read(&scope, read).await
    }
    .map_err(anyhow::Error::msg)?;
    if (lines || markdown || presentation) && answer.status == 200 {
        use std::io::Write;
        std::io::stdout().lock().write_all(&answer.bytes)?;
        if let Some(status) = answer.terminal_fault {
            return Err(Faulted {
                status,
                message: format!("terminal Call fault ({status})"),
            }
            .into());
        }
        return Ok(());
    }
    let text = String::from_utf8(answer.bytes)?;
    println!("{text}");
    if answer.status != 200 {
        return Err(Faulted {
            status: answer.status,
            message: format!("HTTP {}", answer.status),
        }
        .into());
    }
    Ok(())
}
