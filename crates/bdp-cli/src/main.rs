//! Connected HTTP scopes project operation commands from reflection.
//! `bdp core` and in-process stores use the direct primitive interface.

mod discovery;
mod current;
mod terminal;
#[cfg(unix)]
mod pg_service;
mod dispatch;
mod hints;
mod rc811;
mod exit;
mod arguments;
mod attribution;
use exit::{Faulted, exit_status_for};
mod authn;
mod credential_file;
mod remote_discovery;

mod destination;
mod remotes;
use destination::Destination;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use bytes::Bytes;
use clap::{Parser, Subcommand};

use bdp_primitives as p;
use bdp_primitives::BdpScope;
use bdp_protocol::wire;

// ---- CLI ------------------------------------------------------------------------

#[derive(Parser)]
#[command(name = "bdp", about = "Connect to a BDP scope or run direct primitives")]
struct Cli {
    #[command(flatten)]
    attribution: attribution::Attribution,
    #[arg(skip)]
    package_index: bool,
    #[arg(skip)]
    login: Option<authn::Binding>,
    #[arg(skip)]
    personal: bool,
    #[arg(long, global = true, hide = true)]
    scope: Option<String>,
    /// Local backend (inmem:, fs:<path>, git:<repo>, issues:<dir> or pg[:<connection>]).
    #[arg(long, global = true)]
    store: Option<String>,
    /// Markdown is the default. JSONL is for collections.
    #[arg(long = "output-format", global = true, value_enum)]
    output_mode: Option<OutputMode>,
    /// Request metadata object for the addressed read.
    #[arg(long, global = true, value_name = "JSON")]
    request_metadata: Option<bdp_protocol::rc811::Metadata>,
    #[command(subcommand)]
    cmd: Cmd,
}



// ---- the remembered connection --------------------------------------------------
//
// WHAT IS CACHED IS THE ADDRESS, NOT THE ADVERTISEMENT, and that is deliberate.
// `/sys/capabilities` is "LIVE, per-deployment" (core.lumen:1655) and a client "reads it once and
// relies on it" (:1669) — once per SESSION, against the deployment as it is now. Caching the
// capability document across invocations would mean acting on an advertisement the service may have
// changed, which is the one piece of state a BDP client must never stale-read: it decides whether a
// guard is honoured, whether refs come back pinned, and whether a retired id answers 410 or 404.
// So `connect` stores a target and every later command re-discovers. One extra round trip per
// command, and no chance of enforcing yesterday's capabilities.

/// Where the remembered connection lives. `BDP_HOME` overrides it (tests set it; so can a user who
/// wants a per-project connection), then `XDG_CONFIG_HOME`, then `~/.config/bdp`.
fn connection_path() -> Result<PathBuf> {
    let dir = if let Ok(h) = std::env::var("BDP_HOME") {
        PathBuf::from(h)
    } else if let Ok(x) = std::env::var("XDG_CONFIG_HOME") {
        PathBuf::from(x).join("bdp")
    } else {
        PathBuf::from(std::env::var("HOME").context("neither BDP_HOME, XDG_CONFIG_HOME nor HOME is set, so there is nowhere to remember a connection")?)
            .join(".config")
            .join("bdp")
    };
    Ok(dir.join("connection.json"))
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Connection {
    /// A `--store` spelling, so one resolver serves both this and the flag.
    store: String,
    #[serde(rename = "connectedAt")]
    connected_at: String,
}

fn read_connection() -> Result<Option<Connection>> {
    let path = connection_path()?;
    // Only absence permits the default. A corrupt or inaccessible target must
    // never redirect a command (including a write) to another service.
    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).context("checking saved connection"),
        Ok(_) => {}
    }
    let bytes = std::fs::read(&path).context("reading saved connection")?;
    let saved: Connection = serde_json::from_slice(&bytes).context("invalid saved connection")?;
    anyhow::ensure!(!saved.store.trim().is_empty(), "empty saved target");
    Ok(Some(saved))
}

/// Preserve explicit backend and environment precedence. Absence is local.
fn resolve_target(scope_flag: &Option<String>, store_flag: &Option<String>) -> Result<Option<String>> {
    if let Some(s) = store_flag {
        return Ok(Some(s.clone()));
    }
    if let Some(s) = scope_flag {
        return Ok(Some(store_spelling(s)));
    }
    if let Ok(s) = std::env::var("BDP_SCOPE") {
        if !s.trim().is_empty() {
            return Ok(Some(store_spelling(s.trim())));
        }
    }
    Ok(read_connection()?.map(|c| c.store))
}

const NEED_TARGET: &str = "No saved scope. Run bdp connect <url> first.";

/// Normalize what a person types into a `--store` spelling.
///
/// A bare `https://…` or `host:port` means a remote scope — `bdp connect https://x` should not
/// require the user to know the `remote:` prefix, which is an internal spelling of this CLI.
fn store_spelling(target: &str) -> String {
    let looks_remote = target.starts_with("http://") || target.starts_with("https://");
    let already_prefixed =
        ["inmem:", "fs:", "pg:", "remote:", "rust:"].iter().any(|p| target.starts_with(p));
    if already_prefixed {
        target.to_string()
    } else if looks_remote {
        format!("remote:{target}")
    } else {
        // A bare host:port is the other thing a person reasonably types.
        format!("remote:{target}")
    }
}

async fn run_connect(mode: OutputMode, url: Option<String>, clear: bool) -> Result<()> {
    let path = connection_path()?;
    if clear {
        match std::fs::remove_file(&path) {
            Ok(()) => return print_value(mode, &"cleared saved scope"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return print_value(mode, &"no scope was remembered"),
            Err(e) => return Err(e).with_context(|| format!("removing {}", path.display())),
        }
    }
    if url.is_none() {
        match read_connection()? {
            Some(c) => {
                if let Some(host) = discovery::remote_url(&c.store) {
                    return print_value(mode, &host);
                }
                print_value(mode, &c.store)?;
            }
            None => return ok_null(),
        }
        return Ok(());
    }
    let target = url.expect("checked above");
    let store = store_spelling(&target);
    if let Some(pair) = discovery::current(&store, None, &Default::default(), false).await? {
        let doc: serde_json::Value = serde_json::from_slice(&pair)?;
        let caps = &doc["capabilities"];
        discovery::remember(&path, &store)?;
        return print_value(mode, &serde_json::json!({
            "store": store,
            "revisionModel": caps["scope"]["revisionModel"],
            "idModel": caps["scope"]["idModel"],
            "primitives": caps["intrinsics"].as_object().unwrap().len(),
        }));
    }
    // PROBE BEFORE REMEMBERING. `open_store` on a `remote:` runs discovery, so a typo, a dead host
    // or a URL that is not a BDP service fails right here with that error — rather than being
    // written down and failing identically on every command afterwards.
    let backend = open_store(&store)
        .await
        .with_context(|| format!("{target} does not answer as a BDP scope, so it was not remembered"))?;
    let (ops, scope) = match &backend {
        Backend::InMem(s) => (s.capabilities().len(), s.scope_capabilities()),
        Backend::Git(s) => (s.capabilities().len(), s.scope_capabilities()),
        Backend::Issues(s) => (s.capabilities().len(), s.scope_capabilities()),
        Backend::Fs(s) => (s.capabilities().len(), s.scope_capabilities()),
        Backend::Pg(s) => (s.capabilities().len(), s.scope_capabilities()),
        Backend::Remote(s) => (s.capabilities().len(), s.scope_capabilities()),
        Backend::V0(s) => (s.capabilities().len(), s.scope_capabilities()),
    };
    discovery::remember(&path, &store)?;
    // To stderr: stdout stays machine-readable for the JSON below.
    eprintln!("connected to {store} ({ops} primitives advertised); remembered in {}", path.display());
    print_value(mode, &serde_json::json!({
        "store": store,
        "revisionModel": format!("{:?}", scope.revision_model).to_lowercase(),
        "idModel": format!("{:?}", scope.id_model).to_lowercase(),
        "primitives": ops,
    }))
}

/// An RFC 3339 stamp for the connection record, from the `time` crate.
fn now_utc() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339).ok()
        .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_string())
}

/// The 0.2.3 write guards, shared by `put`, `patch` and `delete`. They are request-line
/// preconditions on the wire, and flags here, so the body stays exactly the payload either way.
#[derive(clap::Args, Clone, Debug, Default)]
struct GuardArgs {
    /// ifRevision → `If-Match`. Apply only if this is the current revision.
    #[arg(long)]
    if_revision: Option<String>,
    /// ifAbsent → `If-None-Match: *`. Apply only if nothing is there (`put` only).
    #[arg(long)]
    if_absent: bool,
    /// precondition → `?precondition=`. Apply only if the current resource satisfies this Filter
    /// (the same JSON a `--where` filter takes).
    #[arg(long)]
    precondition: Option<String>,
}

impl GuardArgs {
    fn to_guards(&self) -> Result<p::Guards> {
        Ok(p::Guards {
            if_present: false,
            if_revision: self.if_revision.clone().map(rev_of),
            if_absent: self.if_absent,
            precondition: match &self.precondition {
                Some(s) => Some(parse_filter(s).context("`--precondition`")?),
                None => None,
            },
            revive: false,
        })
    }
}

/// Client commands and direct primitives. Connect to an HTTP service for projected commands.
#[derive(Subcommand)]
enum Cmd {
    /// Read the public service descriptor.
    Service,
    /// Read the installed type index.
    Types,
    /// Read the installed operation index.
    Operations,
    /// Read the complete capabilities resource.
    Capabilities,
    /// Save a verified URL, display the saved target locally or clear it.
    #[command(override_usage = "bdp connect <URL>\n       bdp connect\n       bdp connect --clear")]
    Connect {
        /// Probe this service URL before saving it. Omit to print the saved target.
        #[arg(value_name = "URL")]
        uri: Option<String>,
        #[arg(long, requires="uri", value_parser=["auto","bdp","v0"])]
        protocol: Option<String>,
        /// Forget the saved target without contacting the service.
        #[arg(long, conflicts_with = "uri")]
        clear: bool,
    },
    /// Remove this directory's connection without signing out.
    Disconnect,
    /// Serve a local --store backend over HTTP or a private transport.
    /// Defaults to an isolated in-memory store (rust:inmem:). Ignores client destinations.
    Serve {
        /// Require a bearer from an owner-only file (at least 32 characters).
        #[arg(long)]
        bearer_file: Option<PathBuf>,
        /// Use stdin/stdout for one HTTP/2 session. Defaults to an in-memory store.
        #[arg(long, conflicts_with_all=["bind","base_url"])]
        stdio: bool,
        /// Use the installed Core profile for a local provider.
        #[arg(long)]
        rc51: bool,
        /// Use installed Core and Stdlib from the RC6 nine-operation engineering cut.
        #[arg(long, conflicts_with="rc51")]
        rc6: bool,
        /// Install the draft operation package in this server session.
        #[arg(long)]
        operations: bool,
        /// Opt into RC7 Markdown and machine format negotiation.
        #[arg(long, conflicts_with_all=["rc51","rc6"])]
        rc7: bool,
        /// Install local Memory and Issue presentation fixtures in a disposable memory store.
        #[arg(long, requires="rc7")]
        presentation_fixture: bool,
        /// TCP address (default 127.0.0.1:8080). pipe: children use their inherited socket.
        #[arg(long)]
        bind: Option<String>,
        /// The public base URL to advertise in self-links, `Location`, and the service descriptor.
        /// Defaults to `http://<bind>`; set it when the service sits behind TLS or a proxy and the
        /// URL clients use differs from the bind address.
        #[arg(long)]
        base_url: Option<String>,
    },
    /// get — read a resource (optionally a pinned `--revision`).
    Show {
        reference: String,
        #[arg(long)]
        revision: Option<String>,
        #[command(flatten)]
        read: ReadArgs,
    },
    /// list — current resources in the scope, optionally filtered.
    List {
        /// A Filter as JSON, e.g. `[{"kind":"is-type","type":{"type":"issue"},"match":"is-a"}]`.
        #[arg(long)]
        r#where: Option<String>,
        /// Cap the window. Spelled `-n` as well, matching `bd`'s `-n, --limit`.
        #[arg(long, short = 'n')]
        limit: Option<u32>,
        /// Resume AFTER this cursor (exclusive) — the `cursor` a previous page printed.
        ///
        /// `docs/cli-design/bdp-cli.md` §5: "`--limit <n>` caps the window, `--cursor <c>`
        /// resumes after it". This flag did not exist and `after` was hardcoded `None`, so a
        /// `--limit`ed walk could read page one and had no way to ask for page two — the stores
        /// have emitted a usable cursor since the `after` fix, and nothing on this side spent it.
        #[arg(long, alias = "after")]
        cursor: Option<String>,
        #[command(flatten)]
        read: ReadArgs,
    },
    /// create — admit a new resource (the store allocates the id when `--id` is omitted).
    Create {
        /// The type PATH, e.g. `issue/task` or `text/plain`.
        #[arg(long = "type")]
        type_: String,
        /// Who names the type — the package namespace, as a bare REF (`pkg/issue`), not JSON.
        /// Omitted ⇒ ad-hoc, or resolved by the store.
        ///
        /// KNOWN LIMIT: a bare ref cannot express an authority in a non-default scope or at a
        /// pinned revision, both of which the wire's `PackageRef` admits (`{id, scope?, rev?}`).
        /// Bare id is the right default — every other ref on this command line is bare — and a
        /// `scope/id` or pinned spelling extends it later without reopening the choice. Recorded
        /// because the gap is invisible from the flag itself.
        #[arg(long)]
        authority: Option<String>,
        #[arg(long)]
        id: Option<String>,
        /// §6's initializers — `--properties` (aka `--body`) / `--set-property`, and the
        /// `/metadata` mirror. The MUTATORS (`--replace-*`, `--unset-*`, `--patch-*`, `--patch`)
        /// presume existing state and are refused here.
        #[command(flatten)]
        mods: WriteMods,
    },
    /// put — full-state upsert at `<id>`.
    Put {
        id: String,
        #[arg(long = "type")]
        type_: String,
        #[arg(long)]
        authority: Option<String>,
        #[arg(long, default_value = "{}")]
        body: String,
        #[arg(long)]
        metadata: Option<String>,
        /// revive → `?revive=true`. Bring a deleted resource back.
        #[arg(long)]
        revive: bool,
        #[command(flatten)]
        guards: GuardArgs,
    },
    /// update — a ROOT-ADDRESSED JSON Patch over `/body`, `/metadata`, `/type`, `/authority`.
    ///
    /// Spelled `update` because §3 does: the CLI verb is `update`, the primitive it lowers to is
    /// `patch`. It was named after the primitive.
    Update {
        id: String,
        /// §6's full modifier set — the 5 over `/body`, the 5 over `/metadata`, and the raw
        /// `--patch` escape hatch.
        #[command(flatten)]
        mods: WriteMods,
        /// §6's value-level CAS guards, prepended as JSON-Patch `test` ops.
        #[command(flatten)]
        expect: ExpectArgs,
        #[command(flatten)]
        guards: GuardArgs,
    },
    /// delete — retire `<id>`. Needs `--force`.
    Delete {
        id: String,
        /// Required. §3: "needs `--force`; tombstones".
        ///
        /// MY CALL, as the surface's owner: the doc asked for it and the flag did not exist. A
        /// delete mints a tombstone and on a `reusable` scope frees the id for someone else, so a
        /// confirm-gate earns its keep — and a flag is the only form of confirmation a
        /// non-interactive client can offer.
        #[arg(long)]
        force: bool,
        #[command(flatten)]
        guards: GuardArgs,
    },
    /// apply — one atomic write-set from a JSON file. NOT a protocol operation: `batch` is deferred,
    /// so this file shape is CLI-LOCAL and will change when the spec settles.
    Apply { #[arg(long)] file: String },
    /// export — bulk read of the scope as JSONL: a begin line, a record per resource, an end line.
    /// `--revisions` emits every revision in order (a true backup) instead of current state.
    Export {
        /// A Filter as JSON, restricting the export to matching resources.
        #[arg(long)]
        r#where: Option<String>,
        #[arg(long)]
        revisions: bool,
        /// Cap the window. Spelled `-n` as well, matching `bd`'s `-n, --limit`.
        #[arg(long, short = 'n')]
        limit: Option<u32>,
        /// The absolute HTTP URL to stamp on the begin line. `ExportBegin.scope` is REQUIRED and
        /// typed `AbsoluteHttpUrl`, which a local store simply does not have — it is not serving
        /// anything. With `--store remote:<addr>` this defaults to that address; for a local store
        /// the store URI is emitted instead, which is NOT a conformant value, so pass this flag
        /// when the file has to be read by something that checks.
        #[arg(long = "scope-url")]
        scope_url: Option<String>,
    },
    /// changes — the scope changefeed.
    Changes {
        #[arg(long, short = 'n')] limit: Option<u32>,
        /// Exclusive change ordinal.
        #[arg(long)] after: Option<u64>,
    },
    /// scope — the discovery document: the per-primitive set under `core` and the scope-wide
    /// traits (`revisionModel`, `idModel`) under `scope`. Worth reading first: it says whether a
    /// guard, a pinned read, or a 410-on-retired will be honored.
    ///
    /// Named `scope` because §7 does (it was `caps`, and before that `scope-inspect`).
    Scope,
    /// revisions — the history of one resource, as a `ResourcePage`.
    ///
    /// §3 lists it and it did not exist, which is the gap most likely to bite on a versioned store:
    /// `postgres` and `inmem` advertise the primitive, `fs` does not.
    Revisions {
        reference: String,
        /// Cap the window. Spelled `-n` as well, matching `bd`'s `-n, --limit`.
        #[arg(long, short = 'n')]
        limit: Option<u32>,
        /// Resume AFTER this cursor, as `list` does.
        #[arg(long, alias = "after")]
        cursor: Option<String>,
        #[command(flatten)]
        read: ReadArgs,
    },
    /// import — the mirror of `export`: load a JSONL stream back into the scope.
    ///
    /// RESUMABLE, and this client resumes. `ImportAck` carries `acceptedThrough` + `credit`, and a
    /// scope under backpressure accepts a PREFIX and defers the tail. A one-shot import would
    /// silently drop everything past the first deferral and still print a successful-looking ack,
    /// so the loop re-offers from `acceptedThrough + 1` until the ack comes back `complete`.
    Import {
        /// The JSONL file to read (`-` reads stdin).
        #[arg(long)]
        file: String,
        /// Skip a record already present instead of faulting (idempotent re-import).
        #[arg(long)]
        dedup: bool,
        /// Admit a record whose revision is behind the store's current one.
        #[arg(long)]
        allow_stale: bool,
        /// Validate and report, writing nothing. Inherently one-shot.
        #[arg(long)]
        dry_run: bool,
        /// Remap incoming ids under this id-root prefix.
        #[arg(long)]
        id_root: Option<String>,
    },
    /// Invoke an Operation bead. Caller assertions do not authenticate.
    #[command(after_help="Combine --actor and --actor-id or replace both with --provenance JSON. Writes default to BEADS_ACTOR, Git user.name, then USER. Example: bdp --actor Alex call actions/save")]

    Call {
        /// The operation's path.
        operation: String,
        /// Encode arguments as legacy name/value rows for this Call only. No fallback or retry.
        #[arg(long)]
        legacy_array: bool,
        /// One text argument, `name=value`. The value is always sent as a string.
        #[arg(long = "arg")]
        args: Vec<String>,
        /// One argument of any other type, `name=JSON`: `n=1`, `dry=true`, `tags=["a","b"]`.
        #[arg(long = "arg-json")]
        json_args: Vec<String>,
        #[arg(long,hide=true)]
        principal: Option<String>,
        /// Collapses a retried call onto the first effect. Generated per invocation when omitted,
        /// which is right for a FRESH call and wrong for a retry: to retry, pass the SAME key the
        /// first attempt used, or the scope has no way to tell a retry from a second call.
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// alias — a human-friendly second name for a resource.
    ///
    /// NOT a new primitive. core.lumen is explicit that "no alias-specific operation exists": an
    /// `Alias` is an ordinary bead at `sys/aliases/{name}` that `put` binds, `delete` removes,
    /// `get` reads and `list` enumerates. This subcommand is a convenience over those four.
    ///
    /// GATED on the advertised `aliases` capability, and that gate is the point. Without it the
    /// nearest thing an operator reaches for is a bare `put sys/aliases/<name>`, which on a scope
    /// with no overlay SUCCEEDS and stores something indistinguishable from a real binding while
    /// resolving nothing — measured: `PUT /sys/aliases/x` answered 200 and `GET /x` answered 404.
    Alias {
        #[command(subcommand)]
        what: AliasCmd,
    },
    /// walk — traversal (a graph capability, routed through `evaluate`).
    Walk { reference: String },
}

#[derive(Subcommand)]
enum AliasCmd {
    /// Bind or repoint a name (`put sys/aliases/<name>`).
    Set { name: String, target: String },
    /// Remove a binding (`delete sys/aliases/<name>`). The TARGET is untouched.
    Unset { name: String },
    /// Read the binding itself (`get sys/aliases/<name>`), which doubles as the is-an-alias check.
    ///
    /// To follow the name to its resource use an ordinary `show`: the overlay resolves it, and a
    /// dereferenced read deliberately leaves no trace that a name was an alias.
    Show { name: String },
    /// Every alias in the scope, or with a target, the names pointing at it.
    List { target: Option<String> },
}

// ---- backend selection ----------------------------------------------------------

enum Backend {
    InMem(bdp_inmem::InMemScope),
    Git(bdp_fs::GitScope),
    Issues(bdp_fs::MarkdownIssues),
    Fs(bdp_fs::FsScope),
    Pg(bdp_postgres::PgScope),
    Remote(bdp_protocol::RemoteScope),
    /// `rust:v0:<bd-serve-url>` — the v0 bridge: a call-only scope that tunnels `call
    /// sys/packages/asbuilt/<operationId>` to a vanilla `bd serve` (`bdp-v0`).
    V0(bdp_v0::V0Scope),
}

async fn open_store(spec: &str) -> Result<Backend> {
    // `--scope rust:<backend>` drives a local backend in-process (no HTTP). `rust:` is the spec's
    // in-process form; strip it and dispatch on the inner backend spelling. (`--store` passes that
    // inner spelling directly, without the prefix — one resolver serves both.)
    let spec = spec.strip_prefix("rust:").unwrap_or(spec);
    // `pg:` and `inmem:` are the natural ways to ask for a store's default, and they split to an
    // EMPTY rest rather than an absent one — so empty is treated as absent, or `pg:` would hand
    // tokio-postgres an empty connection string and fail with "invalid configuration".
    let (kind, rest) = match spec.split_once(':') {
        Some((k, "")) => (k, None),
        Some((k, r)) => (k, Some(r)),
        None => (spec, None),
    };
    match kind {
        "inmem" => Ok(Backend::InMem(bdp_inmem::InMemScope::new(rest.unwrap_or("bdp")))),
        "git" => Ok(Backend::Git(bdp_fs::GitScope::open(PathBuf::from(rest.unwrap_or("."))).map_err(be)?)),
        "issues" => {
            let path = rest.filter(|p| !p.is_empty()).ok_or_else(|| anyhow!("rust:issues: requires a directory"))?;
            Ok(Backend::Issues(bdp_fs::MarkdownIssues::open(PathBuf::from(path)).map_err(be)?))
        }
        "fs" => {
            let path = rest.unwrap_or("./bdp-store");
            Ok(Backend::Fs(bdp_fs::FsScope::open(PathBuf::from(path), p::Scope::This).map_err(be)?))
        }
        "pg" => {
            let conn = rest
                .map(|s| s.to_string())
                .unwrap_or_else(|| "host=localhost port=5433 dbname=bdp user=postgres password=bdp".to_string());
            Ok(Backend::Pg(bdp_postgres::PgScope::connect(&conn, "bdp").await.map_err(be)?))
        }
        "remote" => {
            let host = rest.ok_or_else(|| anyhow!("remote: needs a host, e.g. remote:127.0.0.1:8080"))?;
            // `connect` reads the service's advertised capabilities from the fixed discovery path,
            // so `caps` over a remote store reports the REAL backing scope, not a guess.
            Ok(Backend::Remote(bdp_protocol::RemoteScope::connect(host).await.map_err(be)?))
        }
        "v0" => {
            let url = rest.ok_or_else(|| anyhow!("v0: needs a bd serve URL, e.g. rust:v0:http://127.0.0.1:54321"))?;
            Ok(Backend::V0(bdp_v0::V0Scope::new(url).map_err(be)?))
        }
        other => Err(anyhow!(
            "unknown backend '{other}' (expected rust:inmem: | rust:git:<repo> | rust:issues:<directory> | rust:fs:<path> | rust:pg[:<conn>] \
             | rust:v0:<bd-serve-url> for a local store, or http(s)://<host> for a service)"
        )),
    }
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    match dispatch::start().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            if !e.is::<remotes::Reported>() { eprintln!("Error: {e:#}"); }
            std::process::ExitCode::from(exit_status_for(&e))
        }
    }
}

async fn run(raw: Vec<std::ffi::OsString>) -> Result<()> {
    let Some(cli) = dispatch::parse(raw).await? else { return Ok(()) };
    run_parsed(cli).await
}

async fn run_parsed(cli: Cli) -> Result<()> {
    if cli.output_mode == Some(OutputMode::Jsonl) && matches!(cli.cmd, Cmd::Connect { .. } | Cmd::Scope) {
        return Err(bdp_cli::project::Refusal("JSONL is only available for collections".into()).into());
    }
    if !matches!(cli.cmd, Cmd::Call { .. }) &&
        (cli.output_mode == Some(OutputMode::Sse) ||
         cli.output_mode == Some(OutputMode::Page) && !matches!(cli.cmd, Cmd::Types | Cmd::Operations)) {
        return Err(bdp_cli::project::Refusal("format requires a supported collection".into()).into());
    }
    // `connect` must NOT open a store first: it decides what the target IS, and local status and `--clear`
    // have to work even when the remembered scope is unreachable.
    if cli.attribution.explicit() && !matches!(cli.cmd,Cmd::Call{..}) {
        return Err(bdp_cli::project::Refusal("caller evidence requires a POST Call".into()).into());
    }
    let empty = Default::default();
    let metadata = cli.request_metadata.as_ref().unwrap_or(&empty);
    if !metadata.is_empty() && !matches!(&cli.cmd,
        Cmd::Scope | Cmd::Types | Cmd::Operations | Cmd::Call { .. } | Cmd::Connect { uri: None, .. }) {
        return Err(bdp_cli::project::Refusal("this route cannot carry request metadata".into()).into());
    }
    let mode = cli.output_mode.unwrap_or_default();
    match cli.cmd {
        Cmd::Connect { uri, clear, protocol } => {
            let named = uri.as_ref().is_some_and(|s| !s.contains(':'));
            let directory = connection_path()?.with_file_name("remotes.json").try_exists()?
                && remotes::Registry::load()?.directory()?;
            if named || protocol.is_some() || directory || uri.as_deref().is_some_and(remotes::local_store) {
                return remotes::connect(mode, uri, clear, protocol).await;
            }
            return run_connect(mode, uri, clear).await;
        }
        Cmd::Disconnect => return if remotes::Registry::load()?.directory()? {
            remotes::connect(mode,None,true,None).await
        } else {run_connect(mode,None,true).await},
        _ => {}
    }
    let usp = matches!(cli.cmd, Cmd::Serve{..}) && std::env::var_os("BDP_USP_FD").is_some();
    if usp && matches!(&cli.cmd, Cmd::Serve{stdio,bind,base_url,..} if *stdio || bind.is_some() || base_url.is_some()) {
        anyhow::bail!("inherited pipe conflicts with --stdio, --bind and --base-url");
    }
    let destination = if matches!(cli.cmd, Cmd::Serve {..}) {
        if cli.store.is_some() && cli.scope.is_some() {
            return Err(bdp_cli::project::Refusal("select one local backend".into()).into());
        }
        let target = cli.store.clone().or_else(||cli.scope.clone()).unwrap_or_else(||"rust:inmem:".into());
        if !(remotes::local_store(&target) || matches!(target.as_str(),"rust:pg"|"pg")) {
            return Err(bdp_cli::project::Refusal("serve requires a local --store backend".into()).into());
        }
        Destination {target,provider:None}
    } else {
        Destination::resolve(&cli.scope,&cli.store)?
    };
    let target = destination.target.clone();
    if cli.login.is_none() && destination.provider.is_none() && !cli.personal {
    if matches!(cli.cmd, Cmd::Scope) {
        use std::io::IsTerminal;
        let markdown = cli.output_mode == Some(OutputMode::Markdown)
            || (cli.output_mode.is_none() && std::io::stdout().is_terminal());
        if let Some(mut pair) = discovery::current(&target, None, metadata, markdown).await? {
            if !markdown {
                pair.push(b'\n');
            }
            return write_bytes(&pair);
        }
    }
    if matches!(cli.cmd, Cmd::Types | Cmd::Operations) {
        use bdp_protocol::rc811::{Index, IndexMedia};
        use std::io::IsTerminal;
        let index = if matches!(cli.cmd, Cmd::Types) { Index::Types } else { Index::Operations };
        let media = match cli.output_mode {
            None | Some(OutputMode::Markdown) if std::io::stdout().is_terminal() => IndexMedia::MarkdownPages,
            Some(OutputMode::Page) => IndexMedia::Page,
            Some(OutputMode::Markdown) => IndexMedia::Markdown,
            Some(OutputMode::Jsonl) => IndexMedia::Jsonl,
            _ => IndexMedia::Json,
        };
        if let Some(mut bytes) = discovery::current(&target, Some((index, media, cli.package_index)), metadata, false).await? {
            if media == IndexMedia::MarkdownPages {
                return write_bytes(terminal::wrap(discovery::identity_table(&bytes)?).as_bytes());
            }
            if matches!(media, IndexMedia::Json | IndexMedia::Page) && !bytes.ends_with(b"\n") {
                bytes.push(b'\n');
            }
            return write_bytes(&bytes);
        }
        if media == IndexMedia::Page {
            return Err(bdp_cli::project::Refusal("Page requires a current HTTP index".into()).into());
        }
    }
    if let Cmd::Call { operation, args, json_args, principal, idempotency_key, legacy_array } = &cli.cmd {
        if let Some(base) = discovery::remote_url(&target) {
            use bdp_cli::project::Refusal;
            use bdp_protocol::rc811::{operator::Route, request};
            if !operation.split('/').all(bdp_protocol::route::rc8::name_segment) {
                return Err(Refusal("expected a literal unpinned operation ID".into()).into());
            }
            let raw = arguments::arguments(args, json_args).map_err(Refusal)?;
            let decoded = request::decode(format!(r#"{{"arguments":{raw}}}"#).as_bytes())
                .map_err(|_| Refusal("invalid or duplicate Call arguments".into()))?;
            match Route::addressed(&base, operation).await.map_err(anyhow::Error::msg)? {
                Route::Legacy => {}
                Route::Refused(answer) => return current::emit(answer, false),
                Route::Current(mut selected) => {
                    if principal.is_some(){return Err(Refusal("use --actor-id instead of --principal".into()).into())}
                    let evidence=cli.attribution.evidence(selected.writes())?;
                    selected.caller(metadata, evidence.as_deref()).map_err(Refusal)?;
                    if idempotency_key.is_some() || *legacy_array {
                        return Err(Refusal("unsupported Call context".into()).into());
                    }
                    use std::io::IsTerminal;
                    let list = selected.is_list();
                    let supplied = &decoded["arguments"];
                    if list && (supplied.get("sort").is_some() || supplied.get("where").is_some()) {
                        selected.check_order_and_filter(supplied).map_err(Refusal)?;
                    }
                    let show = selected.is_show();
                    let format = match cli.output_mode {
                        None if (list || show) && std::io::stdout().is_terminal() => "markdown",
                        Some(OutputMode::Page) => "page",
                        Some(OutputMode::Sse) => "sse",
                        Some(OutputMode::Markdown) => "markdown",
                        Some(OutputMode::Jsonl) => "jsonl",
                        _ => "json",
                    };
                    if matches!(format, "page" | "sse" | "jsonl") && !list {
                        return Err(Refusal("format requires a List target".into()).into());
                    }
                    let answer = selected.call(&raw, format).await.map_err(anyhow::Error::msg)?;
                    if list {
                        return current::emit_list(answer, format == "markdown");
                    }
                    if show {
                        return current::emit_show(answer, format == "markdown");
                    }
                    return current::emit(answer, format == "markdown");
                }
            }
        }
        if cli.attribution.explicit(){return Err(bdp_cli::project::Refusal("caller evidence requires current HTTP Call".into()).into())}
        if matches!(cli.output_mode, Some(OutputMode::Page | OutputMode::Sse)) {
            return Err(bdp_cli::project::Refusal("format unavailable on a legacy Call".into()).into());
        }
        if !metadata.is_empty() {
            return Err(bdp_cli::project::Refusal("legacy Call cannot carry request metadata".into()).into());
        }
    }
    }
    #[cfg(unix)]
    pg_service::try_serve(&cli, &target).await?;
    let mut backend = destination.open(cli.login.as_ref()).await?;
    if let Cmd::Serve { bearer_file, stdio, bind, base_url, rc51, rc6, rc7, operations, presentation_fixture } = cli.cmd {
        if presentation_fixture && !matches!(backend,Backend::InMem(_)){anyhow::bail!("presentation fixture requires in-memory store")}

        let rc6 = rc7 || rc6 || std::env::var("BDP_RC6").as_deref()==Ok("1");
        if std::env::var("BDP_RC6_FIXTURE").is_ok() && !matches!(backend, Backend::InMem(_)) {
            anyhow::bail!("RC6 fixtures require an isolated in-memory store");
        }
        if operations && matches!(backend, Backend::Remote(_) | Backend::V0(_)) { anyhow::bail!("operation requires a local provider") }
        if rc6 && matches!(backend, Backend::V0(_)) { anyhow::bail!("v0 does not offer a Set 1 inventory") }
        if (rc51 || rc6) && matches!(backend, Backend::Remote(_)) { anyhow::bail!("a remote scope controls its own installed profile") }
        let bearer = bearer_file.map(read_bearer).transpose()?;
        let base = base_url.as_deref();
        let bind = (!stdio && !usp).then_some(bind.as_deref().unwrap_or("127.0.0.1:8080"));
        return match backend {
            Backend::InMem(s) => {
                let fixture = std::env::var("BDP_RC6_FIXTURE").unwrap_or_default();
                let s = match fixture.as_str() {
                    "" if presentation_fixture => s.with_types(presentation_types()),
                    "" => s,
                    "issues" if rc6 => s.with_types(issue_fixture()),
                    "empty" if rc6 => s,
                    _ => anyhow::bail!("expected --rc6 with fixture issues or empty"),
                };
                serve(s, bind, base, bearer, rc51, rc6, rc7, operations).await
            },
            Backend::Git(s) => serve(s, bind, base, bearer, rc51, rc6, rc7, operations).await,
            Backend::Issues(s) => serve(s, bind, base, bearer, true, rc6, rc7, operations).await,
            Backend::Fs(s) => serve(s.with_common_packages(rc7), bind, base, bearer, rc51, rc6, rc7, operations).await,
            Backend::Pg(s) => serve(s.with_common_packages(rc7), bind, base, bearer, rc51, rc6, rc7, operations).await,
            // Serving a remote store makes this a proxy. It works — `RemoteScope` is a `BdpScope`
            // like any other — and the grid's Mixed column is exactly that shape.
            Backend::Remote(s) => serve(s, bind, base, bearer, rc51, rc6, rc7, operations).await,
            Backend::V0(s) => serve(s, bind, base, bearer, rc51, rc6, rc7, operations).await,
        };
    }
    if let (Backend::Remote(remote), Some(selected)) = (&mut backend, cli.output_mode) {
        remote.set_output_format(selected.format()?);
    }
    let result = run_client(cli, &backend, &target).await;
    if let Backend::Remote(remote) = backend {
        finish_remote(remote, result).await
    } else {
        result
    }
}

// Preserve the original command error if shutdown also failed.
async fn finish_remote<T>(remote: bdp_protocol::RemoteScope, result: Result<T>) -> Result<T> {
    let closed = remote.close().await;
    let value = result?;
    closed.map_err(be)?;
    Ok(value)
}

async fn run_client(cli: Cli, backend: &Backend, target: &str) -> Result<()> {
    let mode = cli.output_mode.unwrap_or_default();

    let discovery = match &cli.cmd {
        Cmd::Service => Some("/"),
        Cmd::Types => Some("/-/types"),
        Cmd::Operations => Some("/-/operations"),
        Cmd::Capabilities => Some("/sys/capabilities"),
        _ => None,
    };
    if let Some(path) = discovery {
        let Backend::Remote(remote) = backend else {
            anyhow::bail!("discovery pages require a remote scope")
        };
        let media = match mode {
            OutputMode::Markdown => return print_text_read(remote.discovery_text(path).await.map_err(be)?),
            OutputMode::Jsonl if path.starts_with("/-/") => "application/jsonl",
            OutputMode::Jsonl => anyhow::bail!("JSONL is only available for collections"),
            _ => "application/json",
        };
        let bytes = remote.discovery_bytes(path, media).await.map_err(be)?;
        if media == "application/json" {
            return print_read(&serde_json::from_slice(&bytes)?, mode);
        }
        return write_bytes(&bytes);
    }
    if mode == OutputMode::Markdown {
        if let (
            Backend::Remote(remote),
            Cmd::Show {
                reference,
                revision,
                read,
            },
        ) = (backend, &cli.cmd)
        {
            let pr = read.projection()?;
            let sel = if pr.is_empty() {
                None
            } else {
                Some(serde_json::from_slice(&pr.to_selector().0 .0)?)
            };
            let rid = rid_of(reference.trim_start_matches('/'), revision.clone());
            let target = wire::WireResourceId::from_trait(&rid);
            return print_text_read(remote.show_text(target, sel.as_ref()).await.map_err(be)?);
        }
    }
    // Split Basis inventory returns an array and resumes after a resource ID.
    // Legacy enumerate has a different page envelope and opaque cursors.
    if let (Backend::Remote(remote), Cmd::List { r#where, limit, cursor, read }) = (backend, &cli.cmd) {
        if remote.offers_basis_list() && mode != OutputMode::Jsonl {
            if cli.output_mode == Some(OutputMode::Markdown) {
                anyhow::bail!("Core list offers JSON and JSONL only")
            }
            if r#where.is_some() || !read.projection()?.is_empty() {
                anyhow::bail!("primitive list does not support filters or selectors. Use bdp reflected core list")
            }
            let bytes = remote.list_bytes("application/json", cursor.as_deref(), *limit).await.map_err(be)?;
            let rows: Vec<serde_json::Value> = serde_json::from_slice(&bytes)?;
            return print_read(&serde_json::Value::Array(rows), mode);
        }
    }
    if mode == OutputMode::Jsonl {
        let Cmd::List {
            r#where,
            limit,
            cursor,
            read,
        } = &cli.cmd
        else {
            anyhow::bail!("JSONL requires a collection")
        };
        if let Backend::Remote(remote) = backend {
            if r#where.is_some() || !read.projection()?.is_empty() {
                anyhow::bail!("direct JSONL list does not support filters or selectors")
            }
            return write_bytes(
                &remote
                    .list_lines(cursor.as_deref(), *limit)
                    .await
                    .map_err(be)?,
            );
        }
    }

    // Dispatch is generic over the trait — one command implementation, any backend, local or
    // remote. That a `remote:` target needs no special case here is the whole "drop-in over the
    // same trait" claim, demonstrated rather than asserted.
    let auto_key = !matches!(backend, Backend::Remote(s) if s.accepts_unkeyed_calls());
    match backend {
        Backend::InMem(s) => run_cmd(s, cli.cmd, target, cli.output_mode, auto_key).await,
        Backend::Git(s) => run_cmd(s, cli.cmd, target, cli.output_mode, auto_key).await,
        Backend::Issues(s) => run_cmd(s, cli.cmd, target, cli.output_mode, auto_key).await,
        Backend::Fs(s) => run_cmd(s, cli.cmd, target, cli.output_mode, auto_key).await,
        Backend::Pg(s) => run_cmd(s, cli.cmd, target, cli.output_mode, auto_key).await,
        Backend::Remote(s) => run_cmd(s, cli.cmd, target, cli.output_mode, auto_key).await,
        Backend::V0(s) => run_cmd(s, cli.cmd, target, cli.output_mode, auto_key).await,
    }
}

// Synthetic declarations restricted to the disposable parity fixture.
fn issue_fixture() -> Vec<p::TypeDecl> {
    ["issue","task"].into_iter().map(|name| p::TypeDecl {
        address: Some(format!("sys/packages/issue/{name}")),
        package_authority: Some(p::ResourceId::head(p::Scope::Web, p::Id("urn:bdp:fixture:issue".into()))),
        member_name: format!("issue/{name}"),
        about: Some("Local Issue parity fixture".into()),
        is_abstract: Some(false),
        refines: (name=="task").then(||p::RawJson(r#"{"type":"issue/issue"}"#.into())),
        body_schema: p::RawJson(r#"{"kind":"record","open":true,"properties":[]}"#.into()),
        metadata: None,
    }).collect()
}

fn read_bearer(path: PathBuf) -> Result<String> {
    let info = path.symlink_metadata()?;
    anyhow::ensure!(info.is_file() && info.len() <= 8192, "expected a regular bearer file");
    #[cfg(unix)] {
        use std::os::unix::fs::PermissionsExt;
        anyhow::ensure!(info.permissions().mode() & 0o077 == 0, "bearer file must be private");
    }
    let mut token = std::fs::read_to_string(path)?;
    if token.ends_with('\n') { token.pop(); }
    anyhow::ensure!(token.len() >= 32 && token.bytes().all(|b| b.is_ascii_graphic()), "invalid bearer file");
    Ok(token)
}

async fn serve<S: BdpScope + 'static>(scope: S, bind: Option<&str>, base_url: Option<&str>, bearer: Option<String>, rc51: bool, rc6: bool, rc7:bool, operations:bool) -> Result<()> {
    let server = bdp_protocol::Server::new(scope).with_standard_packages().with_rc51(rc51).with_rc6(rc6).with_rc7(rc7).with_operations(operations)
        .with_discovery_experiment(rc6 && std::env::var("BDP_EXPERIMENTAL_DISCOVERY").as_deref()==Ok("1"),
            rc6 && std::env::var("BDP_RC6_FIXTURE").as_deref()==Ok("empty"));
    let server = if let Some(token) = bearer { server.with_local_bearer(token) } else { server };
    let Some(bind) = bind else {
        #[cfg(unix)]
        if std::env::var_os(bdp_protocol::usp::USP_FD).is_some() {
            return server.serve_usp().await.context("serving BDP over pipe:");
        }
        return server.serve_stdio().await.context("serving BDP over stdio");
    };
    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .with_context(|| format!("binding {bind}"))?;
    let addr = listener.local_addr().with_context(|| format!("local addr for {bind}"))?;
    // The public base clients should use. Defaults to the bind address; an explicit `--base-url`
    // wins, for when the service sits behind TLS or a proxy and the advertised URL differs.
    let base = base_url.map(|b| b.to_string()).unwrap_or_else(|| format!("http://{addr}"));
    // stderr, so stdout stays machine-readable for anything piping this process.
    eprintln!("serving BDP {} on http://{addr} (advertising {base})", bdp_protocol::server::BDP_VERSION);
    eprintln!("  discovery: GET {base}/  ·  capabilities: GET {base}/sys/capabilities");
    server
        .with_public_base(base)
        .serve(listener)
        .await
        .context("serving")?;
    Ok(())
}

// ---- command dispatch (generic over any BdpScope) -------------------------------

/// `store` is the `--store` string, needed only by `export`: `ExportBegin.scope` is an absolute
/// HTTP URL, and for a `remote:` store that URL is the address being driven.
async fn run_cmd<S: BdpScope>(scope: &S, cmd: Cmd, store: &str, selected: Option<OutputMode>, auto_key: bool) -> Result<()> {
    let mode = selected.unwrap_or_default();
    match cmd {
        // Both are handled in `main` before a store is opened; named rather than wildcarded so
        // that adding a variant fails to compile instead of falling into a catch-all.
        Cmd::Service | Cmd::Types | Cmd::Operations | Cmd::Capabilities | Cmd::Connect { .. } | Cmd::Disconnect | Cmd::Serve { .. } => {
            unreachable!("handled before the store is opened")
        }
        Cmd::Show { reference, revision, read } => {
            let rid = rid_of(&reference, revision);
            let pr = read.projection()?;
            let server_side = resolve_projection(scope, &pr, p::SelectorSite::Get)?;
            match scope.get(&rid, server_side.as_ref()).await {
                Ok(res) if res.not_implemented => unimpl("show/get"),
                Ok(res) => match res.value {
                    Some(r) => {
                        let mut v = serde_json::to_value(wire::WireRep::from_trait(&r))?;
                        if server_side.is_none() {
                            project_rep(&mut v, &pr);
                        }
                        print_read(&v, mode)
                    }
                    None => ok_null(),
                },
                Err(e) => Err(be(e)),
            }
        }
        Cmd::List { r#where, limit, cursor, read } => {
            let filter = match &r#where {
                Some(s) => parse_filter(s).context("`--where`")?,
                None => p::Filter::default(),
            };
            // Base64url, THE ENCODING THIS COMMAND PRINTS, so the value a caller pastes back is
            // the value it was handed. `Cursor` is "opaque" in the spec and the HTTP binding
            // already encodes it this way, so a cursor from a remote scope and one from a local
            // store are the same string to a script either way.
            let after = match cursor.as_deref() {
                Some(c) => Some(p::Cursor(Bytes::from(
                    bdp_protocol::http::b64url_decode(c).ok_or_else(|| {
                        anyhow!("`--cursor` is not a valid cursor: pass back the `cursor` a previous page printed, unchanged")
                    })?,
                ))),
                None => None,
            };
            let pr = read.projection()?;
            let server_side = resolve_projection(scope, &pr, p::SelectorSite::List)?;
            let page = p::Page { after, from: None, limit };
            // The selector goes DOWN when the scope advertises one and is applied HERE when it does
            // not — §5's two halves. `print_refs` is what this path
            // prints, which is consistent with `list` returning refs today.
            match scope.list(&filter, None, page).await {
                Ok(res) if res.not_implemented => unimpl("list"),
                Ok(res) => {
                    let mut v = page_value(res.value.unwrap_or_default(), &res.protocol)?;
                    if server_side.is_none() {
                        project_page(&mut v, &pr);
                    }
                    print_read(&v, mode)
                }
                Err(e) => Err(be(e)),
            }
        }
        Cmd::Create { type_, authority, id, mods } => {
            mods.check(Verb::Create)?;
            let (body, metadata) = mods.initial()?;
            let body = serde_json::to_string(&body)?;
            let metadata = metadata.map(|m| serde_json::to_string(&m)).transpose()?;
            let cb = create_body(&type_, authority.as_deref(), &body, metadata.as_deref())?;
            // `--id` IS THE `exact` ARM, and the `prefix` arm HAS NO CLI SPELLING YET.
            //
            // Not an omission I can close here: no CLI surface for `requestedId` is specified
            // anywhere in the spec repo — not in `core.lumen`, not in `docs/cli-design` — so a
            // flag invented here would be this binding's own undeclared invention. That is exactly
            // what `?id=` was, and it cost a wire-visible refusal pointing clients at a parameter
            // this binding refuses. Asked rather than invented; until it is answered the CLI can
            // reach one of the two arms the trait and the HTTP binding both now carry, which is a
            // real gap for a playtest driven from the CLI.
            write_out(mode,
                scope
                    .create(id.map(|i| p::RequestedId::Exact(id_of(i))), cb)
                    .await,
                "create",
            )
        }
        Cmd::Put { id, type_, authority, body, metadata, revive, guards } => {
            let cb = create_body(&type_, authority.as_deref(), &body, metadata.as_deref())?;
            let guards = p::Guards { revive, ..guards.to_guards()? };
            write_out(mode, scope.put(rid_of(&id, None), cb, guards).await, "put")
        }
        Cmd::Update { id, mods, expect, guards } => {
            mods.check(Verb::Update)?;
            if mods.is_empty() {
                return Err(anyhow!(
                    "`update` needs at least one modifier (§6): --properties / --set-property / \
                     --unset-property / --replace-properties / --patch-properties, the \
                     `/metadata` mirror of those five, or the raw --patch"
                ));
            }
            // PREPENDED, so a mismatch refuses the whole write before any modifier applies — and
            // so they compose with `--replace-*`, which is otherwise exclusive with everything.
            let mut ops = expect.tests()?;
            ops.extend(mods.lower()?);
            let jp = p::JsonPatch(p::RawJson(Bytes::from(
                serde_json::to_vec(&serde_json::Value::Array(ops))?,
            )));
            write_out(mode, scope.patch(rid_of(&id, None), jp, guards.to_guards()?).await, "update")
        }
        Cmd::Delete { id, force, guards } => {
            // THE GATE IS HERE, not in the store. A delete mints a tombstone, and on a `reusable`
            // scope it frees the id for someone else to take — so the one irreversible verb asks
            // to be meant. §3: "needs `--force`".
            if !force {
                return Err(anyhow!(
                    "refusing to delete {id} without `--force`: a delete mints a tombstone, and on \
                     a scope with reusable ids it frees the id for another resource. Re-run with \
                     `--force` if that is what you want."
                ));
            }
            write_out(mode, scope.delete(rid_of(&id, None), guards.to_guards()?).await, "delete")
        }
        Cmd::Apply { file } => {
            let text = std::fs::read_to_string(&file).with_context(|| format!("reading {file}"))?;
            let writes = parse_write_set(&text)?;
            match scope.apply(&writes).await {
                Ok(res) if res.not_implemented => unimpl("apply"),
                Ok(res) => print_refs(mode, res.value.unwrap_or_default()),
                Err(e) => Err(be(e)),
            }
        }
        Cmd::Export { r#where, revisions, limit, scope_url } => {
            let filter = match &r#where {
                Some(s) => parse_filter(s).context("`--where`")?,
                None => p::Filter::default(),
            };
            let page = p::Page { after: None, from: None, limit };
            match scope.export(&filter, None, revisions, page).await {
                Ok(res) if res.not_implemented => unimpl("export"),
                Ok(res) => {
                    let records = res.value.unwrap_or_default();
                    // THE READER'S OBLIGATION, and this CLI is a reader: "ANY reader of an export
                    // stream MUST refuse a file that does not end with `ExportEnd` and MUST NOT
                    // treat it as whole." Writing the stream out unchecked would hand an operator a
                    // backup file that no conformant reader will accept, discovered at restore
                    // time.
                    //
                    // ONLY WHEN NO `--limit` WAS GIVEN. A limited export is a PREFIX by design —
                    // `ExportEnd` has not been reached and is not owed. Checking here regardless
                    // would refuse exactly the paged read `--limit` exists to perform, which is the
                    // same reason the HTTP client does not check either.
                    if limit.is_none() {
                        if let Err(detail) = p::ExportRecord::check_terminated(&records) {
                            return Err(anyhow!(
                                "export is not whole and must not be treated as a backup: {detail}"
                            ));
                        }
                    }
                    let base = scope_url.unwrap_or_else(|| default_scope_base(store));
                    // JSONL, not pretty-printed JSON: one record per line IS the format, and the
                    // record's line position is its implicit ordinal, which a reformat destroys.
                    print!("{}", String::from_utf8_lossy(&wire::export_to_jsonl(&records, &base)));
                    Ok(())
                }
                Err(e) => Err(be(e)),
            }
        }
        Cmd::Changes { limit, after } => {
            if limit == Some(0) { return Err(anyhow!("limit must be positive")); }
            let after = after.map(|n| p::Cursor(n.to_string().into_bytes().into()));
            let page = p::Page { after, from: None, limit };
            match scope.change_log(page).await {
                Ok(res) if res.not_implemented => unimpl("changes"),
                Ok(res) => {
                    let evs = res.value.unwrap_or_default();
                    let wire: Vec<_> = evs.iter().map(|e| wire::change_value(e, None)).collect();
                    print_value(mode, &wire)
                }
                Err(e) => Err(be(e)),
            }
        }
        // BOTH levels. The scope-wide traits are the half worth reading first: they say whether to
        // expect pinned refs, and whether a retired id answers 410 or 404 — facts every other answer
        // has to be read against. Printing only the primitive list would hide them.
        //
        // THE ADVERTISEMENT BODY, NOT THE REP ENVELOPE, and that is a display choice rather than a
        // wire one. On the wire `/sys/capabilities` is a representation (`get` returns a
        // `Resource`); here there may be no wire at all — a local `fs:`/`pg:` store is asked
        // directly — so an `id`/`type` wrapper would be this command inventing an envelope for a
        // document it did not fetch. `docs/cli-design/bdp-cli.md` asks for the raw resource here.
        Cmd::Scope => print_value(mode, &wire::WireCapabilitiesDoc {
            core: wire::caps_to_wire(&scope.capabilities()),
            scope: wire::WireScopeCapabilities::from_trait(&scope.scope_capabilities()),
            // This CLI reads no pack capabilities; absent is the truth.
            packs: None,
        }),
        Cmd::Revisions { reference, limit, cursor, read } => {
            let after = match cursor.as_deref() {
                Some(c) => Some(p::Cursor(Bytes::from(
                    bdp_protocol::http::b64url_decode(c).ok_or_else(|| {
                        anyhow!("`--cursor` is not a valid cursor: pass back the `cursor` a previous page printed, unchanged")
                    })?,
                ))),
                None => None,
            };
            let page = p::Page { after, from: None, limit };
            // ALWAYS CLIENT-SIDE here. `RevisionsCaps.selector` is `false` on every bdp-rs scope —
            // no scope honours a server-side selector on a history — so there is nothing to send;
            // a projection on a history is applied to what comes back.
            let pr = read.projection()?;
            if !pr.expand.is_empty() {
                return Err(anyhow!(
                    "`--expand` inlines a reference, which only the service can do, and `revisions` \
                     advertises no selector (`RevisionsCaps.selector` is false). Drop \
                     `--expand`; `--include`/`--omit` are applied here."
                ));
            }
            match scope.revisions(&rid_of(&reference, None), None, page).await {
                Ok(res) if res.not_implemented => unimpl("revisions"),
                Ok(res) => {
                    let mut v = page_value(res.value.unwrap_or_default(), &res.protocol)?;
                    project_page(&mut v, &pr);
                    print_read(&v, mode)
                }
                Err(e) => Err(be(e)),
            }
        }
        Cmd::Import { file, dedup, allow_stale, dry_run, id_root } => {
            let bytes = read_input(&file)?;
            let records = wire::export_from_jsonl(&bytes)
                .map_err(|e| anyhow!("`--file` is not an export stream: {e}"))?;
            // A reader's obligation, the same one `export` discharges on the way out: a stream that
            // does not end with `ExportEnd` is not whole and must not be treated as a backup.
            // Refusing here costs one line; discovering it at restore time costs the restore.
            if let Err(detail) = p::ExportRecord::check_terminated(&records) {
                return Err(anyhow!("refusing to import a stream that is not whole: {detail}"));
            }
            let strategy = p::ImportStrategy { dedup, allow_stale, dry_run, id_root };
            // THE RESUME LOOP. `offset` is how many records the scope has already taken, so the
            // next offer starts at `acceptedThrough`. `ExportBegin` belongs only to the FIRST
            // batch and `ExportEnd` only to the batch that earns `complete`, which is exactly what
            // slicing the parsed stream preserves.
            let mut offset: usize = 0;
            let mut acks: Vec<p::ImportAck> = Vec::new();
            loop {
                let tail = &records[offset..];
                if tail.is_empty() {
                    break;
                }
                let ack = match scope.import(tail, strategy.clone()).await {
                    Ok(res) if res.not_implemented => return unimpl("import"),
                    Ok(res) => match res.value {
                        Some(a) => a,
                        None => return Err(anyhow!("import returned no ack")),
                    },
                    Err(e) => return Err(be(e)),
                };
                let step = next_import_step(
                    offset,
                    ack.accepted_through.0 as usize,
                    ack.complete,
                    ack.credit,
                );
                acks.push(ack);
                match step {
                    ImportStep::Done => break,
                    ImportStep::Held { through } => {
                        eprintln!(
                            "import held at ordinal {through} with no credit; re-run to offer the rest"
                        );
                        break;
                    }
                    ImportStep::Stuck { through, credit } => {
                        return Err(anyhow!(
                            "import made no progress at ordinal {through} yet offered credit {credit}"
                        ))
                    }
                    ImportStep::Offer { from } => offset = from,
                }
            }
            let rendered: Vec<serde_json::Value> = acks.iter().map(render_import_ack).collect();
            // One ack is printed as itself; a resumed import printed as one ack would hide that it
            // took several rounds, which is the fact an operator most wants after a deferral.
            let out = if rendered.len() == 1 {
                rendered.into_iter().next().unwrap()
            } else {
                serde_json::json!({ "acks": rendered })
            };
            print_read(&out, mode)?;
            Ok(())
        }
        Cmd::Call { operation, args, json_args, principal, idempotency_key, legacy_array } => {
            let args = call_arguments(&args, &json_args)?;
            let arguments = if legacy_array {
                serde_json::Value::Array(args.into_iter().map(|(name, value)| {
                    serde_json::json!({"name":name,"value":value})
                }).collect())
            } else {
                serde_json::Value::Object(args)
            };
            let key = idempotency_key.or_else(|| auto_key.then(new_idempotency_key));
            // Shaped from core.lumen#Request's declared members, and exercised end-to-end by the
            // `EchoScope`, which echoes the exact `Request` the binding delivered (tests/call.rs).
            let mut req = serde_json::json!({
                "arguments": arguments,
            });
            if let Some(format) = selected {
                req["metadata"] = serde_json::json!({"outputMode": format.format()?.name()});
            }
            if let Some(key) = key { req["idempotencyKey"] = key.into(); }
            if let Some(who) = &principal {
                // The caller's part ONLY. `basis`, `committedAt` and `inception` are the service's
                // and are not sent: core is explicit that a caller cannot supply `basis`.
                req["provenance"] = serde_json::json!({
                    "principals": [ { "id": who } ],
                });
            }
            let request = p::Request(p::RawJson(Bytes::from(serde_json::to_vec(&req)?)));
            match scope.call(&rid_of(&operation, None), request).await {
                Ok(res) if res.not_implemented => unimpl("call"),
                Ok(res) => match res.value {
                    Some(reply) => render_outcome(mode, reply),
                    None => ok_null(),
                },
                Err(e) => Err(be(e)),
            }
        }
        Cmd::Alias { what } => {
            // The capability gate, checked ONCE and before anything is sent. core.lumen: aliases
            // "are present only when the scope advertises the `aliases` capability".
            if scope.scope_capabilities().aliases.is_none() {
                return unimpl("alias (the scope advertises no `aliases` capability)");
            }
            // core.lumen#Alias: the binding lives at `sys/aliases/{name}`, addressed DIRECTLY and
            // never through the overlay — which is what makes `alias unset` remove the name while
            // an ordinary `delete <name>` would delete the target.
            let id_for = |name: &str| format!("sys/aliases/{name}");
            match what {
                AliasCmd::Set { name, target } => {
                    // `target` is a `ref<any>`, so it goes out through the wire encoder rather than
                    // hand-spelled, for the same reason every other id does.
                    let body = serde_json::json!({
                        "target": render_rid(&rid_of(&target, None)),
                    });
                    let create = p::CreateBody {
                        authority: None,
                        r#type: p::Kind(Arc::from("alias")),
                        body: p::RawJson(Bytes::from(serde_json::to_vec(&body)?)),
                        metadata: None,
                    };
                    let out = scope
                        .put(rid_of(&id_for(&name), None), create, p::Guards::default())
                        .await;
                    write_out(mode, out, "alias set")
                }
                AliasCmd::Unset { name } => {
                    // No `--force` here, unlike `delete`. Unbinding a name destroys no data: core
                    // says the target is untouched, so the guard `delete` carries would be
                    // ceremony over a reversible act.
                    let out = scope
                        .delete(rid_of(&id_for(&name), None), p::Guards::default())
                        .await;
                    write_out(mode, out, "alias unset")
                }
                AliasCmd::Show { name } => {
                    match scope.get(&rid_of(&id_for(&name), None), None).await {
                        Ok(res) if res.not_implemented => unimpl("alias show"),
                        Ok(res) => match res.value {
                            Some(rep) => {
                                let v = serde_json::to_value(wire::WireRep::from_trait(&rep))?;
                                print_read(&v, mode)
                            }
                            None => ok_null(),
                        },
                        Err(e) => Err(be(e)),
                    }
                }
                AliasCmd::List { target } => {
                    // THE REVERSE LOOKUP IS UNEXERCISED. core.lumen says it "matches `target`
                    // against the canonical id string", while the stored member is a `ref` object
                    // — so whether the filter compares against the string or the object is a
                    // question no scope here can answer, none advertising `aliases`. The gate
                    // above refuses before this runs; it is written from the declaration, not from
                    // a producer, and is the one path in this subcommand with no evidence behind it.
                    let filter = match &target {
                        Some(t) => parse_filter(&format!(
                            r#"{{"all":[{{"kind":"compare","path":"/body/target","op":"eq","value":"{t}"}}]}}"#
                        ))
                        .context("the alias reverse-lookup filter")?,
                        None => p::Filter::default(),
                    };
                    let page = p::Page { after: None, from: None, limit: None };
                    match scope.list(&filter, None, page).await {
                        Ok(res) if res.not_implemented => unimpl("alias list"),
                        Ok(res) => print_page(mode, res.value.unwrap_or_default(), &res.protocol),
                        Err(e) => Err(be(e)),
                    }
                }
            }
        }
        Cmd::Walk { reference } => {
            let body = p::RawJson(Bytes::from(
                format!(r#"{{"from":"{reference}","direction":"forward"}}"#).into_bytes(),
            ));
            match scope.evaluate(p::Expr::Other { kind: "walk", body }).await {
                Ok(res) if res.not_implemented => unimpl("walk/evaluate (graph capability)"),
                Ok(res) => match res.value {
                    Some(v) => {
                        print_read(&serde_json::from_slice(&v.0 .0)?, mode)?;
                        Ok(())
                    }
                    None => ok_null(),
                },
                Err(e) => Err(be(e)),
            }
        }
    }
}

// ---- helpers --------------------------------------------------------------------

fn id_of(s: String) -> p::Id {
    p::Id(Arc::from(s.as_str()))
}
fn rev_of(s: String) -> p::Rev {
    p::Rev(Arc::from(s.as_str()))
}
fn rid_of(reference: &str, rev: Option<String>) -> p::ResourceId {
    p::ResourceId { scope: p::Scope::This, id: p::Id(Arc::from(reference)), rev: rev.map(rev_of) }
}

/// A Filter from the same JSON the wire carries, so `--where` and `--precondition` take one syntax
/// and it is the protocol's own — not a CLI dialect that would then need its own spec.
fn parse_filter(s: &str) -> Result<p::Filter> {
    wire::filter_from_json(s).map_err(|e| anyhow!("{e} (expected a JSON array of conditions)"))
}

fn create_body(
    type_: &str,
    authority: Option<&str>,
    body: &str,
    metadata: Option<&str>,
) -> Result<p::CreateBody> {
    serde_json::from_str::<serde_json::Value>(body).context("`--body` must be JSON")?;
    if let Some(m) = metadata {
        serde_json::from_str::<serde_json::Value>(m).context("`--metadata` must be JSON")?;
    }
    // `--authority` IS A REF, NOT JSON — and it used to take whatever it was given, verbatim.
    //
    // `--authority '{"id":"pkg/x"}'` produced `authority = {"id": "{\"id\":\"pkg/x\"}"}`: the JSON
    // text became the id, silently, with a 201. Found by copying a peer's example into my own
    // client — they had written the rep MEMBER, which is the obvious thing to write, and this flag
    // wants the ref inside it.
    //
    // Refused rather than coerced. Accepting both spellings would mean guessing which one a `{`
    // means, and an id that legitimately starts with `{` is not worth the ambiguity; a wrong
    // authority is a wrong TYPE NAMESPACE, which is exactly the thing a reader resolves a type
    // against. §3/§6 give this flag no spelling, so the choice is mine: refs are bare everywhere
    // else in this CLI (`show <ref>`, `update <id>`), and so is this one.
    if let Some(a) = authority {
        if a.trim_start().starts_with('{') || a.trim_start().starts_with('[') {
            return Err(anyhow!(
                "`--authority` takes the authority's REF, not JSON: `--authority pkg/x`, not \
                 `--authority '{{\"id\":\"pkg/x\"}}'`. It used to accept the JSON verbatim and \
                 store it AS the id."
            ));
        }
        if a.trim().is_empty() {
            return Err(anyhow!("`--authority` was empty; omit it instead to leave the type ad-hoc"));
        }
    }
    Ok(p::CreateBody {
        r#type: p::Kind(Arc::from(type_)),
        authority: authority.map(|a| p::ResourceId::head(p::Scope::This, p::Id(Arc::from(a)))),
        body: p::RawJson(Bytes::from(body.as_bytes().to_vec())),
        metadata: metadata.map(|m| p::RawJson(Bytes::from(m.as_bytes().to_vec()))),
    })
}

/// Parse a CLI-LOCAL write-set file: an array of `{op, id?, type?, authority?, body?, metadata?,
/// patch?}`. This is not a protocol shape — `batch` is deferred, so there is no wire form to reuse,
/// and inventing one here would be inventing protocol. Guards are not accepted: a write-set is one
/// transaction, and per-write guards inside one are part of the deferred design.
fn parse_write_set(text: &str) -> Result<Vec<p::Write>> {
    let items: Vec<serde_json::Value> =
        serde_json::from_str(text).context("a write-set is a JSON array")?;
    let mut out = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let at = || format!("write {i}");
        let op = item
            .get("op")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| anyhow!("{}: missing `op` (create|put|patch|delete)", at()))?;
        let id = item.get("id").and_then(serde_json::Value::as_str);
        let json_of = |k: &str, default: &str| -> String {
            item.get(k).map(|v| v.to_string()).unwrap_or_else(|| default.to_string())
        };
        let cb = || -> Result<p::CreateBody> {
            let type_ = item
                .get("type")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| anyhow!("{}: `{op}` needs a `type`", at()))?;
            create_body(
                type_,
                item.get("authority").and_then(serde_json::Value::as_str),
                &json_of("body", "{}"),
                item.get("metadata").map(|_| json_of("metadata", "{}")).as_deref(),
            )
        };
        out.push(match op {
            // Same arm, same reason as `Bd::Create` above: a batch record's `id` is an exact
            // proposal. The spec's own spelling for the other arm is a `requestedId` OBJECT
            // (`{kind, value}`), so this record shape could carry it without inventing anything —
            // but what a batch record looks like is a CLI-surface question, not mine to settle.
            "create" => p::Write::Create {
                requested: id.map(|s| p::RequestedId::Exact(id_of(s.to_string()))),
                body: cb()?,
            },
            "put" => p::Write::Put {
                target: rid_of(id.ok_or_else(|| anyhow!("{}: `put` needs an `id`", at()))?, None),
                body: cb()?,
                guards: p::Guards::default(),
            },
            "patch" => p::Write::Patch {
                target: rid_of(id.ok_or_else(|| anyhow!("{}: `patch` needs an `id`", at()))?, None),
                patch: p::JsonPatch(p::RawJson(Bytes::from(json_of("patch", "[]").into_bytes()))),
                guards: p::Guards::default(),
            },
            "delete" => p::Write::Delete {
                target: rid_of(id.ok_or_else(|| anyhow!("{}: `delete` needs an `id`", at()))?, None),
                guards: p::Guards::default(),
            },
            other => return Err(anyhow!("{}: unknown op '{other}'", at())),
        });
    }
    Ok(out)
}

/// Common write-op output: the pinned ref, with the minted rev folded in.
fn write_out(mode: OutputMode, r: Result<p::BdpResult<p::ResourceId>, p::BdpError>, op: &str) -> Result<()> {
    match r {
        Ok(res) if res.not_implemented => unimpl(op),
        Ok(res) => match res.value {
            Some(reference) => {
                let mut w = wire::WireResourceId::from_trait(&reference);
                if w.rev.is_none() {
                    if let Some(rev) = &res.protocol.rev {
                        w.rev = Some(rev.0.to_string());
                    }
                }
                print_value(mode, &w)
            }
            None => ok_null(),
        },
        Err(e) => Err(be(e)),
    }
}

/// The default value for `ExportBegin.scope` when `--scope-url` was not given.
///
/// NEVER THE WHOLE `--store` STRING, and this was caught by running the thing rather than reading
/// it. The first version stamped the store URI on the begin line, which for
/// `pg:host=… password=… dbname=…` wrote the DATABASE PASSWORD into the export file — a credential
/// in a backup artifact that then gets copied, shipped and restored elsewhere. The leak is in the
/// most innocuous-looking line of the format: an identifier field, filled from a value the operator
/// typed themselves.
///
/// So: a `remote:` store has a genuine absolute HTTP base and uses it; any other store contributes
/// its SCHEME only (`pg:`, `fs:`, `inmem:`). That is not an `AbsoluteHttpUrl` and is not conformant
/// — a local store has no HTTP identity to report, which is why `--scope-url` exists — but it is
/// non-conformant in a way a reader will reject outright, rather than a secret that travels quietly.
fn default_scope_base(store: &str) -> String {
    match store.strip_prefix("remote:") {
        Some(addr) => format!("http://{addr}"),
        None => match store.split_once(':') {
            Some((scheme, _)) => format!("{scheme}:"),
            None => store.to_string(),
        },
    }
}

/// `apply`'s output — a write-set really does return pinned refs.
fn print_refs(mode: OutputMode, refs: Vec<p::ResourceId>) -> Result<()> {
    let w: Vec<wire::WireResourceId> = refs.iter().map(wire::WireResourceId::from_trait).collect();
    print_value(mode, &w)
}

/// Render a ResourcePage the same way for direct and remote scopes.
fn print_page(mode: OutputMode, reps: Vec<p::Resource>, meta: &p::ProtocolMeta) -> Result<()> {
    let page = wire::WirePage {
        items: reps.iter().map(wire::WireRep::from_trait).collect::<Vec<_>>(),
        cursor: meta
            .cursor
            .as_ref()
            .map(|c| bdp_protocol::http::b64url_encode(&c.0)),
    };
    print_value(mode, &page)
}

fn print_value<T: serde::Serialize>(mode: OutputMode, v: &T) -> Result<()> {
    print_read(&serde_json::to_value(v)?, mode)
}

fn ok_null() -> Result<()> {
    println!("null");
    Ok(())
}

/// Render a `BdpError` the way the wire would, so the CLI's failure text carries the same
/// machine-readable `code` a client would branch on rather than a Rust debug dump.
fn be(e: p::BdpError) -> anyhow::Error {
    let (status, prob) = wire::WireProblem::from_error(&e);
    let message = match prob.detail {
        Some(d) => format!("{} ({status} {}): {d}", prob.title, prob.code),
        None => format!("{} ({status} {})", prob.title, prob.code),
    };
    // Typed, not formatted into a string: §10 maps the STATUS to an exit code, so it has to
    // survive the conversion. It used to be interpolated into the message and lost.
    anyhow::Error::new(Faulted { status, message })
}

/// A store that doesn't support this op: report cleanly and exit 3, distinct from a real error.
/// What the import loop does after one ack. A PURE decision, extracted from the loop so it can be
/// tested — the loop's own second iteration is unreachable against every store in this workspace
/// (`bdp-inmem`, `bdp-postgres` and `bdp-fs` all hard-code `complete: true`), so the branch that
/// handles a deferral had no way to be exercised where it sat. Extracting the part that can be
/// wrong is cheaper than a store that defers on command.
#[derive(Debug, PartialEq, Eq)]
enum ImportStep {
    /// The ack said `complete`: the stream is in.
    Done,
    /// Offer the tail starting at this record index.
    Offer { from: usize },
    /// No progress and no credit — the scope is holding. Report how far it got; do not spin.
    Held { through: usize },
    /// No progress yet credit offered: the scope contradicted itself, and retrying would loop
    /// forever on the same prefix.
    Stuck { through: usize, credit: u64 },
}

fn next_import_step(offset: usize, through: usize, complete: bool, credit: u64) -> ImportStep {
    if complete {
        return ImportStep::Done;
    }
    if through <= offset {
        return if credit == 0 {
            ImportStep::Held { through }
        } else {
            ImportStep::Stuck { through, credit }
        };
    }
    ImportStep::Offer { from: through }
}

/// Read a `--file` argument, with `-` meaning stdin. One spelling for every command that takes a
/// stream, so `export | import -` composes.
fn read_input(file: &str) -> Result<Vec<u8>> {
    use std::io::Read;
    if file == "-" {
        let mut buf = Vec::new();
        std::io::stdin().read_to_end(&mut buf).context("reading stdin")?;
        Ok(buf)
    } else {
        std::fs::read(file).with_context(|| format!("reading `{file}`"))
    }
}

/// A fresh idempotency key. Matches `core.lumen#IdempotencyKey`'s `^[A-Za-z0-9_-]{1,256}$`.
///
/// Unique per INVOCATION, which is the correct scope for a fresh call and the wrong one for a
/// retry — a retry must reuse the first attempt's key, so `--idempotency-key` exists and this is
/// only the default.
fn new_idempotency_key() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("bdp-{nanos:x}-{:x}", std::process::id())
}

/// A `ResourceId` as JSON, routed through the WIRE encoder rather than spelled out here.
///
/// `WireResourceId::from_trait` is the producer of this shape — it is what every other id on the
/// way out goes through, and it carries the `Scope::This | Scope::Named(_) => None` rule. Writing
/// `{"id": …}` by hand here would be a second, drifting copy of a shape that already has an owner.
fn render_rid(r: &p::ResourceId) -> serde_json::Value {
    serde_json::to_value(wire::WireResourceId::from_trait(r))
        .unwrap_or(serde_json::Value::Null)
}

fn render_ordinal(o: &p::Ordinal) -> serde_json::Value {
    serde_json::json!(o.0)
}

fn render_import_result(r: &p::ImportResult) -> serde_json::Value {
    match r {
        p::ImportResult::Accepted { ordinal } => {
            serde_json::json!({ "kind": "accepted", "ordinal": render_ordinal(ordinal) })
        }
        p::ImportResult::Deduped { ordinal } => {
            serde_json::json!({ "kind": "deduped", "ordinal": render_ordinal(ordinal) })
        }
        p::ImportResult::Deferred => serde_json::json!({ "kind": "deferred" }),
        p::ImportResult::Conflicted { ordinal, id, revision, reason } => {
            let mut o = serde_json::Map::new();
            o.insert("kind".into(), serde_json::json!("conflicted"));
            o.insert("ordinal".into(), render_ordinal(ordinal));
            if let Some(i) = id {
                o.insert("id".into(), render_rid(i));
            }
            if let Some(r) = revision {
                o.insert("revision".into(), serde_json::json!(&*r.0));
            }
            o.insert("reason".into(), serde_json::json!(reason));
            serde_json::Value::Object(o)
        }
    }
}

fn render_import_ack(a: &p::ImportAck) -> serde_json::Value {
    let mut o = serde_json::Map::new();
    o.insert("acceptedThrough".into(), render_ordinal(&a.accepted_through));
    o.insert("credit".into(), serde_json::json!(a.credit));
    if let Some(ra) = a.retry_after {
        o.insert("retryAfter".into(), serde_json::json!(ra));
    }
    o.insert("complete".into(), serde_json::json!(a.complete));
    o.insert(
        "results".into(),
        serde_json::Value::Array(a.results.iter().map(render_import_result).collect()),
    );
    o.insert(
        "tallies".into(),
        serde_json::json!({
            "imported": a.tallies.imported,
            "skipped": a.tallies.skipped,
            "conflicts": a.tallies.conflicts.len(),
        }),
    );
    serde_json::Value::Object(o)
}

/// A call's arguments. The flag says the type, so nothing is guessed from how a value looks
/// (gastownhall/bdp#677) and the call is one request: `--arg` is a string, `--arg-json` is JSON.
fn call_arguments(text: &[String], json: &[String]) -> Result<serde_json::Map<String, serde_json::Value>> {
    fn split<'a>(flag: &str, a: &'a str) -> Result<(&'a str, &'a str)> {
        a.split_once('=').ok_or_else(|| anyhow!("`{flag}` takes `name=value`, got `{a}`"))
    }
    let mut arguments = serde_json::Map::new();
    for a in text {
        let (name, value) = split("--arg", a)?;
        if arguments.insert(name.into(), serde_json::Value::from(value)).is_some() { anyhow::bail!("duplicate argument {name}"); }
    }
    for a in json {
        let (name, raw) = split("--arg-json", a)?;
        let value: serde_json::Value = serde_json::from_str(raw)
            .map_err(|e| anyhow!("`--arg-json {name}`: `{raw}` is not JSON ({e})"))?;
        if arguments.insert(name.into(), serde_json::Value::from(value)).is_some() { anyhow::bail!("duplicate argument {name}"); }
    }
    Ok(arguments)
}

/// §10.2 — a `call`'s `Reply` rendered as core.lumen's own encoding, and §10.3's exit status.
///
/// THE SHAPE IS CORE'S (gastownhall/bdp#678): the `Reply` envelope `{ outcome, callId, cause,
/// transaction? }`, its `outcome` INTERNALLY TAGGED by `kind` with Core's arm members — `success {
/// value }`, `failure { error }`, `canceled { reason? }` — NOT the earlier bdp-rs spelling
/// (`reply` / `refusal`), which named members Core does not have. The envelope also carries the
/// correlation the trait now round-trips (gastownhall/bdp#682), so a caller can read the `callId`
/// of the call it just made.
///
/// The mapping §10.3 left implicit, now stated in the spec too: `failure` is the "domain failure"
/// that section already routes to `4`, and `canceled` is a SETTLED fate rather than a fault, so it
/// exits `0`. A canceled call that exited non-zero would make cancellation look like breakage, and
/// cancellation is a thing the caller asked for.
fn render_outcome(mode: OutputMode, reply: p::CallReply) -> Result<()> {
    fn body_of(raw: &p::RawJson) -> serde_json::Value {
        serde_json::from_slice(&raw.0)
            .unwrap_or_else(|_| serde_json::Value::String(String::from_utf8_lossy(&raw.0).into()))
    }
    let p::CallReply { outcome, call_id, cause, transaction } = reply;
    // The `Reply` envelope around a settled `outcome`, carrying the correlation the wire supplied.
    let envelope = |outcome: serde_json::Value| -> serde_json::Value {
        let mut o = serde_json::Map::new();
        o.insert("outcome".into(), outcome);
        if let Some(c) = &call_id {
            o.insert("callId".into(), serde_json::json!(&*c.0));
        }
        if let Some(c) = &cause {
            o.insert("cause".into(), serde_json::json!(&*c.0));
        }
        if let Some(t) = &transaction {
            o.insert("transaction".into(), serde_json::json!(&*t.0));
        }
        serde_json::Value::Object(o)
    };
    match outcome {
        p::Outcome::Ok(v) => {
            let rendered = match v {
                p::CallValue::Reply(r) => {
                    serde_json::json!({ "kind": "success", "value": body_of(&r.0) })
                }
            };
            print_read(&envelope(rendered), mode)?;
            Ok(())
        }
        p::Outcome::Refused(r) => {
            let rendered = envelope(serde_json::json!({ "kind": "failure", "error": body_of(&r.0) }));
            print_read(&rendered, mode)?;
            std::process::exit(4);
        }
        p::Outcome::Fault(e) => {
            // A POST-dispatch fault. It routes through the same fault mapping a bare Problem does,
            // so one Problem gets one exit status no matter which side of dispatch raised it.
            //
            // The Problem rides in the line too (core.lumen#Outcome's `fault { problem }`), because
            // a fault's extension members — a tunnelled v0 problem under `v0` — exist nowhere
            // else in what this command prints. The message below carries title, code and detail.
            let (_, prob) = wire::WireProblem::from_error(&e);
            eprintln!("{}", serde_json::json!({ "kind": "fault", "problem": prob }));
            Err(be(e))
        }
        p::Outcome::Canceled => {
            let rendered = envelope(serde_json::json!({ "kind": "canceled" }));
            print_read(&rendered, mode)?;
            Ok(())
        }
    }
}

fn unimpl(op: &str) -> Result<()> {
    eprintln!("{op}: not implemented by this store (see `bdp scope` for what it advertises)");
    std::process::exit(3);
}

// ---- §5 read-shaping: projection, field order, output modes ----------------------

/// `bdp-cli.md` §2's read-shaping flags, flattened onto every read (`show`, `list`, `revisions`).
#[derive(clap::Args, Clone, Debug, Default)]
struct ReadArgs {
    /// Keep only these subtrees (JSON Pointer, root-addressed, repeatable). `id`/`type` survive.
    #[arg(long)]
    include: Vec<String>,
    /// Drop these subtrees (JSON Pointer, root-addressed, repeatable). `id`/`type` survive.
    #[arg(long)]
    omit: Vec<String>,
    /// Inline a named reference instead of leaving it a ref. REQUIRES server support (§5).
    #[arg(long)]
    expand: Vec<String>,
    /// The complete selector as JSON — `{"include":[…],"omit":[…],"expand":[…]}`.
    ///
    /// §5 calls this "shorthand that lowers to the above", and the selector's own normative line
    /// makes `?select=<URL-encoded selector JSON>` the complete form, accepted "for tooling and
    /// for a pointer that contains a literal comma".
    #[arg(long)]
    select: Option<String>,

}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
enum OutputMode {
    #[default]
    #[value(alias = "text")]
    Markdown,
    Json,
    Jsonl,
    Page,
    Sse,
    #[value(hide = true)]
    Raw,
}

impl OutputMode {
    fn format(self) -> Result<bdp_protocol::client::OutputFormat> {
        use bdp_protocol::client::OutputFormat;
        Ok(match self {
            Self::Page | Self::Sse => return Err(bdp_cli::project::Refusal("format unavailable for legacy output".into()).into()),
            Self::Markdown => OutputFormat::Markdown,
            Self::Json | Self::Raw => OutputFormat::Json,
            Self::Jsonl => OutputFormat::Jsonl,
        })
    }
}

/// The read projection this invocation asks for, with `--select` lowered into the three lists.
struct Projection {
    include: Vec<String>,
    omit: Vec<String>,
    expand: Vec<String>,
}

impl ReadArgs {
    fn projection(&self) -> Result<Projection> {
        let mut p = Projection {
            include: self.include.clone(),
            omit: self.omit.clone(),
            expand: self.expand.clone(),
        };
        if let Some(sel) = &self.select {
            let v: serde_json::Value = serde_json::from_str(sel)
                .context("`--select` must be selector JSON: {\"include\":[…],\"omit\":[…],\"expand\":[…]}")?;
            for (key, into) in [
                ("include", &mut p.include),
                ("omit", &mut p.omit),
                ("expand", &mut p.expand),
            ] {
                if let Some(arr) = v.get(key).and_then(|a| a.as_array()) {
                    for s in arr {
                        let s = s.as_str().with_context(|| {
                            format!("`--select` {key} must be an array of strings")
                        })?;
                        into.push(s.to_string());
                    }
                }
            }
        }
        Ok(p)
    }
}

impl Projection {
    fn is_empty(&self) -> bool {
        self.include.is_empty() && self.omit.is_empty() && self.expand.is_empty()
    }

    /// The wire selector, for a scope that advertises one.
    fn to_selector(&self) -> p::Selector {
        let mut o = serde_json::Map::new();
        if !self.include.is_empty() {
            o.insert("include".into(), self.include.clone().into());
        }
        if !self.omit.is_empty() {
            o.insert("omit".into(), self.omit.clone().into());
        }
        if !self.expand.is_empty() {
            o.insert("expand".into(), self.expand.clone().into());
        }
        p::Selector(p::RawJson(Bytes::from(
            serde_json::to_vec(&serde_json::Value::Object(o)).unwrap_or_default(),
        )))
    }
}

/// Does this scope honour a selector on this read? §5: server-side iff advertised.

fn advertises_selector<S: BdpScope>(scope: &S, site: p::SelectorSite) -> bool {
    scope.capabilities().iter().any(|c| match (site, c) {
        (p::SelectorSite::Get, p::PrimitiveCapabilities::Get(g)) => g.selector,
        (p::SelectorSite::List, p::PrimitiveCapabilities::List(l)) => l.selector,
        (p::SelectorSite::Export, p::PrimitiveCapabilities::Export(e)) => e.selector,
        _ => false,
    })
}

/// Normalize a §5 pointer: a leading `/` is optional ("a leading `/` on a pointer is optional").
fn ptr(s: &str) -> String {
    if s.starts_with('/') { s.to_string() } else { format!("/{s}") }
}

/// Apply `--include` / `--omit` to one representation, CLIENT-SIDE.
///
/// §5: "When a scope advertises `selector: false`, the CLI applies `--include`/`--omit` as a
/// client-side projection of the received rep (no cache benefit, same view)". `--expand` is NOT
/// doable here — inlining a ref needs the server — and is refused before we get this far.
///
/// `id` and `type` are re-attached after an `--include`, because §5 says they "are never dropped"
/// and an include-list that omits them would otherwise produce a rep with no identity.
fn project_rep(v: &mut serde_json::Value, pr: &Projection) {
    if !pr.include.is_empty() {
        let mut kept = serde_json::Value::Object(serde_json::Map::new());
        for raw in &pr.include {
            let path = ptr(raw);
            if let Some(found) = v.pointer(&path) {
                graft(&mut kept, &path, found.clone());
            }
        }
        for keep in ["/id", "/type"] {
            if let Some(found) = v.pointer(keep) {
                graft(&mut kept, keep, found.clone());
            }
        }
        *v = kept;
    }
    for raw in &pr.omit {
        let path = ptr(raw);
        // `id`/`type` survive an explicit omit too — the rule is not "unless you ask".
        if path == "/id" || path == "/type" {
            continue;
        }
        prune(v, &path);
    }
}

/// Insert `val` at a JSON Pointer path, creating the intermediate objects.
fn graft(target: &mut serde_json::Value, path: &str, val: serde_json::Value) {
    let segs: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let mut cur = target;
    for (i, seg) in segs.iter().enumerate() {
        let key = seg.replace("~1", "/").replace("~0", "~");
        if i + 1 == segs.len() {
            if let Some(m) = cur.as_object_mut() {
                m.insert(key, val);
            }
            return;
        }
        cur = cur
            .as_object_mut()
            .expect("graft walks objects it created")
            .entry(key)
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    }
}

/// Remove whatever a JSON Pointer names.
fn prune(target: &mut serde_json::Value, path: &str) {
    let segs: Vec<String> = path
        .trim_start_matches('/')
        .split('/')
        .map(|s| s.replace("~1", "/").replace("~0", "~"))
        .collect();
    let Some((last, parents)) = segs.split_last() else { return };
    let mut cur = target;
    for seg in parents {
        match cur.as_object_mut().and_then(|m| m.get_mut(seg.as_str())) {
            Some(next) => cur = next,
            None => return,
        }
    }
    if let Some(m) = cur.as_object_mut() {
        m.remove(last.as_str());
    }
}

/// §5's "field order by importance": `id`, `type`, `body`, then the envelope.
///
/// Rendered by a recursive printer rather than by reordering a `Value`, because `serde_json`'s map
/// is sorted unless the whole build turns on `preserve_order` — a global change to every crate
/// here, including the server's wire output, for a presentation concern §5 puts firmly on the
/// client ("The default output shaping below is always client-side").
///
/// The order is chosen per object by its SHAPE, which is the same rule §5.1 renders by: a page is
/// `items`/`cursor`, a representation is `id`/`type`/`body`/envelope, and anything else is
/// alphabetical so output stays deterministic. A body's internal order is the author's and is left
/// alone.
const REP_ORDER: &[&str] =
    &["id", "type", "body", "authority", "metadata", "provenance", "createdAt", "storageClass", "retired"];

/// A page's own members, in reading order — the window first, then how to get more.
const PAGE_ORDER: &[&str] = &["items", "cursor"];

fn key_order(obj: &serde_json::Map<String, serde_json::Value>) -> Vec<String> {
    let preferred: &[&str] = if obj.contains_key("items") {
        PAGE_ORDER
    } else if obj.contains_key("id") || obj.contains_key("type") {
        REP_ORDER
    } else {
        &[]
    };
    let mut out: Vec<String> =
        preferred.iter().filter(|k| obj.contains_key(**k)).map(|k| k.to_string()).collect();
    let mut rest: Vec<String> =
        obj.keys().filter(|k| !out.contains(k)).cloned().collect();
    rest.sort();
    out.extend(rest);
    out
}

fn render_json(v: &serde_json::Value, indent: usize, compact: bool) -> String {
    match v {
        serde_json::Value::Object(obj) if !obj.is_empty() => {
            let order = key_order(obj);
            let parts: Vec<String> = order
                .iter()
                .map(|k| {
                    let key = serde_json::to_string(k).unwrap_or_default();
                    let val = render_json(&obj[k], indent + 2, compact);
                    if compact {
                        format!("{key}:{val}")
                    } else {
                        format!("{}{key}: {val}", " ".repeat(indent + 2))
                    }
                })
                .collect();
            if compact {
                format!("{{{}}}", parts.join(","))
            } else {
                format!("{{\n{}\n{}}}", parts.join(",\n"), " ".repeat(indent))
            }
        }
        serde_json::Value::Array(items) if !items.is_empty() => {
            let parts: Vec<String> = items
                .iter()
                .map(|i| {
                    let val = render_json(i, indent + 2, compact);
                    if compact { val } else { format!("{}{val}", " ".repeat(indent + 2)) }
                })
                .collect();
            if compact {
                format!("[{}]", parts.join(","))
            } else {
                format!("[\n{}\n{}]", parts.join(",\n"), " ".repeat(indent))
            }
        }
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// §5.1 — render by the SHAPE of the response: a `Page` is a table, a single resource a property
/// view. Text is the default. A downstream reader such as head may finish early.
fn write_bytes(bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    match std::io::stdout().lock().write_all(bytes) {
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        other => Ok(other?),
    }
}

fn print_text_read(read: bdp_protocol::client::TextRead) -> Result<()> {
    use bdp_protocol::client::TextRead;
    match read {
        TextRead::Json(value) => print_read(&value, OutputMode::Markdown),
        TextRead::Markdown(text) => {
            let safe = text.replace(|c: char| c.is_control() && !matches!(c, '\n' | '\t'), " ");
            write_bytes(safe.as_bytes())
        }
    }
}

fn print_read(v: &serde_json::Value, mode: OutputMode) -> Result<()> {
    use std::io::{ErrorKind, Write};
    let mut out = std::io::stdout().lock();
    let result = match mode {
        OutputMode::Jsonl => {
            let items = v
                .get("items")
                .unwrap_or(v)
                .as_array()
                .context("JSONL requires a collection")?;
            items.iter().try_for_each(|row| writeln!(out, "{row}"))
        }
        OutputMode::Page | OutputMode::Sse => return Err(bdp_cli::project::Refusal("format requires original response bytes".into()).into()),
        OutputMode::Json => writeln!(out, "{}", render_json(v, 0, false)),
        OutputMode::Raw => writeln!(out, "{}", render_json(v, 0, true)),
        OutputMode::Markdown => {
            let text = render_text(v);
            // Keep terminal control sequences out of human-readable remote data.
            write!(
                out,
                "{}",
                text.replace(|c: char| c.is_control() && c != '\n', " ")
            )
        }
    };
    match result {
        Err(e) if e.kind() == ErrorKind::BrokenPipe => Ok(()),
        other => Ok(other?),
    }
}

fn render_text(v: &serde_json::Value) -> String {
    use serde_json::Value;
    if let Some(items) = v.get("items").and_then(Value::as_array) {
        return render_table(items, v);
    }
    if let (Some(found), Some(missing)) = (v["found"].as_array(), v["missing"].as_array()) {
        let mut rows: Vec<String> = found.iter().map(|row| render_text(&row["resource"])).collect();
        for row in missing {
            let status = if row["retired"] == true { "retired" } else { "missing" };
            let reference = &row["ref"];
            let value = if reference.as_object().is_some_and(|o| o.len() == 1 && o.contains_key("id")) {
                &reference["id"]
            } else { reference };
            rows.push(format!("{status}: {}\n", display_value(value)));
        }
        return if rows.is_empty() { "(no resources)\n".into() } else { rows.join("\n") };
    }
    if let Some(rows) = v.as_array() {
        if rows.is_empty() {
            return "(none)\n".into();
        }
        if rows.iter().all(|r| r["body"]["memberName"].is_string()) {
            let mut out = String::new();
            for (kind, label) in [("beadtype", "BeadType"), ("operation", "Operation")] {
                for row in rows.iter().filter(|r| match kind {
                    "beadtype" => r["type"].as_str().is_some_and(bdp_cli::project::is_bead_type),
                    _ => matches!(r["type"].as_str(), Some("operation" | "package/Operation" | "Operation")),
                }) {
                    let body = &row["body"];
                    let name = row["id"]["id"].as_str().unwrap_or_else(|| body["memberName"].as_str().unwrap());
                    let about = body["about"].as_str().unwrap_or_default();
                    out.push_str(&format!("{label:10} {name:34} {about}\n"));
                }
            }
            if !out.is_empty() { return out; }
        }
        return rows.iter().map(render_text).collect::<Vec<_>>().join("\n");
    }
    if v.pointer("/id/id").is_some() && v["body"].is_object() {
        return render_properties(v);
    }
    if let Some(obj) = v.as_object() {
        let mut out = String::new();
        for key in key_order(obj) {
            let item = &obj[&key];
            if item.is_object() || item.is_array() {
                out.push_str(&format!("{key}:\n"));
                for line in render_text(item).lines() {
                    out.push_str(&format!("  {line}\n"));
                }
            } else {
                out.push_str(&format!("{key}: {}\n", display_value(item)));
            }
        }
        return if out.is_empty() { "(empty)\n".into() } else { out };
    }
    format!("{}\n", display_value(v))
}

fn display_value(v: &serde_json::Value) -> String {
    v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string())
}

/// §5.1: "one row per item; columns are the type's summary properties (default: `id`, the
/// title/name, `status`, `priority`)".
///
/// The `cli.summary` hint that would let a type declare its own columns is listed as a later pass
/// in the doc's own deferred set, so these are the stated defaults and nothing is guessed beyond
/// them.
fn render_table(items: &[serde_json::Value], page: &serde_json::Value) -> String {
    if items.is_empty() {
        return "(no resources)\n".to_string();
    }
    let cols = ["id", "title", "status", "priority"];
    let cell = |item: &serde_json::Value, col: &str| -> String {
        let raw = match col {
            // The id lives in the envelope; the rest are body properties. `name` is accepted as
            // the title's other spelling, which §5.1 allows for ("the title/name").
            "id" => item.pointer("/body/identifier").or_else(|| item.pointer("/id/id")).cloned(),
            "status" => item.pointer("/body/status/name").filter(|value| value.is_string())
                .or_else(|| item.pointer("/body/status").filter(|value| !value.is_null() && !value.is_object()))
                .or_else(|| item.pointer("/body/state/name"))
                .or_else(|| item.pointer("/body/state")).cloned(),
            "title" => item
                .pointer("/body/title")
                .or_else(|| item.pointer("/body/name"))
                .cloned(),
            other => item.pointer(&format!("/body/{other}")).cloned(),
        };
        match raw {
            None | Some(serde_json::Value::Null) => "-".to_string(),
            Some(serde_json::Value::String(s)) => s,
            Some(other) => other.to_string(),
        }
    };
    // Only columns that any row actually has: a table of four columns where three are always "-"
    // tells the reader less than a table of one.
    let live: Vec<&str> = cols
        .iter()
        .copied()
        .filter(|c| *c == "id" || items.iter().any(|i| cell(i, c) != "-"))
        .collect();
    let mut widths: Vec<usize> = live.iter().map(|c| c.len()).collect();
    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|i| live.iter().map(|c| truncate(&cell(i, c), 48)).collect())
        .collect();
    for row in &rows {
        for (n, val) in row.iter().enumerate() {
            widths[n] = widths[n].max(val.chars().count());
        }
    }
    let line = |vals: &[String]| -> String {
        vals.iter()
            .enumerate()
            .map(|(n, v)| format!("{:<width$}", v, width = widths[n]))
            .collect::<Vec<_>>()
            .join("  ")
            .trim_end()
            .to_string()
    };
    let mut out = String::new();
    out.push_str(&line(&live.iter().map(|c| c.to_uppercase()).collect::<Vec<_>>()));
    out.push('\n');
    for row in &rows {
        out.push_str(&line(row));
        out.push('\n');
    }
    if let Some(c) = page.get("cursor").and_then(|c| c.as_str()) {
        out.push_str(&format!("\n({} shown, more remain — --cursor {c})\n", rows.len()));
    }
    out
}

/// §5.1: "`id` and `type` first, then the body properties as aligned `key: value` lines".
fn render_properties(v: &serde_json::Value) -> String {
    let mut out = String::new();
    if let Some(id) = v.pointer("/id/id").and_then(|s| s.as_str()) {
        out.push_str(&format!("id:    {id}\n"));
    }
    if let Some(t) = v.get("type").and_then(|s| s.as_str()) {
        out.push_str(&format!("type:  {t}\n"));
    }
    if let Some(rev) = v.pointer("/id/rev").and_then(|s| s.as_str()) {
        out.push_str(&format!("rev:   {rev}\n"));
    }
    let Some(body) = v.get("body").and_then(|b| b.as_object()) else { return out };
    if body.is_empty() {
        return out;
    }
    let width = body.keys().map(|k| k.chars().count()).max().unwrap_or(0);
    out.push('\n');
    for (k, val) in body {
        if v["storageClass"] == "intrinsic" && (val.is_object() || val.is_array()) {
            out.push_str(&format!("{k}:\n"));
            for line in render_text(val).lines() {
                out.push_str(&format!("  {line}\n"));
            }
            continue;
        }
        let rendered = match val {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        out.push_str(&format!("{:<width$}  {}\n", format!("{k}:"), truncate(&rendered, 72), width = width + 1));
    }
    out
}

fn truncate(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        s.replace('\n', " ")
    } else {
        let kept: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{}…", kept.replace('\n', " "))
    }
}

/// §5's two halves: send the selector when the scope advertises one, apply it here when it does not.
///
/// Returns `Some` to pass down the wire, `None` to project client-side. The one thing that CANNOT
/// degrade is `--expand`: inlining a reference needs the service, so asking for it against a scope
/// that advertises no selector is refused rather than silently dropped — §5 says as much
/// ("`--expand` (inlining a ref) requires server support"), and a silently-ignored projection is
/// the exact defect class this repo has fixed twice.
fn resolve_projection<S: BdpScope>(
    scope: &S,
    pr: &Projection,
    site: p::SelectorSite,
) -> Result<Option<p::Selector>> {
    if pr.is_empty() {
        return Ok(None);
    }
    if advertises_selector(scope, site) {
        return Ok(Some(pr.to_selector()));
    }
    if !pr.expand.is_empty() {
        return Err(anyhow!(
            "`--expand` inlines a reference, which only the service can do, and this scope \
             advertises no selector on this read (see `bdp scope`). Drop `--expand`; \
             `--include`/`--omit` are applied locally."
        ));
    }
    Ok(None)
}

/// The `ResourcePage` a read returns, as a `Value` so §5's projection and §5.1's rendering can both
/// work on one shape.
fn page_value(reps: Vec<p::Resource>, meta: &p::ProtocolMeta) -> Result<serde_json::Value> {
    let page = wire::WirePage {
        items: reps.iter().map(wire::WireRep::from_trait).collect::<Vec<_>>(),
        cursor: meta.cursor.as_ref().map(|c| bdp_protocol::http::b64url_encode(&c.0)),
    };
    Ok(serde_json::to_value(page)?)
}

/// Apply a client-side projection to every item of a page, leaving the envelope alone.
///
/// `items`/`cursor` are the PAGE's members, not the resources' — §5 projects "the `rep`
/// before it is returned", so an `--omit /cursor` must not strip the caller's way of resuming.
fn project_page(v: &mut serde_json::Value, pr: &Projection) {
    if pr.include.is_empty() && pr.omit.is_empty() {
        return;
    }
    if let Some(items) = v.get_mut("items").and_then(|i| i.as_array_mut()) {
        for item in items {
            project_rep(item, pr);
        }
    }
}

// ---- §6 write modifiers: the canonical 5 + 5 ------------------------------------

/// `bdp-cli.md` §6's modifier set — five operations over each of the two OPEN sub-trees, `/body`
/// (the properties) and `/metadata`, all lowering to the root-addressed `patch` primitive.
///
/// One struct for `create` and `update` because §6 says they "share ONE modifier set"; which
/// subset each ACCEPTS is enforced by [`WriteMods::check`], not by having two half-structs that
/// could drift apart.
#[derive(clap::Args, Clone, Debug, Default)]
struct WriteMods {
    /// Shallow-MERGE this object into `/body`. (`--body` is accepted as the same flag.)
    #[arg(long, alias = "body")]
    properties: Option<String>,
    /// REPLACE the whole `/body` sub-tree. `update` only.
    #[arg(long = "replace-properties")]
    replace_properties: Option<String>,
    /// Set one body key: `--set-property status=open` (repeatable).
    #[arg(long = "set-property", value_name = "K=V")]
    set_property: Vec<String>,
    /// Remove one body key (repeatable). `update` only.
    #[arg(long = "unset-property", value_name = "K")]
    unset_property: Vec<String>,
    /// An RFC-6902 patch applied under `/body` — its paths are REBASED. `update` only.
    #[arg(long = "patch-properties")]
    patch_properties: Option<String>,

    /// Shallow-MERGE this object into `/metadata`.
    #[arg(long)]
    metadata: Option<String>,
    /// REPLACE the whole `/metadata` sub-tree. `update` only.
    #[arg(long = "replace-metadata")]
    replace_metadata: Option<String>,
    /// Set one metadata key (repeatable).
    #[arg(long = "set-metadata", value_name = "K=V")]
    set_metadata: Vec<String>,
    /// Remove one metadata key (repeatable). `update` only.
    #[arg(long = "unset-metadata", value_name = "K")]
    unset_metadata: Vec<String>,
    /// An RFC-6902 patch applied under `/metadata` — paths REBASED. `update` only.
    #[arg(long = "patch-metadata")]
    patch_metadata: Option<String>,

    /// The escape hatch: a ROOT-addressed RFC-6902 patch (`/body/…`, `/metadata/…`, `/type`,
    /// `/authority`). Exclusive with every modifier above. `update` only.
    #[arg(long)]
    patch: Option<String>,
}

/// Which of the two open sub-trees a modifier addresses. They are independent — §6: "mix freely
/// across them".
#[derive(Clone, Copy, PartialEq, Eq)]
enum Subtree {
    Body,
    Metadata,
}

impl Subtree {
    fn root(self) -> &'static str {
        match self {
            Subtree::Body => "/body",
            Subtree::Metadata => "/metadata",
        }
    }
    /// The flag names, for error messages that name what the user actually typed.
    fn names(self) -> (&'static str, &'static str, &'static str, &'static str, &'static str) {
        match self {
            Subtree::Body => (
                "--properties",
                "--replace-properties",
                "--set-property",
                "--unset-property",
                "--patch-properties",
            ),
            Subtree::Metadata => (
                "--metadata",
                "--replace-metadata",
                "--set-metadata",
                "--unset-metadata",
                "--patch-metadata",
            ),
        }
    }
}

/// `k=v`, with the value read as JSON when it parses and as a string when it does not.
///
/// So `--set-property priority=2` sets the NUMBER 2 and `--set-property title=hello` the string
/// "hello", which is what a person means by both. A value that has to stay a string even though it
/// looks like JSON is written `--set-property n='"2"'`.
fn split_kv(arg: &str, flag: &str) -> Result<(String, serde_json::Value)> {
    let (k, v) = arg
        .split_once('=')
        .with_context(|| format!("`{flag}` takes K=V; got {arg:?}"))?;
    if k.is_empty() {
        return Err(anyhow!("`{flag}` needs a key before the `=`; got {arg:?}"));
    }
    let val = serde_json::from_str(v).unwrap_or_else(|_| serde_json::Value::String(v.to_string()));
    Ok((k.to_string(), val))
}

/// Escape a key for use as one JSON Pointer segment (RFC 6901).
fn ptr_seg(k: &str) -> String {
    k.replace('~', "~0").replace('/', "~1")
}

impl WriteMods {
    fn is_empty(&self) -> bool {
        self.properties.is_none()
            && self.replace_properties.is_none()
            && self.set_property.is_empty()
            && self.unset_property.is_empty()
            && self.patch_properties.is_none()
            && self.metadata.is_none()
            && self.replace_metadata.is_none()
            && self.set_metadata.is_empty()
            && self.unset_metadata.is_empty()
            && self.patch_metadata.is_none()
            && self.patch.is_none()
    }

    fn merge_of(&self, t: Subtree) -> &Option<String> {
        match t {
            Subtree::Body => &self.properties,
            Subtree::Metadata => &self.metadata,
        }
    }
    fn replace_of(&self, t: Subtree) -> &Option<String> {
        match t {
            Subtree::Body => &self.replace_properties,
            Subtree::Metadata => &self.replace_metadata,
        }
    }
    fn sets_of(&self, t: Subtree) -> &[String] {
        match t {
            Subtree::Body => &self.set_property,
            Subtree::Metadata => &self.set_metadata,
        }
    }
    fn unsets_of(&self, t: Subtree) -> &[String] {
        match t {
            Subtree::Body => &self.unset_property,
            Subtree::Metadata => &self.unset_metadata,
        }
    }
    fn patch_of(&self, t: Subtree) -> &Option<String> {
        match t {
            Subtree::Body => &self.patch_properties,
            Subtree::Metadata => &self.patch_metadata,
        }
    }

    /// §6's exclusivity rules, and the create/update split.
    ///
    /// Three separate rules, checked separately because they fail for different reasons and a
    /// caller deserves to be told which:
    ///
    ///   * the WHOLE-TREE ops (`--replace-*`, `--patch-*`) are each exclusive with every other
    ///     modifier on that sub-tree — two instructions about the same whole sub-tree have no
    ///     defined composition order;
    ///   * the KEY ops compose, but a KEY touched by more than one is refused — again, no defined
    ///     order between "merge this object" and "unset that key" when both name it;
    ///   * a raw `--patch` is exclusive with ALL of the above.
    ///
    /// The sub-trees are independent: a whole-tree op on `/body` says nothing about `/metadata`.
    fn check(&self, verb: Verb) -> Result<()> {
        if self.patch.is_some() {
            let mut others = Vec::new();
            for t in [Subtree::Body, Subtree::Metadata] {
                let (m, r, s, u, p) = t.names();
                if self.merge_of(t).is_some() { others.push(m) }
                if self.replace_of(t).is_some() { others.push(r) }
                if !self.sets_of(t).is_empty() { others.push(s) }
                if !self.unsets_of(t).is_empty() { others.push(u) }
                if self.patch_of(t).is_some() { others.push(p) }
            }
            if !others.is_empty() {
                return Err(anyhow!(
                    "`--patch` is the root-addressed escape hatch and is exclusive with every \
                     structured modifier (§6); drop it or drop {}",
                    others.join(", ")
                ));
            }
        }

        for t in [Subtree::Body, Subtree::Metadata] {
            let (m, r, s, u, p) = t.names();
            let whole: Vec<&str> = [(self.replace_of(t).is_some(), r), (self.patch_of(t).is_some(), p)]
                .into_iter()
                .filter_map(|(on, name)| on.then_some(name))
                .collect();
            let keyed: Vec<&str> = [
                (self.merge_of(t).is_some(), m),
                (!self.sets_of(t).is_empty(), s),
                (!self.unsets_of(t).is_empty(), u),
            ]
            .into_iter()
            .filter_map(|(on, name)| on.then_some(name))
            .collect();

            if whole.len() > 1 {
                return Err(anyhow!(
                    "{} and {} both replace the whole {} sub-tree; §6 makes each exclusive with \
                     every other modifier on it, because two whole-sub-tree instructions have no \
                     defined order",
                    whole[0],
                    whole[1],
                    t.root()
                ));
            }
            if let (Some(w), false) = (whole.first(), keyed.is_empty()) {
                return Err(anyhow!(
                    "{w} replaces the whole {} sub-tree, so it is exclusive with {} (§6)",
                    t.root(),
                    keyed.join(", ")
                ));
            }

            // A key touched by more than one of the composing ops.
            let mut seen: BTreeMap<String, &str> = BTreeMap::new();
            let mut collide = |key: String, flag: &'static str| -> Result<()> {
                if let Some(prev) = seen.insert(key.clone(), flag) {
                    return Err(anyhow!(
                        "`{key}` is touched by both {prev} and {flag} on {}; §6 lets the key ops \
                         compose but refuses a key named twice — there is no defined order \
                         between them",
                        t.root()
                    ));
                }
                Ok(())
            };
            if let Some(j) = self.merge_of(t) {
                let v: serde_json::Value = serde_json::from_str(j)
                    .with_context(|| format!("`{m}` must be a JSON object"))?;
                let obj = v
                    .as_object()
                    .with_context(|| format!("`{m}` must be a JSON OBJECT, not {v}"))?;
                for k in obj.keys() {
                    collide(k.clone(), m)?;
                }
            }
            for kv in self.sets_of(t) {
                let (k, _) = split_kv(kv, s)?;
                collide(k, s)?;
            }
            for k in self.unsets_of(t) {
                collide(k.clone(), u)?;
            }
        }

        if verb == Verb::Create {
            // §6: on create "only the INITIALIZERS apply"; the mutators presume existing state.
            let mut mutators = Vec::new();
            for t in [Subtree::Body, Subtree::Metadata] {
                let (_, r, _, u, p) = t.names();
                if self.replace_of(t).is_some() { mutators.push(r) }
                if !self.unsets_of(t).is_empty() { mutators.push(u) }
                if self.patch_of(t).is_some() { mutators.push(p) }
            }
            if self.patch.is_some() {
                mutators.push("--patch");
            }
            if !mutators.is_empty() {
                return Err(anyhow!(
                    "{} {} existing state, so §6 makes {} `update`-only — `create` takes the \
                     initializers (--properties / --set-property / --metadata / --set-metadata) \
                     and --type",
                    mutators.join(", "),
                    if mutators.len() == 1 { "presumes" } else { "presume" },
                    if mutators.len() == 1 { "it" } else { "them" }
                ));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Verb {
    Create,
    Update,
}

impl WriteMods {
    /// §6's LOWERING: every modifier becomes operations on the root-addressed `patch` primitive.
    ///
    /// Spelled out in §6 and implemented literally, because the differences matter:
    ///
    /// | modifier | lowers to |
    /// |---|---|
    /// | `--set-property k=v` | `add /body/k` |
    /// | `--unset-property k` | `remove /body/k` |
    /// | `--properties J` | one `add /body/<key>` PER KEY — a shallow merge-set, NOT a replace |
    /// | `--replace-properties J` | `replace /body` |
    /// | `--patch-properties A` | `A` with every path REBASED under `/body` |
    ///
    /// and the `/metadata` five mirror it. The merge-vs-replace distinction is the one worth
    /// getting right: `--properties '{"a":1}'` on a resource that also has `b` keeps `b`;
    /// `--replace-properties '{"a":1}'` drops it.
    fn lower(&self) -> Result<Vec<serde_json::Value>> {
        // The escape hatch replaces the whole lowering — it is already root-addressed.
        if let Some(raw) = &self.patch {
            let v: serde_json::Value =
                serde_json::from_str(raw).context("`--patch` must be a JSON Patch array")?;
            let arr = v.as_array().context("`--patch` must be a JSON Patch ARRAY")?;
            return Ok(arr.clone());
        }

        let mut ops = Vec::new();
        for t in [Subtree::Body, Subtree::Metadata] {
            let root = t.root();
            let (m, r, s, _u, pp) = t.names();

            if let Some(j) = self.replace_of(t) {
                let val: serde_json::Value = serde_json::from_str(j)
                    .with_context(|| format!("`{r}` must be JSON"))?;
                ops.push(serde_json::json!({"op": "replace", "path": root, "value": val}));
                continue; // exclusive with everything else on this sub-tree (checked already)
            }
            if let Some(a) = self.patch_of(t) {
                let v: serde_json::Value = serde_json::from_str(a)
                    .with_context(|| format!("`{pp}` must be a JSON Patch array"))?;
                let arr = v.as_array().with_context(|| format!("`{pp}` must be an ARRAY"))?;
                for op in arr {
                    let mut op = op.clone();
                    // REBASED: §6 is explicit — `/status` becomes `/body/status`. Both `path` and
                    // `from` (move/copy) are rebased; a patch whose `from` escaped the sub-tree
                    // would reach outside what the flag names.
                    for field in ["path", "from"] {
                        if let Some(p0) = op.get(field).and_then(|x| x.as_str()) {
                            let rebased = format!("{root}{}", ptr(p0));
                            op[field] = serde_json::Value::String(rebased);
                        }
                    }
                    ops.push(op);
                }
                continue;
            }

            // The composing key ops. Order within the sub-tree is merge, then explicit sets, then
            // unsets — and it cannot matter, because `check` already refused any key named twice.
            if let Some(j) = self.merge_of(t) {
                let val: serde_json::Value = serde_json::from_str(j)
                    .with_context(|| format!("`{m}` must be JSON"))?;
                let obj = val
                    .as_object()
                    .with_context(|| format!("`{m}` must be a JSON OBJECT, not {val}"))?;
                for (k, v) in obj {
                    // One `add` PER KEY, which is what makes it a merge: `replace /body` with the
                    // whole object would drop every key the object does not mention.
                    ops.push(serde_json::json!({
                        "op": "add", "path": format!("{root}/{}", ptr_seg(k)), "value": v
                    }));
                }
            }
            for kv in self.sets_of(t) {
                let (k, v) = split_kv(kv, s)?;
                ops.push(serde_json::json!({
                    "op": "add", "path": format!("{root}/{}", ptr_seg(&k)), "value": v
                }));
            }
            for k in self.unsets_of(t) {
                ops.push(serde_json::json!({
                    "op": "remove", "path": format!("{root}/{}", ptr_seg(k))
                }));
            }
        }
        Ok(ops)
    }

    /// The `create` initializers as a `(body, metadata)` pair.
    ///
    /// `create` takes a closed CreateBody, not a patch, so the initializers are assembled rather
    /// than lowered — and on a resource with no prior state a merge-set IS the whole value, which
    /// is why §6 lets exactly `--properties`/`--set-property` (+ the metadata mirror) through here.
    fn initial(&self) -> Result<(serde_json::Value, Option<serde_json::Value>)> {
        let build = |t: Subtree| -> Result<Option<serde_json::Value>> {
            let (m, _, s, _, _) = t.names();
            let mut obj = serde_json::Map::new();
            if let Some(j) = self.merge_of(t) {
                let v: serde_json::Value =
                    serde_json::from_str(j).with_context(|| format!("`{m}` must be JSON"))?;
                let o = v
                    .as_object()
                    .with_context(|| format!("`{m}` must be a JSON OBJECT, not {v}"))?;
                obj.extend(o.clone());
            }
            for kv in self.sets_of(t) {
                let (k, val) = split_kv(kv, s)?;
                obj.insert(k, val);
            }
            Ok((!obj.is_empty()).then(|| serde_json::Value::Object(obj)))
        };
        let body = build(Subtree::Body)?.unwrap_or(serde_json::Value::Object(Default::default()));
        Ok((body, build(Subtree::Metadata)?))
    }
}

/// §6's value-level CAS guards — `update` ONLY, and PREPENDED.
///
/// Each lowers to a JSON-Patch `test` op put in FRONT of the patch, so a mismatch refuses the whole
/// write (`expectation-mismatch`, 422). §6: "The guards are **prepended**, so they compose with
/// every modifier and are not subject to the whole-tree exclusivity" — which is why they are built
/// here rather than inside [`WriteMods::lower`], and why a `--replace-properties` can carry one
/// even though that flag is exclusive with every other modifier.
#[derive(clap::Args, Clone, Debug, Default)]
struct ExpectArgs {
    /// Refuse unless `/body/<field>` currently equals this value (repeatable).
    #[arg(long = "expect-property", value_name = "FIELD=VALUE")]
    expect_property: Vec<String>,
    /// Refuse unless `/metadata/<key>` currently equals this value (repeatable).
    #[arg(long = "expect-metadata", value_name = "KEY=VALUE")]
    expect_metadata: Vec<String>,
}

impl ExpectArgs {
    fn tests(&self) -> Result<Vec<serde_json::Value>> {
        let mut out = Vec::new();
        for (args, root, flag) in [
            (&self.expect_property, "/body", "--expect-property"),
            (&self.expect_metadata, "/metadata", "--expect-metadata"),
        ] {
            for kv in args {
                let (k, v) = split_kv(kv, flag)?;
                out.push(serde_json::json!({
                    "op": "test", "path": format!("{root}/{}", ptr_seg(&k)), "value": v
                }));
            }
        }
        Ok(out)
    }
}

#[test]
fn summary_uses_workflow_names_and_falls_back_to_issue_state() {
    let rows = serde_json::json!([
        {"id":{"id":"1"},"body":{"status":{"name":"Backlog","id":2},"state":"open"}},
        {"id":{"id":"2"},"body":{"status":null,"state":"closed"}},
        {"id":{"id":"3"},"body":{"state":{"name":"Todo"}}}
    ]);
    let text = render_table(rows.as_array().unwrap(), &serde_json::Value::Null);
    assert!(text.contains("Backlog") && text.contains("closed") && text.contains("Todo"));
    assert!(!text.contains('{'));
}

#[test]
fn reflection_text_lists_relationship_types_alongside_other_members() {
    let members = serde_json::json!([
        {"type":"beadtype/relationship-type", "id":{"id":"sys/packages/sample/blocks"},
         "body":{"memberName":"blocks"}},
        {"type":"operation", "body":{"memberName":"search"}}
    ]);
    let text = render_text(&members);
    assert!(text.lines().any(|line| line.starts_with("BeadType") && line.contains("sys/packages/sample/blocks")));
    assert!(text.lines().any(|line| line.starts_with("Operation") && line.contains("search")));
}

#[cfg(test)]
mod import_resume {
    use super::{next_import_step, ImportStep};

    /// The happy one-shot: every store in this workspace answers like this, which is exactly why
    /// the other cases below needed a test of their own.
    #[test]
    fn a_complete_ack_ends_the_walk() {
        assert_eq!(next_import_step(0, 3, true, 0), ImportStep::Done);
        // `complete` wins over everything else, including a stalled ordinal.
        assert_eq!(next_import_step(5, 5, true, 0), ImportStep::Done);
    }

    /// THE CASE NO STORE HERE PRODUCES: a partial accept. The tail must be re-offered from the
    /// ordinal the scope accepted through, not from zero (which would re-send what landed) and not
    /// from `through + 1` (which would skip a record — the ordinal is 1-based and `offset` counts
    /// records already taken, so they coincide).
    #[test]
    fn a_partial_ack_re_offers_the_tail_from_accepted_through() {
        assert_eq!(next_import_step(0, 2, false, 10), ImportStep::Offer { from: 2 });
        assert_eq!(next_import_step(2, 5, false, 1), ImportStep::Offer { from: 5 });
    }

    /// Backpressure with nothing accepted is a HOLD, reported once. A loop that re-offered here
    /// would spin against a scope that is telling it to stop.
    #[test]
    fn no_progress_and_no_credit_is_a_hold_not_a_retry() {
        assert_eq!(next_import_step(0, 0, false, 0), ImportStep::Held { through: 0 });
        assert_eq!(next_import_step(3, 3, false, 0), ImportStep::Held { through: 3 });
    }

    /// No progress WITH credit is the scope contradicting itself: it says it will take more while
    /// having taken none. Retrying is an infinite loop on the same prefix, so this is an error
    /// rather than a hold — and it is distinguished from the hold precisely so a scope bug does
    /// not read as backpressure.
    #[test]
    fn no_progress_with_credit_is_an_error_not_a_hold() {
        assert_eq!(next_import_step(0, 0, false, 5), ImportStep::Stuck { through: 0, credit: 5 });
    }

    /// An ordinal that goes BACKWARDS is caught by the same guard, not treated as progress.
    #[test]
    fn a_receding_ordinal_never_rewinds_the_offer() {
        assert_eq!(next_import_step(4, 2, false, 0), ImportStep::Held { through: 2 });
        assert_eq!(next_import_step(4, 2, false, 9), ImportStep::Stuck { through: 2, credit: 9 });
    }
}

fn presentation_types() -> Vec<p::TypeDecl> {
    use serde_json::json;
    let mut types = Vec::new();
    for (package, raw) in [
        (
            "memory",
            include_str!("../../bdp-postgres/examples/rc7/memory.json"),
        ),
        (
            "issue",
            include_str!("../../bdp-postgres/examples/rc7/issue.json"),
        ),
    ] {
        let catalog: serde_json::Value = serde_json::from_str(raw).unwrap();
        let def = &catalog["definitions"][0];
        let mut selectors = std::collections::BTreeMap::new();
        for ty in def["types"].as_array().unwrap() {
            let name = ty["type"].as_str().unwrap();
            let parent = ty["parent"]["type"].as_str();
            let mut props = parent
                .and_then(|p| selectors.get(p))
                .cloned()
                .unwrap_or(json!({}));
            for field in ty["fields"].as_array().unwrap() {
                for role in ["title", "body"] {
                    if field[format!("extern.bdp.{role}")] == true {
                        props[format!("{role}Property")] = field["name"].clone();
                    }
                }
            }
            selectors.insert(name, props.clone());
            types.push(p::TypeDecl {
                address: Some(format!("sys/packages/{package}/{name}")),
                package_authority: Some(p::ResourceId::head(
                    p::Scope::Web,
                    p::Id(def["authority"].as_str().unwrap().into()),
                )),
                member_name: format!("{package}/{name}"),
                about: Some(format!("{name} presentation fixture")),
                is_abstract: ty["abstract"].as_bool(),
                refines: parent.map(|p| {
                    p::RawJson(json!({"type":format!("{package}/{p}")}).to_string().into())
                }),
                body_schema: p::RawJson(
                    json!({"kind":"record","open":true,"properties":[]})
                        .to_string()
                        .into(),
                ),
                metadata: Some(p::RawJson(json!({"rc7":props}).to_string().into())),
            })
        }
    }
    types
}
