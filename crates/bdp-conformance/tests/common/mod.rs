//! Scope naming for the pg-backed runners, and the precondition that makes it checkable.
//!
//! WHY THIS EXISTS. The nonce here was `std::process::id()`, and a PID is not a nonce: macOS reuses
//! them, the `bdp` database is never truncated, and both pg runners minted the SAME name template
//! (`conf-pg-direct-{pid}`) into one shared name space. So a later run could bind to a scope an
//! earlier run had already filled, and then run the suite against a NON-EMPTY scope.
//!
//! That is not hypothetical. On 2026-11-26 one grid run reported `495 pass · 18 fail · 99 skip`
//! where every other run that day reported `513 · 0 · 99` -- same skip count, so 18 PASSES turned
//! into failures and no coverage moved. Measured afterwards against the database: of every
//! `conf-pg-%` scope name it has ever held, exactly ONE was written in two separate minutes --
//! `conf-pg-direct-79074`, at 21:43 (87 rows) and again at 22:14 (62 rows) -- and 22:14 is the
//! failing run. Only its `direct` subject collided; `protocol` and `mixed` got clean names from the
//! same process and passed. One collision ever recorded, and it is the one run that failed.
//!
//! TWO CHANGES, AND THE SECOND IS THE ONE THAT LASTS. The nonce is a uuid, matching what the
//! backends' own tests already use (`test-{Uuid::new_v4()}`). But a nonce cannot be asserted -- a
//! regression to any scheme with a finite space would be silent again, exactly as this one was. So
//! the scope is also CHECKED EMPTY at bind time, which converts a wrong answer eighteen cases later
//! into a loud refusal at the first one.
//!
//! The check reads raw SQL rather than calling `list`. The harness's own precondition must not rest
//! on the API under test: a subject whose `list` under-reports would satisfy a `list`-based check
//! precisely when it is broken.
//!
//! THE COUNT IS A PREDICATE, NOT AN ASSERTION, so both of its arms can be tested. A guard exercised
//! only where it passes is honest by accident; `tests/scope_freshness.rs` drives it over an empty
//! scope AND over one it has deliberately dirtied, so the firing side is covered permanently rather
//! than proven once by hand.

use uuid::Uuid;

/// Rows the database holds for `scope`, read directly rather than through the trait under test.
pub async fn scope_row_count(conn: &str, scope: &str) -> i64 {
    let (client, connection) = tokio_postgres::connect(conn, tokio_postgres::NoTls)
        .await
        .expect("scope_row_count: connect");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    // `resources` exists because every `PgScope::connect` applies the embedded migrations, and the
    // callers probe reachability that way before getting here. A missing table ERRORS rather than
    // reporting zero, which is also the right answer: not known fresh, do not proceed.
    let row = client
        .query_one("select count(*) from resources where scope=$1", &[&scope])
        .await
        .expect("scope_row_count: count");
    row.get(0)
}

/// A scope name no run has used, asserted empty before the suite fills it.
///
/// Panics -- deliberately, and before any case runs -- if the bound scope already holds rows. The
/// panic is the point: it names the scope, so the next reader does not have to reconstruct a
/// collision from case failures the way this one had to be reconstructed.
pub async fn fresh_pg_scope(conn: &str, prefix: &str) -> String {
    let scope = format!("{prefix}-{}", Uuid::new_v4());
    let n = scope_row_count(conn, &scope).await;
    assert_eq!(
        n, 0,
        "scope `{scope}` is not fresh: it already holds {n} resource rows, so the suite would run \
         against state it did not write. The nonce scheme has collided -- see tests/common/mod.rs."
    );
    scope
}
