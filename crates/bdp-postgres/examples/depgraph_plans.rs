//! Dependency-graph query-plan profiler for the v0.2.2 rel-as-resource model on postgres.
//!
//! Seeds a realistic issue dependency DAG through the REAL write path (`PgScope::put`, so the
//! `edges` projection is derived exactly as in production), then captures `EXPLAIN (ANALYZE,
//! BUFFERS)` for the four dep-graph query families Lydia asked about:
//!
//!   1. root -> Blocks+        — forward transitive closure (the `walk` recursive CTE)
//!   2. blocked-by             — reverse transitive closure (reverse `walk`)
//!   3. ready-work             — open issues with no OPEN blocker (anti-join over edges)
//!   4. Filter predicates      — list's isType prefix + a properties Compare
//!
//! The question under test: does the edge-resource traversal hit the `edges` indexes
//! (`edges_reverse (scope,fromprop,to_id)`, the PK `(scope,from_id,fromprop,to_id,rev)`,
//! `edges_family (scope,family)`) — or does it fall to sequential scans? If the latter, the
//! relationships-are-resources model does not hold up on postgres and we must know now.
//!
//! Run (postgres must be live on :5433, migration applied):
//!   cargo run -p bdp-postgres --example depgraph_plans
//! Optional env: BDP_PG_N (node count, default 1200), BDP_PG_CONN (connection string).

use std::collections::BTreeMap;

use bdp_postgres::{Direction, PgScope};
use bdp_primitives::*;
use bytes::Bytes;
use tokio_postgres::NoTls;

const DEFAULT_CONN: &str = "host=localhost port=5433 user=postgres password=bdp dbname=bdp";

fn body(kind: &str, props: serde_json::Value) -> CreateBody {
    CreateBody {
        authority: Some(ResourceId::head(Scope::Named(ScopeName("types".into())), Id(kind.into()))),
        r#type: Kind(kind.into()),
        body: RawJson(Bytes::from(serde_json::to_vec(&props).unwrap())),
        metadata: None,
    }
}

#[tokio::main]
async fn main() {
    let conn = std::env::var("BDP_PG_CONN").unwrap_or_else(|_| DEFAULT_CONN.to_string());
    let n: usize = std::env::var("BDP_PG_N").ok().and_then(|s| s.parse().ok()).unwrap_or(1200);
    let scope_name = format!("depgraph-{}", uuid::Uuid::new_v4());

    // A raw client for migration + EXPLAIN (the scope keeps its own client private).
    let (raw, raw_conn) = tokio_postgres::connect(&conn, NoTls).await.expect("connect raw");
    tokio::spawn(async move { let _ = raw_conn.await; });
    raw.batch_execute(include_str!("../migrations/0001_init.sql")).await.expect("migrate");

    let s = PgScope::connect(&conn, scope_name.clone()).await.expect("connect scope");

    // ---- seed a realistic DAG --------------------------------------------------------------
    // Backbone chain n{i} --blocks--> n{i+1}, plus forward cross-links to n{i+2} and n{i+7}
    // (all forward ⇒ acyclic). ~half the issues 'open', a 'bug' subtype every 5th. Each 'blocks'
    // array element becomes one edge in family "blocks" through the real derive_edges path.
    eprintln!("seeding {n} issues into scope {scope_name} (forward DAG, family=blocks) ...");
    let t0 = std::time::Instant::now();
    for i in 0..n {
        let mut blocks: Vec<serde_json::Value> = Vec::new();
        for d in [1usize, 2, 7] {
            if i + d < n {
                blocks.push(serde_json::json!({ "id": format!("n{}", i + d) }));
            }
        }
        let kind = if i % 5 == 0 { "issue/bug" } else { "issue/task" };
        let status = if i % 2 == 0 { "open" } else { "closed" };
        let props = serde_json::json!({ "status": status, "title": format!("issue {i}"), "blocks": blocks });
        s.put(ResourceId::head(Scope::This, Id(format!("n{i}").into())), body(kind, props), Guards::default())
            .await
            .unwrap_or_else(|e| panic!("put n{i}: {e:?}"));
    }
    let edge_count: i64 = raw
        .query_one("select count(*) from edges where scope=$1", &[&scope_name])
        .await
        .unwrap()
        .get(0);
    eprintln!("seeded in {:?}: {n} resources, {edge_count} edges (family=blocks)\n", t0.elapsed());

    // ---- sanity: the walk actually returns the closure --------------------------------------
    let fwd = s.walk(&ResourceId::head(Scope::This, Id("n0".into())), None, Some("blocks"), Direction::Forward, None).await.unwrap();
    let leaf = format!("n{}", n - 1);
    let rev = s.walk(&ResourceId::head(Scope::This, Id(leaf.clone().into())), None, Some("blocks"), Direction::Reverse, None).await.unwrap();
    eprintln!("walk sanity: n0 forward-closure reaches {} nodes; {leaf} blocked-by {} nodes\n", fwd.len(), rev.len());

    // ---- the four query families (EXPLAIN ANALYZE, BUFFERS) ---------------------------------
    let sc = scope_name.as_str();

    // 1. root -> Blocks+  (forward transitive closure) — the walk CTE, forward pivot.
    let q_forward = format!(
        "with recursive reach(node, d) as ( \
            select to_id, 1 from edges where scope = '{sc}' and from_id = 'n0' and family = 'blocks' \
            union \
            select e.to_id, r.d + 1 from edges e join reach r on e.from_id = r.node \
              where e.scope = '{sc}' and e.family = 'blocks' \
         ) select distinct node from reach"
    );

    // 2. blocked-by  (reverse transitive closure) — reverse pivot, seeded on to_id.
    let q_reverse = format!(
        "with recursive reach(node, d) as ( \
            select from_id, 1 from edges where scope = '{sc}' and to_id = '{leaf}' and family = 'blocks' \
            union \
            select e.from_id, r.d + 1 from edges e join reach r on e.to_id = r.node \
              where e.scope = '{sc}' and e.family = 'blocks' \
         ) select distinct node from reach"
    );

    // 3. ready-work — open issues with NO open blocker. Anti-join: for each open head, is there an
    //    inbound blocks-edge from an open head? (heads = latest live rev per id.)
    let q_ready = format!(
        "with heads as ( \
            select distinct on (id) id, op, properties \
              from resources where scope = '{sc}' order by id, ordinal desc \
         ), open_heads as ( \
            select id from heads where op <> 'delete' and properties->>'status' = 'open' \
         ) \
         select o.id from open_heads o \
         where not exists ( \
            select 1 from edges e join open_heads b on b.id = e.from_id \
              where e.scope = '{sc}' and e.family = 'blocks' and e.to_id = o.id \
         )"
    );

    // 4a. Filter: isType prefix (kind LIKE 'issue/%') over current heads — text_pattern_ops index.
    let q_istype = format!(
        "select distinct on (id) id from resources \
           where scope = '{sc}' and kind like 'issue/%' order by id, ordinal desc"
    );
    // 4b. Filter: Compare on properties.status = 'open' over current heads (jsonb path).
    let q_compare = format!(
        "select distinct on (id) id from resources \
           where scope = '{sc}' and properties->>'status' = 'open' order by id, ordinal desc"
    );

    let families: &[(&str, &str, &str)] = &[
        ("1. root -> Blocks+ (forward transitive closure)", &q_forward, "edges PK (scope,from_id,fromprop,to_id,rev) for seed + recursive step"),
        ("2. blocked-by (reverse transitive closure)", &q_reverse, "edges_reverse (scope,fromprop,to_id)"),
        ("3. ready-work (open issues, no open blocker — anti-join)", &q_ready, "heads scan + edges_reverse for the NOT EXISTS probe"),
        ("4a. Filter isType prefix (kind LIKE 'issue/%')", &q_istype, "resources_kind (kind text_pattern_ops)"),
        ("4b. Filter Compare (properties->>'status' = 'open')", &q_compare, "no jsonb index — expected seq/head scan (the baseline)"),
    ];

    println!("================================================================================");
    println!("BDP v0.2.2 rel-as-resource — postgres dep-graph query plans");
    println!("scope={scope_name}  nodes={n}  edges={edge_count}");
    println!("================================================================================");
    for (title, sql, expect) in families {
        println!("\n────────────────────────────────────────────────────────────────────────────");
        println!("{title}");
        println!("expected index: {expect}");
        println!("────────────────────────────────────────────────────────────────────────────");
        let rows = raw
            .query(&format!("explain (analyze, buffers, format text) {sql}"), &[])
            .await
            .unwrap_or_else(|e| panic!("explain failed for {title}: {e}"));
        for r in &rows {
            let line: String = r.get(0);
            println!("{line}");
        }
    }

    // ---- scan-vs-index summary --------------------------------------------------------------
    println!("\n================================================================================");
    println!("SUMMARY — scan vs index per family (parsed from the plans above)");
    println!("================================================================================");
    let mut verdict: BTreeMap<&str, (bool, bool)> = BTreeMap::new();
    for (title, sql, _) in families {
        let rows = raw
            .query(&format!("explain (analyze, format text) {sql}"), &[])
            .await
            .unwrap();
        let plan: String = rows.iter().map(|r| r.get::<_, String>(0)).collect::<Vec<_>>().join("\n");
        let seq = plan.contains("Seq Scan on edges");
        let idx = plan.contains("Index Scan") || plan.contains("Index Only Scan") || plan.contains("Bitmap Index Scan");
        verdict.insert(title, (seq, idx));
    }
    for (title, (seq_on_edges, any_index)) in &verdict {
        let mark = if *seq_on_edges { "⚠ SEQ SCAN ON edges" } else if *any_index { "✓ index-backed" } else { "· (see plan)" };
        println!("  {mark:22}  {title}");
    }
    println!("\n(⚠ a Seq Scan on `edges` in a traversal = the edge-resource model is NOT holding up.)");

    // cleanup
    let _ = raw.execute("delete from edges where scope=$1", &[&scope_name]).await;
    let _ = raw.execute("delete from resources where scope=$1", &[&scope_name]).await;
}
