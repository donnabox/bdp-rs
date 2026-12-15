//! v0.2.2 conformance runner for the two scrubbed backends: in-memory + postgres, DIRECT transport.
//!
//! This is the DEFAULT conformance run while the other backends (bdp-protocol wire, fs/terminus/dolt)
//! are still on the pre-scrub model — those are gated behind the `full-grid` feature (see
//! `tests/conformance.rs`). It drives the canonical shared case suite (`cases::all()`) against
//! `InMemScope` and `PgScope` as `&dyn Subject` over the Direct transport, and asserts every
//! column is clean (zero waivers; capability-gated Skips are expected, only Fail/Errored fail).
//!
//!     cargo test -p bdp-conformance --test inmem_pg -- --nocapture
//!
//! Postgres is best-effort: if :5433 is unreachable the pg columns are reported unavailable (not a
//! failure), exactly like the full grid.

use bdp_conformance::report::Report;
use bdp_conformance::transport::run_direct;
use bdp_conformance::{cases, Subject};
use bdp_inmem::InMemScope;

mod common;

const PG_CONN: &str = "host=localhost port=5433 dbname=bdp user=postgres password=bdp";
fn pg_conn() -> String { std::env::var("BDP_PG").unwrap_or_else(|_| PG_CONN.into()) }
const PG_MIGRATION: &str = include_str!("../../bdp-postgres/migrations/0001_init.sql");

async fn pg_available() -> bool {
    let (client, connection) = match tokio_postgres::connect(&pg_conn(), tokio_postgres::NoTls).await {
        Ok(c) => c,
        Err(_) => return false,
    };
    tokio::spawn(async move { let _ = connection.await; });
    client.batch_execute(PG_MIGRATION).await.is_ok()
}

#[tokio::test]
async fn conformance_inmem_pg_direct() {
    let suite = cases::all();
    let mut report = Report::default();

    // ---- in-memory (versioned; Ephemeral storage class) ----
    {
        let s = InMemScope::new(format!("conf-inmem-{}", std::process::id()));
        report.subjects.push(run_direct("inmem · direct", &s as &dyn Subject, &suite).await);
    }

    // ---- postgres (versioned; Durable; needs docker on :5433) ----
    if pg_available().await {
        // `-solo` distinguishes this runner's rows from the full grid's in the shared
        // database. Both minted `conf-pg-direct-{pid}` before, so a row left behind named
        // neither the harness that wrote it nor the run -- which is most of why one bad
        // grid had to be reconstructed from timestamps. See `tests/common/mod.rs`.
        let scope_name = common::fresh_pg_scope(&pg_conn(), "conf-pg-direct-solo").await;
        let pg = bdp_postgres::PgScope::connect(&pg_conn(), scope_name).await.unwrap();
        report.subjects.push(run_direct("postgres · direct", &pg as &dyn Subject, &suite).await);
    } else {
        report.unavailable.push("postgres: not reachable on localhost:5433 (docker down?)".into());
    }

    eprintln!("\n{}", report.render());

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
    assert!(failures.is_empty(), "v0.2.3 conformance failures (inmem/pg, Direct):\n{}", failures.join("\n"));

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
    assert!(harness_errors.is_empty(), "harness/transport errors:\n{}", harness_errors.join("\n"));
}
