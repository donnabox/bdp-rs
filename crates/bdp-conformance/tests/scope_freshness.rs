//! The pg runners' freshness precondition, driven over BOTH of its arms.
//!
//! `common::fresh_pg_scope` is the guard that would have caught the 2026-11-26 grid run that
//! reported `495 pass · 18 fail · 99 skip` -- a PID-reused scope name bound to 87 rows an earlier
//! run had left behind (see `common/mod.rs`). A guard like that is easy to ship in a state where it
//! cannot fail: the uuid nonce means the real callers will always find zero rows, so every
//! production call takes the passing arm and the assertion never discriminates.
//!
//! So the predicate is tested where it must say NO as well as where it must say YES. Dirtying the
//! scope goes through `create` -- the real producer -- rather than a hand-written INSERT, so the
//! row the count sees is the row the suite would actually collide with.
//!
//! Skipped, not failed, when :5433 is down, matching the runners.

use bytes::Bytes;
use bdp_primitives::{BdpScope, CreateBody, Id, Kind, RawJson, ResourceId, Scope, ScopeName, RequestedId};

mod common;

const PG_CONN: &str = "host=localhost port=5433 dbname=bdp user=postgres password=bdp";
fn pg_conn() -> String { std::env::var("BDP_PG").unwrap_or_else(|_| PG_CONN.into()) }

async fn pg_up() -> bool {
    match tokio_postgres::connect(&pg_conn(), tokio_postgres::NoTls).await {
        Ok((_c, connection)) => {
            tokio::spawn(async move {
                let _ = connection.await;
            });
            true
        }
        Err(_) => false,
    }
}

fn a_resource() -> CreateBody {
    CreateBody {
        authority: Some(ResourceId::head(
            Scope::Named(ScopeName("types".into())),
            Id("Task".into()),
        )),
        r#type: Kind("Task".into()),
        body: RawJson(Bytes::from(r#"{"status":"open"}"#.to_string())),
        metadata: None,
    }
}

#[tokio::test]
async fn the_freshness_count_discriminates_an_empty_scope_from_a_dirty_one() {
    if !pg_up().await {
        eprintln!("postgres: not reachable on localhost:5433 -- skipping");
        return;
    }

    // ARM 1 (the one every real caller takes): a newly minted name holds nothing.
    let scope = common::fresh_pg_scope(&pg_conn(), "conf-freshness-probe").await;
    assert_eq!(
        common::scope_row_count(&pg_conn(), &scope).await,
        0,
        "a scope `fresh_pg_scope` just handed out must be empty"
    );

    // ARM 2 (the one the collision took, and the reason this test exists): one real write through
    // the real producer must make the same count say NO.
    let pg = bdp_postgres::PgScope::connect(&pg_conn(), scope.clone()).await.unwrap();
    pg.create(Some(RequestedId::Exact(Id("collide".into()))), a_resource()).await.unwrap();
    let n = common::scope_row_count(&pg_conn(), &scope).await;
    assert!(
        n > 0,
        "after one `create` the freshness count still reads {n}: the predicate cannot see the \
         state it exists to refuse, so the guard over it is decoration"
    );
}
