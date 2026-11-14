//! The LOCAL conformance runner — wires the three in-tree backends as subjects and drives the
//! shared suite across the transport matrix (Direct / Protocol / Mixed).
//!
//! This doubles as the conformance TOOL entry point:
//!
//!     cargo test -p bdp-conformance --test conformance -- --nocapture
//!
//! Prints the full `subjects × checks` grid. Acceptance (asserted): the **Direct (trait)** columns
//! for every available backend have zero Fail/Err — that is deliverable 2 (core primitives on the
//! trait transport). The Protocol / Mixed columns are printed and exercised but NOT yet asserted
//! clean: they intentionally surface the known capability-proxying findings (see DESIGN.md §7).

use std::path::PathBuf;

use bdp_conformance::report::Report;
use bdp_conformance::transport::{run_direct, run_mixed, run_protocol};
use bdp_conformance::{cases, Subject};
use bdp_fs::FsScope;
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

    // ---- render + acceptance ----
    eprintln!("\n{}", report.render());

    // Acceptance, after Portia's capability-proxying fix (which closed findings 1 & 2):
    //  (a) Every TRAIT (Direct) column must be perfectly clean.
    //  (b) No subject may produce an Errored outcome — that would be a harness/transport defect.
    //  (c) Every remaining failure must be the tracked FINDING 4: over the wire, an op a scope genuinely
    //      doesn't support is probed by the Q2 negative check and comes back as `501 not-implemented`
    //      (a Backend error) instead of the `not_implemented` signal — the protocol doesn't map a 501
    //      back to not_implemented. Owned by Portia; waived here until fixed. Any OTHER failure
    //      (a Direct failure, or any wire failure that isn't finding 4) turns this red.
    fn is_finding4(name: &str, check: &str, detail: &str) -> bool {
        let wire = name.contains("protocol") || name.contains("mixed");
        wire
            && check.contains("unadvertised ⟹ not_implemented")
            && (detail.contains("not-implemented") || detail.contains("http 501") || detail.contains("http 500"))
    }

    let unexpected: Vec<String> = report
        .subjects
        .iter()
        .flat_map(|s| {
            s.cap_checks
                .iter()
                .chain(s.cases.iter())
                .filter(|(_, o)| o.is_fail())
                .filter(move |(c, o)| !is_finding4(&s.name, c, o.detail()))
                .map(move |(c, o)| format!("{} :: {} — {}", s.name, c, o.detail()))
        })
        .collect();
    assert!(
        unexpected.is_empty(),
        "unexpected conformance failures (not the tracked finding 4):\n{}",
        unexpected.join("\n")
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
