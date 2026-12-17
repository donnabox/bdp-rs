#![cfg(feature = "full-grid")]
//! The LOCAL conformance runner — wires the in-tree backends as subjects and drives the shared suite
//! across the transport matrix (Direct / Protocol / Mixed).
//!
//! This doubles as the conformance TOOL entry point:
//!
//!     cargo test -p bdp-conformance --features full-grid --test conformance -- --nocapture
//!
//! THE GRID IS inmem · fs · postgres × Direct · Protocol · Mixed = 9 columns, at spec v0.2.3. `terminus` and `dolt` are NOT here: those backends are still
//! pre-0.2.2, so including them would mean reporting columns for implementations that cannot answer
//! the 0.2.3 suite at all. They come back when they are ported.
//!
//! WHAT THE THREE TRANSPORTS BUY. Direct is the trait alone. Protocol stands a `Server` over the
//! backend and drives it through a `RemoteScope` — so every case runs again over real HTTP, and a
//! Direct-vs-Protocol disagreement localizes to the binding. Mixed crosses the boundary TWICE
//! (server → RemoteScope → server → backend), which catches the faults that decay a hop at a time:
//! a 410 that becomes a 500 on the second crossing passes Protocol and fails here.
//!
//! ACCEPTANCE, asserted with ZERO WAIVERS: no Fail and no Errored in any column. A capability-gated
//! Skip is expected and reported — it is the suite declining to test what a scope does not claim,
//! which is the opposite of a waiver. The two kinds are counted separately in the report so a Skip
//! can never quietly stand in for a pass.
//!
//! WHAT THESE NINE COLUMNS DO **NOT** COVER — the subject matrix is DIAGONAL. A scope declares two
//! scope-wide models, and bdp#416 forbids one of the four pairs outright, leaving three legal cells.
//! The three subjects here occupy only two of them:
//!
//! ```text
//!                    idModel: permanent     idModel: reusable
//!   versioned        inmem, postgres        FORBIDDEN (bdp#416)
//!   unversioned      (NO SUBJECT)           fs
//! ```
//!
//! The empty cell is `unversioned` + `permanent`, and it is worse than a coverage hole: the
//! TECHNIQUE the occupied cells use does not port into it. inmem and postgres answer the
//! never-existed `404` by finding no `head` row, and `head` is the last entry of the revision log —
//! so on every subject here a rule keyed on ID PERMANENCE is discharged by a REVISION mechanism,
//! and a green grid cannot tell the two apart. A store minting no revisions has no `head` to
//! consult and needs a separate retired-id set to answer the same fault.
//!
//! The same dependency shows up from the other side: a `delete_then_erased` check takes its 410
//! from the TOMBSTONE REVISION, again a revision mechanism standing in for permanence. Two
//! obligations, one latent reliance — invisible while every `permanent` subject is also
//! `versioned`.
//!
//! This is NOT an argument for a spec change, and that route was declined deliberately: the
//! obligation is behavioural, and how it is discharged is an implementation's business. In a
//! `versioned` + `permanent` scope the revision log genuinely IS the retirement record, so both
//! mechanisms are correct rather than lucky. What is missing is a SYNTHETIC subject at the empty
//! cell — which the harness can already express (see `tests/null_subject.rs` for a subject that
//! advertises an arbitrary capability set without a backend behind it) — and it would be the only
//! thing here testing that the obligation is met by the id accounting. Until one exists, read a
//! green grid as evidence about these three implementations, NOT about the model matrix they sit in.

use std::path::PathBuf;

use bdp_conformance::report::Report;
use bdp_conformance::transport::{run_direct, run_mixed, run_protocol};
use bdp_conformance::{cases, Subject};
use bdp_fs::FsScope;
use bdp_inmem::InMemScope;
use bdp_primitives::Scope;

mod common;

const PG_CONN: &str = "host=localhost port=5433 dbname=bdp user=postgres password=bdp";
fn pg_conn() -> String { std::env::var("BDP_PG").unwrap_or_else(|_| PG_CONN.into()) }

fn fresh_dir(tag: &str) -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::Builder::new().prefix(&format!("bdp-conf-{tag}-")).tempdir().unwrap();
    let p = d.path().to_path_buf();
    (d, p)
}

/// Is postgres reachable? The migrations are embedded and applied by `PgScope::connect`, so there is
/// nothing to load out of band here — this only decides whether to report columns or an unavailable.
async fn pg_available() -> bool {
    match tokio_postgres::connect(&pg_conn(), tokio_postgres::NoTls).await {
        Ok((_client, connection)) => {
            tokio::spawn(async move {
                let _ = connection.await;
            });
            true
        }
        Err(_) => false,
    }
}

#[tokio::test]
async fn conformance_matrix() {
    let suite = cases::all();
    let mut report = Report::default();

    // ---- inmem (versioned, terminal deletion; the reference implementation) ----
    {
        let s = InMemScope::new("conf");
        report.subjects.push(run_direct("inmem · direct", &s as &dyn Subject, &suite).await);
    }
    report.subjects.push(run_protocol("inmem · protocol", InMemScope::new("conf"), &suite).await);
    report
        .subjects
        .push(run_mixed("inmem · mixed(proto∘proto)", InMemScope::new("conf"), &suite).await);

    // ---- fs (Unversioned, and does NOT advertise Tombstones: git owns history) ----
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

    // ---- postgres (versioned, terminal; needs the bdp-pg container on :5433) ----
    if pg_available().await {
        for transport in ["direct", "protocol", "mixed"] {
            // A fresh, asserted-empty scope per column. The nonce used to be the PID, which this
            // grid then shared with `tests/inmem_pg.rs` under the same name template; see
            // `tests/common/mod.rs` for the run that cost 18 passes.
            let scope_name =
                common::fresh_pg_scope(&pg_conn(), &format!("conf-pg-{transport}")).await;
            let pg = bdp_postgres::PgScope::connect(&pg_conn(), scope_name).await.unwrap();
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

    // THE COMPOSITION CLASSIFICATION MUST BE TOTAL, and this is what makes it safe to key it on the
    // runner's label strings. Every non-failing row carries one of five registers; a row this
    // classifier cannot place lands in `unclassified`, and an unclassified row means a label moved
    // and the composition is now silently miscounting. So it fails HERE, in the real grid run,
    // naming the count — rather than reading as a plausible shift in composition.
    //
    // The register properly belongs on the row as data rather than recovered from its label. Until
    // it is, this assertion is the thing standing between a reworded string and a wrong number.
    let unclassified: u32 = report
        .subjects
        .iter()
        .map(|s| s.composition().unclassified)
        .sum();
    assert_eq!(
        unclassified, 0,
        "{unclassified} row(s) could not be classified into a register — a runner label changed, so \
         `report::register_of` needs updating before the composition line can be trusted"
    );

    // EVERY WAIVER IS DECLARED HERE, AND THE SET IS ASSERTED BOTH WAYS.
    //
    // A waiver is a claim that a gap exists, so it must fail when the gap closes -- that is the
    // whole reason it beats a held case. I built that property into one waiver and NOT the other:
    // #3's closed-gap path fails, while #4's was an inline arm that simply stopped being taken, so
    // when its gap actually closed the case went live, passed, and the suite stayed green. The
    // waiver would have gone on claiming known-uncovered, as dead code, with the issue open
    // forever, and only a human watching caught it.
    //
    // So the guarantee does not live in each case's authoring any more. It lives here: the issue
    // ids observed in `waived:` rows must EQUAL the ids declared below. A waiver that stops firing
    // is a declared id with no row and fails; a waiver nobody declared is a row with no id and
    // fails too. Same shape as asserting a set rather than a ceiling, which is the lesson this
    // suite keeps relearning -- and it removes a per-case discipline I had just demonstrated I
    // cannot rely on from myself.
    const EXPECTED_WAIVERS: &[&str] = &[
        // donnabox/bdp-rs#3 is CLOSED, and it is the register's third catch. rc2 (#448,
        // `a61a499e`) settled `retired?: bool` and it was implemented at `f740431`; on the next
        // run all six versioned subjects reported WAIVER STALE and THIS assertion failed until the
        // declaration came out. Its case now runs live, and gained a second
        // (`tombstone-is-pinnable-though-unpinned-reads-410`) for the half rc2 added: the 410's
        // `at` and a read pinned to it must agree, so retirement is observable rather than only an
        // error. Three waivers, three different expiry mechanisms, and only the two structural ones
        // reported themselves -- #4's hand-written path expired in silence.
        // donnabox/bdp-rs#5 is CLOSED at e72e457 -- both stores now refuse a selector on
        // `revisions` at the TRAIT rather than only on the wire, so the waiver stopped firing and
        // this assertion failed the run until the declaration came out. That is the register doing
        // in production what #4's hand-written waiver could not: #4's expired silently because its
        // closed-gap path was an inline arm that simply stopped being taken, and #5's expiry was
        // caught by the DECLARATION, independent of how its case was written. Two gaps closing, two
        // mechanisms, and only the structural one reported.
    ];

    let observed: std::collections::BTreeSet<String> = report
        .subjects
        .iter()
        .flat_map(|s| s.cap_checks.iter().chain(s.cases.iter()))
        .filter_map(|(_, o)| match o {
            bdp_conformance::case::Outcome::Skip(r) if r.starts_with("waived:") => r
                .split_whitespace()
                .find(|t| t.contains('#'))
                .map(|t| t.trim_end_matches(&[',', '.', '-'][..]).to_string()),
            _ => None,
        })
        .collect();
    let declared: std::collections::BTreeSet<String> =
        EXPECTED_WAIVERS.iter().map(|s| s.to_string()).collect();
    assert_eq!(
        observed, declared,
        "the waiver set moved.\n  FIRING but not declared (add it, or it is an untracked gap): \
         {:?}\n  DECLARED but not firing (its gap has closed -- remove the waiver and the issue): \
         {:?}",
        observed.difference(&declared).collect::<Vec<_>>(),
        declared.difference(&observed).collect::<Vec<_>>(),
    );

    // AND THE PARTITION MUST RECONCILE TO THE COUNTS, which is the stronger of the two checks. The
    // assertion above catches a row the classifier cannot PLACE; this catches one it places WRONGLY
    // — a Pass counted as declined, say, which would leave `unclassified` at zero and the
    // composition quietly disagreeing with the total it sits under. Two numbers that are supposed to
    // describe the same rows should be made to agree out loud.
    for s in &report.subjects {
        let c = s.counts();
        let k = s.composition();
        assert_eq!(
            k.exercised + k.refused,
            c.pass,
            "{}: exercised+refused ({}) != pass ({})",
            s.name,
            k.exercised + k.refused,
            c.pass
        );
        assert_eq!(
            k.declined + k.waived + k.relaxed + k.unprobeable,
            c.skip,
            "{}: declined+waived+relaxed+unprobeable ({}) != skip ({})",
            s.name,
            k.declined + k.waived + k.relaxed + k.unprobeable,
            c.skip
        );
        assert_eq!(k.failing, c.fail + c.err, "{}: failing != fail+err", s.name);
    }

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

    // A harness or transport error is NOT a conformance finding, and must not be reported as one —
    // it means the suite failed to ask the question, which is worse than a Fail, because a Fail at
    // least tells you an answer was wrong.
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
