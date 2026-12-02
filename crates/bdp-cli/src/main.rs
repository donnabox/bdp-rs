//! `bdp` — a hand-driving CLI facade over the shared `BdpScope` trait, at v0.2.3.
//!
//! Sibling to the HTTP facade (`bdp-protocol`): same trait, different front end. A `--store` flag
//! picks what to drive, and every verb maps to a trait primitive. Output is the JSON wire
//! representation (reusing `bdp-protocol`'s DTOs), so what the CLI prints is byte-for-byte what the
//! HTTP facade would return — one less place for the two front ends to drift.
//!
//! STORES: `inmem:` | `fs:<path>` | `pg[:<conn>]` | `remote:<host:port>`. The last one is new and is
//! the point of the binding being real: `remote:` drives a BDP SERVICE over HTTP through
//! `RemoteScope`, which is itself a `BdpScope`, so every command below works against a remote scope
//! unchanged. `terminus:` is gone from this list — that backend is another lane and still pre-0.2.2;
//! it will come back when it is ported.
//!
//! An op a store does not support surfaces as "not implemented" and exits 3 — distinct from a real
//! error (exit 1), because "this store doesn't do that" is a different thing for a script to handle
//! than "that went wrong". Each backend declares its set via `capabilities()`, which `caps` prints.
//!
//! NAMING, left alone deliberately: the binary is still `bdp` with the bead CLI under `bdp bd`.
//! The anointed client is to be `bdp`, but the CLI surface is an in-flight design owned by another
//! lane, so renaming it here would be this lane deciding someone else's question.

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
#[command(name = "bdp", about = "Drive a BdpScope backend by hand (CLI facade over the BDP trait)")]
struct Cli {
    /// The target scope, by URI — `bdp-cli.md` §1. BDP addresses SCOPES, not transports, so this
    /// is the only spec-blessed name for it; there is deliberately no `--server`/`--service` alias.
    #[arg(long, global = true)]
    scope: Option<String>,
    /// A LOCAL backend to drive directly: `inmem:` | `fs:<path>` | `pg[:<conn>]` | `remote:<uri>`.
    ///
    /// AN EXTENSION, not part of the CLI spec, and named differently on purpose. §1 resolves a
    /// scope by URI, which presupposes something serving it; this drives a store with no service in
    /// front of it, which is how the backends get exercised by hand and what `bdp serve` serves.
    /// `remote:<uri>` is the overlap — that IS a scope URI, and `--scope` is the better spelling
    /// for it.
    ///
    /// It wins over `--scope` when both are given, because it is the more specific instruction:
    /// "drive exactly this store". Scripts and every test in this crate pass it explicitly, so
    /// nothing they do depends on what the machine happens to be connected to.
    #[arg(long, global = true)]
    store: Option<String>,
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

fn read_connection() -> Option<Connection> {
    let p = connection_path().ok()?;
    let text = std::fs::read_to_string(p).ok()?;
    serde_json::from_str(&text).ok()
}

/// Resolve the target, `bdp-cli.md` §1:
///
/// ```text
/// --scope <uri>  ›  $BDP_SCOPE  ›  the saved default (bdp connect <uri>)  ›  http://127.0.0.1:8787
/// ```
///
/// `--store` sits AHEAD of all of it, as the more specific instruction ("drive exactly this
/// store"), and is this CLI's own extension — §1 knows only scope URIs. The §1 fallback is a
/// SERVICE URL, not a local directory: the old default was `fs:./bdp-store`, which silently made
/// every unconfigured invocation create a store in the working directory instead of talking to the
/// scope the spec says to assume.
fn resolve_target(scope_flag: &Option<String>, store_flag: &Option<String>) -> String {
    if let Some(s) = store_flag {
        return s.clone();
    }
    if let Some(s) = scope_flag {
        return store_spelling(s);
    }
    if let Ok(s) = std::env::var("BDP_SCOPE") {
        if !s.trim().is_empty() {
            return store_spelling(s.trim());
        }
    }
    if let Some(c) = read_connection() {
        return c.store;
    }
    store_spelling(DEFAULT_SCOPE)
}

/// §1's final fallback. A service URL, not a path.
const DEFAULT_SCOPE: &str = "http://127.0.0.1:8787";

/// Normalize what a person types into a `--store` spelling.
///
/// A bare `https://…` or `host:port` means a remote scope — `bdp connect https://x` should not
/// require the user to know the `remote:` prefix, which is an internal spelling of this CLI.
fn store_spelling(target: &str) -> String {
    let looks_remote = target.starts_with("http://") || target.starts_with("https://");
    let already_prefixed = ["inmem:", "fs:", "pg:", "remote:"].iter().any(|p| target.starts_with(p));
    if already_prefixed {
        target.to_string()
    } else if looks_remote {
        format!("remote:{target}")
    } else {
        // A bare host:port is the other thing a person reasonably types.
        format!("remote:{target}")
    }
}

async fn run_connect(url: Option<String>, show: bool, clear: bool) -> Result<()> {
    let path = connection_path()?;
    if clear {
        match std::fs::remove_file(&path) {
            Ok(()) => println!("cleared; the scope now resolves to {DEFAULT_SCOPE}"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => println!("no scope was remembered"),
            Err(e) => return Err(e).with_context(|| format!("removing {}", path.display())),
        }
        return Ok(());
    }
    if show || url.is_none() {
        match read_connection() {
            Some(c) => print_json(&serde_json::json!({
                "store": c.store, "connectedAt": c.connected_at, "path": path.display().to_string()
            }))?,
            None => println!("null"),
        }
        return Ok(());
    }
    let target = url.expect("checked above");
    let store = store_spelling(&target);
    // PROBE BEFORE REMEMBERING. `open_store` on a `remote:` runs discovery, so a typo, a dead host
    // or a URL that is not a BDP service fails right here with that error — rather than being
    // written down and failing identically on every command afterwards.
    let backend = open_store(&store)
        .await
        .with_context(|| format!("{target} does not answer as a BDP scope, so it was not remembered"))?;
    let (ops, scope) = match &backend {
        Backend::InMem(s) => (s.capabilities().len(), s.scope_capabilities()),
        Backend::Fs(s) => (s.capabilities().len(), s.scope_capabilities()),
        Backend::Pg(s) => (s.capabilities().len(), s.scope_capabilities()),
        Backend::Remote(s) => (s.capabilities().len(), s.scope_capabilities()),
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let conn = Connection { store: store.clone(), connected_at: now_utc() };
    std::fs::write(&path, serde_json::to_vec_pretty(&conn)?)
        .with_context(|| format!("writing {}", path.display()))?;
    // To stderr: stdout stays machine-readable for the JSON below.
    eprintln!("connected to {store} ({ops} primitives advertised); remembered in {}", path.display());
    print_json(&serde_json::json!({
        "store": store,
        "revisionModel": format!("{:?}", scope.revision_model).to_lowercase(),
        "idModel": format!("{:?}", scope.id_model).to_lowercase(),
        "primitives": ops,
    }))
}

/// An RFC 3339 stamp for the connection record.
///
/// I hand-wrote Hinnant's civil-date algorithm here this morning to avoid a dependency, for ONE
/// field. Donna authorised `time` the same day; this is what it should always have been.
fn now_utc() -> String {
    time::OffsetDateTime::now_utc()
        .replace_nanosecond(0)
        .ok()
        .and_then(|t| t.format(&time::format_description::well_known::Rfc3339).ok())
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
            if_revision: self.if_revision.clone().map(rev_of),
            if_absent: self.if_absent,
            precondition: match &self.precondition {
                Some(s) => Some(parse_filter(s).context("`--precondition`")?),
                None => None,
            },
        })
    }
}

/// The universal verbs of `bdp-cli.md` §3, TOP-LEVEL.
///
/// These sat under a `bd` subcommand group (`bdp bd show …`), inherited from the pre-v0.2 beads
/// CLI. The spec has no such group: the primitives are the CLI's own top level. Nothing had
/// shipped, so no alias is carried — §1 says the same about `--service`.
#[derive(Subcommand)]
enum Cmd {
    /// connect — remember a scope so later commands need neither `--scope` nor `--store`.
    ///
    /// Probes the scope's discovery floor and records it only if that succeeds, so a typo or a
    /// non-BDP URL fails HERE, once, rather than on every later command.
    Connect {
        /// The scope URI (`https://host[/prefix]`), or a local `--store` spelling.
        uri: Option<String>,
        /// Print the remembered scope instead of setting one. (`bdp connect` with no argument
        /// does the same — §1.)
        #[arg(long)]
        show: bool,
        /// Forget the remembered scope. §1 spells this `--clear`.
        #[arg(long)]
        clear: bool,
    },
    /// Serve the `--store` as a BDP service over HTTP.
    ///
    /// NOT in the CLI spec: §9 sketches a separate service binary (`bdpd serve`) so the client
    /// stays purely a client. Kept here because it is what the fleet serves with today and because
    /// the two front ends being one trait is the claim this binary demonstrates. Flagged as a
    /// surface question rather than silently settled.
    Serve {
        #[arg(long, default_value = "127.0.0.1:8080")]
        bind: String,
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
        /// A Filter as JSON, e.g. `[{"kind":"isType","type":"issue","exact":false}]`.
        #[arg(long)]
        r#where: Option<String>,
        #[arg(long)]
        limit: Option<u32>,
        /// Resume AFTER this cursor (exclusive) — the `cursor` a previous page printed.
        ///
        /// `docs/cli-design/bdp-cli.md` §5: "`--limit <n>` caps the window, `--cursor <c>`
        /// resumes after it". This flag did not exist and `after` was hardcoded `None`, so a
        /// `--limit`ed walk could read page one and had no way to ask for page two — the stores
        /// have emitted a usable cursor since the `after` fix, and nothing on this side spent it.
        #[arg(long)]
        cursor: Option<String>,
        #[command(flatten)]
        read: ReadArgs,
    },
    /// create — admit a new resource (the store allocates the id when `--id` is omitted).
    Create {
        /// The type PATH, e.g. `issue/task` or `text/plain`.
        #[arg(long = "type")]
        type_: String,
        /// Who names the type; omitted ⇒ ad-hoc, or resolved by the store.
        #[arg(long)]
        authority: Option<String>,
        #[arg(long)]
        id: Option<String>,
        /// The typed body, as JSON.
        #[arg(long, default_value = "{}")]
        body: String,
        #[arg(long)]
        metadata: Option<String>,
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
        #[command(flatten)]
        guards: GuardArgs,
    },
    /// update — a ROOT-ADDRESSED JSON Patch over `/body`, `/metadata`, `/type`, `/authority`.
    ///
    /// Spelled `update` because §3 does: the CLI verb is `update`, the primitive it lowers to is
    /// `patch`. It was named after the primitive.
    Update {
        id: String,
        #[arg(long)]
        patch: String,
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
        #[arg(long)]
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
    Changes { #[arg(long)] limit: Option<u32> },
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
        #[arg(long)]
        limit: Option<u32>,
        /// Resume AFTER this cursor, as `list` does.
        #[arg(long)]
        cursor: Option<String>,
        #[command(flatten)]
        read: ReadArgs,
    },
    /// walk — traversal (a graph capability, routed through `evaluate`).
    Walk { reference: String },
}

// ---- backend selection ----------------------------------------------------------

enum Backend {
    InMem(bdp_inmem::InMemScope),
    Fs(bdp_fs::FsScope),
    Pg(bdp_postgres::PgScope),
    Remote(bdp_protocol::RemoteScope),
}

async fn open_store(spec: &str) -> Result<Backend> {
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
        other => Err(anyhow!(
            "unknown store '{other}' (expected inmem: | fs:<path> | pg[:<conn>] | remote:<host:port>)"
        )),
    }
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    match run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {e:#}");
            std::process::ExitCode::from(exit_status_for(&e))
        }
    }
}

/// `bdp-cli.md` §10: `0` ok · `3` capability-not-supported (501) · `4` a 4xx · `5` other.
///
/// Every failure used to exit `1`, so a script could not tell "this scope does not offer that"
/// from "the resource is gone" from "the JSON you passed was malformed" without parsing stderr.
/// `3` already had a path of its own (an unadvertised primitive, via [`unimpl`]); the 4xx/other
/// split is what was missing, and it needs the status to survive the error, which is why [`be`]
/// now carries it instead of formatting it into a string.
fn exit_status_for(e: &anyhow::Error) -> u8 {
    match e.downcast_ref::<Faulted>().map(|f| f.status) {
        Some(501) => 3,
        Some(s) if (400..500).contains(&s) => 4,
        Some(_) => 5,
        // Not a protocol fault at all — a bad flag value, an unreadable file. §10's "other".
        None => 5,
    }
}

/// A protocol fault, with its status kept so [`exit_status_for`] can map it.
#[derive(Debug)]
struct Faulted {
    status: u16,
    message: String,
}

impl std::fmt::Display for Faulted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Faulted {}

async fn run() -> Result<()> {
    let cli = Cli::parse();
    // `connect` must NOT open a store first: it decides what the target IS, and `--show`/`--clear`
    // have to work even when the remembered scope is unreachable.
    if let Cmd::Connect { uri, show, clear } = cli.cmd {
        return run_connect(uri, show, clear).await;
    }
    let target = resolve_target(&cli.scope, &cli.store);
    let backend = open_store(&target).await?;
    if let Cmd::Serve { bind } = cli.cmd {
        return match backend {
            Backend::InMem(s) => serve(s, &bind).await,
            Backend::Fs(s) => serve(s, &bind).await,
            Backend::Pg(s) => serve(s, &bind).await,
            // Serving a remote store makes this a proxy. It works — `RemoteScope` is a `BdpScope`
            // like any other — and the grid's Mixed column is exactly that shape.
            Backend::Remote(s) => serve(s, &bind).await,
        };
    }
    // Dispatch is generic over the trait — one command implementation, any backend, local or
    // remote. That a `remote:` target needs no special case here is the whole "drop-in over the
    // same trait" claim, demonstrated rather than asserted.
    match backend {
        Backend::InMem(s) => run_cmd(&s, cli.cmd, &target).await,
        Backend::Fs(s) => run_cmd(&s, cli.cmd, &target).await,
        Backend::Pg(s) => run_cmd(&s, cli.cmd, &target).await,
        Backend::Remote(s) => run_cmd(&s, cli.cmd, &target).await,
    }
}

async fn serve<S: BdpScope>(scope: S, bind: &str) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .with_context(|| format!("binding {bind}"))?;
    let addr = listener.local_addr().with_context(|| format!("local addr for {bind}"))?;
    // stderr, so stdout stays machine-readable for anything piping this process.
    eprintln!("serving BDP {} on http://{addr}", bdp_protocol::server::BDP_VERSION);
    eprintln!("  discovery: GET http://{addr}/  ·  capabilities: GET http://{addr}/sys/capabilities");
    bdp_protocol::Server::new(scope)
        .with_public_base(format!("http://{addr}"))
        .serve(listener)
        .await
        .context("serving")?;
    Ok(())
}

// ---- command dispatch (generic over any BdpScope) -------------------------------

/// `store` is the `--store` string, needed only by `export`: `ExportBegin.scope` is an absolute
/// HTTP URL, and for a `remote:` store that URL is the address being driven.
async fn run_cmd<S: BdpScope>(scope: &S, cmd: Cmd, store: &str) -> Result<()> {
    match cmd {
        // Both are handled in `main` before a store is opened; named rather than wildcarded so
        // that adding a variant fails to compile instead of falling into a catch-all.
        Cmd::Connect { .. } | Cmd::Serve { .. } => {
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
                        print_read(&v, read.output_mode)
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
                    print_read(&v, read.output_mode)
                }
                Err(e) => Err(be(e)),
            }
        }
        Cmd::Create { type_, authority, id, body, metadata } => {
            let cb = create_body(&type_, authority.as_deref(), &body, metadata.as_deref())?;
            // `--id` IS THE `exact` ARM, and the `prefix` arm HAS NO CLI SPELLING YET.
            //
            // Not an omission I can close here: no CLI surface for `requestedId` is specified
            // anywhere in the spec repo — not in `core.lumen`, not in `docs/cli-design` — so a
            // flag invented here would be this lane's own undeclared invention. That is exactly
            // what `?id=` was, and it cost a wire-visible refusal pointing clients at a parameter
            // this binding refuses. Asked rather than invented; until it is answered the CLI can
            // reach one of the two arms the trait and the HTTP binding both now carry, which is a
            // real gap for a playtest driven from the CLI.
            write_out(
                scope
                    .create(id.map(|i| p::RequestedId::Exact(id_of(i))), cb)
                    .await,
                "create",
            )
        }
        Cmd::Put { id, type_, authority, body, metadata, guards } => {
            let cb = create_body(&type_, authority.as_deref(), &body, metadata.as_deref())?;
            write_out(scope.put(rid_of(&id, None), cb, guards.to_guards()?).await, "put")
        }
        Cmd::Update { id, patch, guards } => {
            serde_json::from_str::<serde_json::Value>(&patch)
                .context("`--patch` must be JSON (a JSON Patch array)")?;
            let jp = p::JsonPatch(p::RawJson(Bytes::from(patch.into_bytes())));
            write_out(scope.patch(rid_of(&id, None), jp, guards.to_guards()?).await, "patch")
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
            write_out(scope.delete(rid_of(&id, None), guards.to_guards()?).await, "delete")
        }
        Cmd::Apply { file } => {
            let text = std::fs::read_to_string(&file).with_context(|| format!("reading {file}"))?;
            let writes = parse_write_set(&text)?;
            match scope.apply(&writes).await {
                Ok(res) if res.not_implemented => unimpl("apply"),
                Ok(res) => print_refs(res.value.unwrap_or_default()),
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
        Cmd::Changes { limit } => {
            let page = p::Page { after: None, from: None, limit };
            match scope.changes(page.clone(), None, None).await {
                // THE CHANGEFEED MOVED CAPABILITY NAMES, SO THE CLIENT NEGOTIATES INSTEAD OF
                // ASSUMING. A scope that advertises `pull` rather than `changes` — every remote
                // scope now does, since the wire has no `changes` key — answers `not_implemented`
                // here, and the feed is reached through `pull` on the well-known channel. Without
                // this arm `bd changes --store remote:` would have regressed into "unimplemented"
                // against a peer whose changefeed works perfectly.
                Ok(res) if res.not_implemented => {
                    let channel = p::ResourceId::head(p::Scope::This, p::Id(p::CHANGEFEED_ID.into()));
                    match scope.pull(&channel, page, None, None).await {
                        Ok(res) if res.not_implemented => unimpl("changes/pull (changefeed)"),
                        Ok(res) => {
                            // `pull` hands back the channel's own element type as opaque bytes, so
                            // these are re-parsed rather than re-encoded: the producer already
                            // serialized them, and re-deriving the shape here would be a second
                            // hand-written copy of it.
                            let items = res.value.unwrap_or_default();
                            let evs: Vec<serde_json::Value> = items
                                .iter()
                                .map(|r| serde_json::from_slice(&r.0))
                                .collect::<Result<_, _>>()
                                .map_err(|e| be(p::BdpError::Backend(format!("bad change event: {e}"))))?;
                            print_json(&evs)
                        }
                        Err(e) => Err(be(e)),
                    }
                }
                Ok(res) => {
                    let evs = res.value.unwrap_or_default();
                    let wire: Vec<wire::WireChangeEvent> =
                        evs.iter().map(wire::WireChangeEvent::from_trait).collect();
                    print_json(&wire)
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
        Cmd::Scope => print_json(&wire::WireCapabilitiesDoc {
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
            // ALWAYS CLIENT-SIDE here. `RevisionsCaps` carries no `selector` field at all — the
            // trait's refusal site says so in as many words — so there is nothing to advertise and
            // nothing to send; a projection on a history is applied to what comes back.
            let pr = read.projection()?;
            if !pr.expand.is_empty() {
                return Err(anyhow!(
                    "`--expand` inlines a reference, which only the service can do, and `revisions` \
                     advertises no selector at all (`RevisionsCaps` has no such field). Drop \
                     `--expand`; `--include`/`--omit` are applied here."
                ));
            }
            match scope.revisions(&rid_of(&reference, None), None, page).await {
                Ok(res) if res.not_implemented => unimpl("revisions"),
                Ok(res) => {
                    let mut v = page_value(res.value.unwrap_or_default(), &res.protocol)?;
                    project_page(&mut v, &pr);
                    print_read(&v, read.output_mode)
                }
                Err(e) => Err(be(e)),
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
                        println!("{}", String::from_utf8_lossy(&v.0 .0));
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
fn write_out(r: Result<p::BdpResult<p::ResourceId>, p::BdpError>, op: &str) -> Result<()> {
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
                print_json(&w)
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
fn print_refs(refs: Vec<p::ResourceId>) -> Result<()> {
    let w: Vec<wire::WireResourceId> = refs.iter().map(wire::WireResourceId::from_trait).collect();
    print_json(&w)
}

/// `list`'s output — `Page {items, cursor, head}`, which is what both the CLI design doc and the
/// wire say a list read returns.
///
/// IT PRINTED A BARE ARRAY, and that dropped the two fields a caller needs to page: the cursor it
/// must send back and the `head` that tells it to stop. The stores were computing both and the
/// binding was serializing both; only this path threw them away, so `bd list --limit 2` looked
/// like a complete answer and a script had nothing to loop on.
///
/// This builds the SAME `WirePage` the HTTP binding serializes, rather than a struct of its own,
/// so the local and remote backends cannot print different shapes for one command.
fn print_page(reps: Vec<p::Resource>, meta: &p::ProtocolMeta) -> Result<()> {
    let page = wire::WirePage {
        items: reps.iter().map(wire::WireRep::from_trait).collect::<Vec<_>>(),
        cursor: meta
            .cursor
            .as_ref()
            .map(|c| bdp_protocol::http::b64url_encode(&c.0)),
        // Absent ⇒ `true`: a scope that supplies no `head` emitted no cursor either, so there is
        // nothing to resume from and the window is the whole answer.
        head: meta.head.unwrap_or(true),
    };
    print_json(&page)
}

fn print_json<T: serde::Serialize>(v: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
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
    /// `json` (pretty, default) · `raw` (compact) · `text` (shape-aware — §5.1).
    #[arg(long = "output-mode", default_value = "json")]
    output_mode: OutputMode,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
enum OutputMode {
    #[default]
    Json,
    Raw,
    Text,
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
/// `items`/`cursor`/`head`, a representation is `id`/`type`/`body`/envelope, and anything else is
/// alphabetical so output stays deterministic. A body's internal order is the author's and is left
/// alone.
const REP_ORDER: &[&str] =
    &["id", "type", "body", "authority", "metadata", "provenance", "createdAt", "storageClass", "retired"];

/// A page's own members, in reading order — the window first, then how to get more.
const PAGE_ORDER: &[&str] = &["items", "cursor", "head"];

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
/// view. "`text` is the natural TTY mode; `json` stays the default and the scripting form."
fn print_read(v: &serde_json::Value, mode: OutputMode) -> Result<()> {
    match mode {
        OutputMode::Json => println!("{}", render_json(v, 0, false)),
        OutputMode::Raw => println!("{}", render_json(v, 0, true)),
        OutputMode::Text => print!("{}", render_text(v)),
    }
    Ok(())
}

fn render_text(v: &serde_json::Value) -> String {
    // A page is recognised by its OWN shape, not by which command produced it — that is what
    // "renders by the shape of the response" means, and it is why `show` and `list` need no
    // separate text paths.
    match v.get("items").and_then(|i| i.as_array()) {
        Some(items) => render_table(items, v),
        None => render_properties(v),
    }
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
            "id" => item.pointer("/id/id").cloned(),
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
    // The paging state, because a table that silently shows one window of many is a lie by
    // omission — and `--cursor` is how the reader asks for the rest.
    let head = page.get("head").and_then(|h| h.as_bool()).unwrap_or(true);
    if !head {
        match page.get("cursor").and_then(|c| c.as_str()) {
            Some(c) => out.push_str(&format!("\n({} shown; more remain — --cursor {c})\n", rows.len())),
            None => out.push_str(&format!("\n({} shown; more remain)\n", rows.len())),
        }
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
        head: meta.head.unwrap_or(true),
    };
    Ok(serde_json::to_value(page)?)
}

/// Apply a client-side projection to every item of a page, leaving the envelope alone.
///
/// `items`/`cursor`/`head` are the PAGE's members, not the resources' — §5 projects "the `rep`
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
