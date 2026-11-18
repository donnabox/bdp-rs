//! The LOCAL conformance runner — wires the in-tree backends as subjects and drives the shared suite
//! across the transport matrix (Direct / Protocol / Mixed).
//!
//! This doubles as the conformance TOOL entry point:
//!
//!     cargo test -p bdp-conformance --test conformance -- --nocapture
//!
//! Prints the full `subjects × checks` grid: fs/terminus/postgres/dolt × Direct/Protocol/Mixed plus
//! inmem Direct-only (no protocol server wired yet) = 13 columns across 5 backends.
//! Acceptance (asserted), ZERO WAIVERS: every column — trait and wire, homogeneous and mixed — is
//! perfectly clean (no Fail, no Errored). The conformance loop closed end to end: the harness found
//! findings 1-5, Donna ruled, Portia/the backend authors fixed, and this suite now verifies the grid
//! clean. Capability-gated Skips are expected and reported (not failures). See CONFORMANCE-REPORT.md.

use std::path::PathBuf;

use bdp_conformance::report::Report;
use bdp_conformance::transport::{run_direct, run_mixed, run_protocol};
use bdp_conformance::{cases, Subject};
use bdp_dolt::DoltScope;
use bdp_fs::FsScope;
use bdp_inmem::InMemScope;
use bdp_primitives::Scope;
use bdp_terminus::TerminusScope;

const PG_CONN: &str = "host=localhost port=5433 dbname=bdp user=postgres password=bdp";
const PG_MIGRATION: &str = include_str!("../../bdp-postgres/migrations/0001_init.sql");

fn fresh_dir(tag: &str) -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::Builder::new().prefix(&format!("bdp-conf-{tag}-")).tempdir().unwrap();
    let p = d.path().to_path_buf();
    (d, p)
}

/// Best-effort pg: apply the idempotent migration; `None` if docker/pg is not reachable.
async fn pg_available() -> bool {
    let (client, connection) = match tokio_postgres::connect(PG_CONN, tokio_postgres::NoTls).await {
        Ok(c) => c,
        Err(_) => return false,
    };
    tokio::spawn(async move { let _ = connection.await; });
    client.batch_execute(PG_MIGRATION).await.is_ok()
}

#[tokio::test]
async fn conformance_matrix() {
    let suite = cases::all();
    let mut report = Report::default();

    // ---- fs (versioned=NO: Unversioned, git-backed) ----
    {
        let (_g, p) = fresh_dir("fs-direct");
        let s = FsScope::open(p, Scope::This).unwrap();
        report.subjects.push(run_direct("fs · direct", &s as &dyn Subject, &suite).await);
    }
    {
        let (_g, p) = fresh_dir("fs-proto");
        let s = FsScope::open(p, Scope::This).unwrap();
        report.subjects.push(run_protocol("fs · protocol", s, &suite).await);
    }
    {
        let (_g, p) = fresh_dir("fs-mixed");
        let s = FsScope::open(p, Scope::This).unwrap();
        report.subjects.push(run_mixed("fs · mixed(proto∘proto)", s, &suite).await);
    }

    // ---- inmem (in-memory Ephemeral substrate; versioned, non-graph). DIRECT ONLY: no protocol
    //      server wired yet (Portia follow-on), so no Protocol/Mixed column. Advertises
    //      Apply{acyclicity:false} + no walk → graph/traversal cases skip by advertisement, not fail. ----
    {
        let nonce = std::process::id();
        let s = InMemScope::new(format!("conf-inmem-{nonce}"));
        report.subjects.push(run_direct("inmem · direct", &s as &dyn Subject, &suite).await);
    }

    // ---- terminus (Get/Put/Changes only) ----
    {
        let (_g, p) = fresh_dir("tm-direct");
        let s = TerminusScope::open(p);
        report.subjects.push(run_direct("terminus · direct", &s as &dyn Subject, &suite).await);
    }
    {
        let (_g, p) = fresh_dir("tm-proto");
        let s = TerminusScope::open(p);
        report.subjects.push(run_protocol("terminus · protocol", s, &suite).await);
    }
    {
        let (_g, p) = fresh_dir("tm-mixed");
        let s = TerminusScope::open(p);
        report.subjects.push(run_mixed("terminus · mixed(proto∘proto)", s, &suite).await);
    }

    // ---- postgres (versioned; needs docker on :5433) ----
    if pg_available().await {
        let nonce = std::process::id();
        for transport in ["direct", "protocol", "mixed"] {
            let scope_name = format!("conf-pg-{transport}-{nonce}");
            let pg = bdp_postgres::PgScope::connect(PG_CONN, scope_name).await.unwrap();
            let name = format!("postgres · {transport}");
            let rep = match transport {
                "direct" => run_direct(name, &pg as &dyn Subject, &suite).await,
                "protocol" => run_protocol(name, pg, &suite).await,
                _ => run_mixed(name, pg, &suite).await,
            };
            report.subjects.push(rep);
        }
    } else {
        report.unavailable.push("postgres: not reachable on localhost:5433 (docker down?)".into());
    }

    // ---- dolt (4th subject; versioned SQL with native commit-hash revs + AS OF time-travel; needs
    //      the `dolt` binary on PATH). Advertises Apply{acyclicity:false} — no acyclicity case yet, so
    //      nothing to relax. Wire columns show the same finding-4 pattern as terminus (501 decode). ----
    {
        let nonce = std::process::id();
        for transport in ["direct", "protocol", "mixed"] {
            let (_g, p) = fresh_dir(&format!("dolt-{transport}"));
            match DoltScope::open(p, format!("conf-dolt-{transport}-{nonce}")).await {
                Ok(d) => {
                    let name = format!("dolt · {transport}");
                    let rep = match transport {
                        "direct" => run_direct(name, &d as &dyn Subject, &suite).await,
                        "protocol" => run_protocol(name, d, &suite).await,
                        _ => run_mixed(name, d, &suite).await,
                    };
                    report.subjects.push(rep);
                }
                Err(e) => {
                    report.unavailable.push(format!("dolt · {transport}: not available ({e:?})"));
                    break; // binary missing / init failed — skip the rest
                }
            }
        }
    }

    // ---- render + acceptance ----
    eprintln!("\n{}", report.render());

    // Acceptance — ZERO WAIVERS. Findings 1-5 are all closed (caps-proxying + 501-decode fixes verified;
    // dolt's delete idempotency resolved in the graph increment). Every column — Direct, Protocol, Mixed,
    // across all four backends — must be perfectly clean: no Fail, no Errored, anywhere. The loop is
    // closed end to end. (A capability-gated Skip is expected and fine; only Fail/Errored are failures.)
    let failures: Vec<String> = report
        .subjects
        .iter()
        .flat_map(|s| {
            s.cap_checks
                .iter()
                .chain(s.cases.iter())
                .filter(|(_, o)| o.is_fail())
                .map(move |(c, o)| format!("{} :: {} — {}", s.name, c, o.detail()))
        })
        .collect();
    assert!(
        failures.is_empty(),
        "conformance failures (the grid must be fully clean — zero waivers):\n{}",
        failures.join("\n")
    );

    let harness_errors: Vec<String> = report
        .subjects
        .iter()
        .flat_map(|s| {
            s.cap_checks
                .iter()
                .chain(s.cases.iter())
                .filter(|(_, o)| matches!(o, bdp_conformance::Outcome::Errored(_)))
                .map(move |(c, o)| format!("{} :: {} — {}", s.name, c, o.detail()))
        })
        .collect();
    assert!(
        harness_errors.is_empty(),
        "harness/transport errors (not conformance findings):\n{}",
        harness_errors.join("\n")
    );
}
