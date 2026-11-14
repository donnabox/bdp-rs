//! `lumen` — a hand-driving CLI facade over the shared `BdpScope` trait.
//!
//! Sibling to the HTTP facade (`bdp-protocol`): same trait, different front end. The canonical
//! bead CLI is mounted under `lumen bd …` (the `lumen` umbrella leaves room for other groups).
//! A `--store` flag picks which backend to drive — `fs:` (default, embedded), `pg:`, `terminus:`
//! — and each verb maps to a trait primitive. Output is the JSON wire rep (reusing
//! `bdp-protocol`'s wire DTOs), so results are testable and identical to the HTTP facade's.
//!
//! Ops a store doesn't support surface cleanly as "not implemented" (exit 3) — each backend
//! declares its set via `capabilities()`, e.g. terminus does get/put only, and no backend yet
//! implements `changes`.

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
#[command(name = "lumen", about = "Drive a BdpScope backend by hand (CLI facade over the BDP trait)")]
struct Cli {
    /// Backend to drive: `fs:<path>` (default) | `pg[:<conn>]` | `terminus:<path>`.
    #[arg(long, global = true, default_value = "fs:./lumen-store")]
    store: String,
    #[command(subcommand)]
    group: Group,
}

#[derive(Subcommand)]
enum Group {
    /// The canonical bead CLI, mapped onto the BdpScope primitives.
    Bd {
        #[command(subcommand)]
        cmd: Bd,
    },
}

#[derive(Subcommand)]
enum Bd {
    /// get — read a resource (optionally a pinned `--revision`).
    Show { reference: String, #[arg(long)] revision: Option<String> },
    /// list — current resources in the scope.
    List,
    /// create — admit a new bead (store allocates the id when `--id` is omitted).
    Create {
        #[arg(long)] kind: String,
        #[arg(long = "type")] type_: String,
        #[arg(long)] id: Option<String>,
        #[arg(long, default_value = "{}")] properties: String,
    },
    /// put — full-state upsert at `<id>`.
    Put {
        id: String,
        #[arg(long)] kind: String,
        #[arg(long = "type")] type_: String,
        #[arg(long, default_value = "{}")] properties: String,
    },
    /// patch — JSON Patch (array) over /properties + /metadata.
    Patch { id: String, #[arg(long)] patch: String, #[arg(long)] if_revision: Option<String> },
    /// delete — tombstone `<id>`.
    Delete { id: String, #[arg(long)] if_revision: Option<String> },
    /// apply — atomic write-set from a JSON file (array of wire Writes).
    Apply { #[arg(long)] file: String },
    /// changes — the scope changefeed.
    Changes { #[arg(long)] limit: Option<u32> },
    /// walk — traversal (graph capability; routed through `evaluate`).
    Walk { reference: String },
}

// ---- backend selection ----------------------------------------------------------

enum Backend {
    Fs(bdp_fs::FsScope),
    Pg(bdp_postgres::PgScope),
    Terminus(bdp_terminus::TerminusScope),
}

async fn open_store(spec: &str) -> Result<Backend> {
    let (kind, rest) = match spec.split_once(':') {
        Some((k, r)) => (k, Some(r)),
        None => (spec, None),
    };
    match kind {
        "fs" => {
            let path = rest.unwrap_or("./lumen-store");
            Ok(Backend::Fs(bdp_fs::FsScope::open(PathBuf::from(path), p::Scope::This).map_err(be)?))
        }
        "pg" => {
            let conn = rest
                .map(|s| s.to_string())
                .unwrap_or_else(|| "host=localhost port=5433 dbname=bdp user=postgres password=bdp".to_string());
            Ok(Backend::Pg(bdp_postgres::PgScope::connect(&conn, "bdp").await.map_err(be)?))
        }
        "terminus" => {
            let path = rest.unwrap_or("./lumen-terminus");
            Ok(Backend::Terminus(bdp_terminus::TerminusScope::open(PathBuf::from(path))))
        }
        other => Err(anyhow!("unknown store '{other}' (expected fs:<path> | pg[:<conn>] | terminus:<path>)")),
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let backend = open_store(&cli.store).await?;
    let Group::Bd { cmd } = cli.group;
    // Dispatch is generic over the trait — one command implementation, any backend (the "drop-in
    // over the same trait" point, mirroring RemoteScope on the HTTP side).
    match backend {
        Backend::Fs(s) => run_bd(&s, cmd).await,
        Backend::Pg(s) => run_bd(&s, cmd).await,
        Backend::Terminus(s) => run_bd(&s, cmd).await,
    }
}

// ---- command dispatch (generic over any BdpScope) -------------------------------

async fn run_bd<S: BdpScope>(scope: &S, cmd: Bd) -> Result<()> {
    match cmd {
        Bd::Show { reference, revision } => {
            let rid = rid_of(&reference, revision);
            match scope.get(&rid, None).await {
                Ok(res) if res.not_implemented => unimpl("show/get"),
                Ok(res) => {
                    match res.value {
                        Some(rep) => print_json(&wire::WireRepresentation::from_trait(&rep)),
                        None => ok_null(),
                    }
                }
                Err(e) => Err(be(e)),
            }
        }
        Bd::List => match scope.list(&p::ListFilter::default(), p::Page::default()).await {
            Ok(res) if res.not_implemented => unimpl("list"),
            Ok(res) => print_refs(res.value.unwrap_or_default()),
            Err(e) => Err(be(e)),
        },
        Bd::Create { kind, type_, id, properties } => {
            let body = create_body(&kind, &type_, &properties)?;
            write_out(scope.create(id.map(id_of), body).await, "create")
        }
        Bd::Put { id, kind, type_, properties } => {
            let body = create_body(&kind, &type_, &properties)?;
            write_out(scope.put(rid_of(&id, None), body).await, "put")
        }
        Bd::Patch { id, patch, if_revision } => {
            serde_json::from_str::<serde_json::Value>(&patch).context("`--patch` must be JSON (a JSON Patch array)")?;
            let jp = p::JsonPatch(p::RawJson(Bytes::from(patch.into_bytes())));
            write_out(scope.patch(rid_of(&id, None), jp, if_revision.map(rev_of)).await, "patch")
        }
        Bd::Delete { id, if_revision } => {
            write_out(scope.delete(rid_of(&id, None), if_revision.map(rev_of)).await, "delete")
        }
        Bd::Apply { file } => {
            let text = std::fs::read_to_string(&file).with_context(|| format!("reading {file}"))?;
            let wwrites: Vec<wire::WireWrite> = serde_json::from_str(&text).context("parsing write-set (array of wire Writes)")?;
            let writes: Vec<p::Write> = wwrites.into_iter().map(|w| w.into_trait()).collect();
            match scope.apply(&writes).await {
                Ok(res) if res.not_implemented => unimpl("apply"),
                Ok(res) => print_refs(res.value.unwrap_or_default()),
                Err(e) => Err(be(e)),
            }
        }
        Bd::Changes { limit } => {
            let page = p::Page { after: None, from: None, limit };
            match scope.changes(page, None, None).await {
                Ok(res) if res.not_implemented => unimpl("changes"),
                Ok(res) => print_changes(&res.value.unwrap_or_default()),
                Err(e) => Err(be(e)),
            }
        }
        Bd::Walk { reference } => {
            let body = p::RawJson(Bytes::from(format!(r#"{{"from":"{reference}","direction":"forward"}}"#).into_bytes()));
            match scope.evaluate(p::Expr::Other { kind: "walk", body }).await {
                Ok(res) if res.not_implemented => unimpl("walk/evaluate (graph capability)"),
                Ok(res) => match res.value {
                    Some(v) => {
                        let raw = v.0;
                        println!("{}", String::from_utf8_lossy(&raw.0));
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

fn create_body(kind: &str, type_: &str, properties: &str) -> Result<p::CreateBody> {
    serde_json::from_str::<serde_json::Value>(properties).context("`--properties` must be JSON")?;
    Ok(p::CreateBody {
        kind: p::Kind(Arc::from(kind)),
        r#type: p::ResourceId::head(p::Scope::This, p::Id(Arc::from(type_))),
        properties: p::RawJson(Bytes::from(properties.as_bytes().to_vec())),
        metadata: p::RawJson(Bytes::new()),
    })
}

/// Common write-op output: the pinned ref (with the minted rev folded in), or a clean unimpl.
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

fn print_refs(refs: Vec<p::ResourceId>) -> Result<()> {
    let w: Vec<wire::WireResourceId> = refs.iter().map(wire::WireResourceId::from_trait).collect();
    print_json(&w)
}

fn print_changes(evs: &[p::ChangeEvent]) -> Result<()> {
    let arr: Vec<serde_json::Value> = evs
        .iter()
        .map(|e| {
            serde_json::json!({
                "ordinal": e.ordinal.0,
                "op": format!("{:?}", e.op),
                "subject": e.subject.id.0.as_ref(),
            })
        })
        .collect();
    print_json(&arr)
}

fn print_json<T: serde::Serialize>(v: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

fn ok_null() -> Result<()> {
    println!("null");
    Ok(())
}

fn be(e: p::BdpError) -> anyhow::Error {
    anyhow!("{e:?}")
}

/// A store that doesn't support this op: report cleanly and exit 3 (distinct from a real error).
fn unimpl(op: &str) -> Result<()> {
    eprintln!("{op}: not implemented by this store");
    std::process::exit(3);
}
