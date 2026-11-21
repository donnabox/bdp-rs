//! Unit tests for the stdlib ops over a seeded in-memory scope. The server-level end-to-end
//! (discovery merge + `batch` fan-out into the issue pack) is covered in `bdp-issue`'s tests.

use std::sync::Arc;

use bytes::Bytes;
use serde_json::{json, Map, Value};

use bdp_inmem::InMemScope;
use bdp_primitives as p;
use bdp_primitives::BdpScope;

use crate::{batch_reply, dispatch, parse_batch, StdResult};

async fn seed(scope: &InMemScope, id: &str, kind: &str, body: Value) {
    let create = p::CreateBody {
        kind: p::Kind(Arc::from(kind)),
        r#type: p::ResourceId::head(p::Scope::This, p::Id(Arc::from(""))),
        properties: p::RawJson(Bytes::from(body.to_string().into_bytes())),
        metadata: p::RawJson::default(),
    };
    scope.create(Some(p::Id(Arc::from(id))), create).await.unwrap();
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
}

/// Unwrap a Reply's success value; panic on a fault.
fn value(sr: StdResult) -> Value {
    match sr {
        StdResult::Reply { outcome, .. } => {
            assert_eq!(outcome["kind"], "success", "expected success, got {outcome}");
            outcome["value"].clone()
        }
        StdResult::Fault(f) => panic!("unexpected fault: {}", f.problem),
    }
}

fn fault_code(sr: StdResult) -> String {
    match sr {
        StdResult::Fault(f) => f.problem["code"].as_str().unwrap_or("").to_string(),
        StdResult::Reply { outcome, .. } => panic!("expected fault, got reply {outcome}"),
    }
}

async fn demo_scope() -> InMemScope {
    let s = InMemScope::new("inmem");
    seed(&s, "a", "issue/bug", json!({ "title": "deploy the auth service", "status": "open", "priority": 1, "labels": ["infra", "urgent"] })).await;
    seed(&s, "b", "issue/task", json!({ "title": "write deploy docs", "status": "closed", "priority": 3 })).await;
    seed(&s, "c", "issue/task", json!({ "title": "unrelated cleanup", "status": "open", "priority": 2 })).await;
    // a reified Blocks edge a → b.
    seed(&s, "dep1", "dependency/ready-affecting/hard-blocking/blocks",
        json!({ "source": { "id": "a" }, "target": { "id": "b" } })).await;
    s
}

/// Resource ids from a result — a `Page {items}` (query) or a bare array.
fn ids(v: &Value) -> Vec<String> {
    let arr = v.get("items").and_then(Value::as_array).or_else(|| v.as_array()).unwrap();
    arr.iter().map(|r| r["id"]["id"].as_str().unwrap().to_string()).collect()
}

#[tokio::test]
async fn query_compare_segment_array_field() {
    let s = demo_scope().await;
    // FieldPath is a segment ARRAY: ["body","status"].
    let where_ = json!({ "kind": "cond", "condition":
        { "kind": "compare", "field": ["body", "status"], "op": "eq", "value": "open" } });
    let v = value(dispatch(&s, "stdlib/query", &args(&[("where", where_)])).await);
    let mut got = ids(&v);
    got.sort();
    assert_eq!(got, vec!["a", "c"]); // dep1 has no status; b is closed
}

#[tokio::test]
async fn query_istype_prefix_and_type_filter() {
    let s = demo_scope().await;
    // isType prefix: "issue" matches issue/bug + issue/task, NOT the dependency.
    let where_ = json!({ "kind": "cond", "condition": { "kind": "isType", "type": "issue", "match": "prefix" } });
    let v = value(dispatch(&s, "stdlib/query", &args(&[("where", where_)])).await);
    assert_eq!(ids(&v).len(), 3);

    // exact match excludes subtypes.
    let where_exact = json!({ "kind": "cond", "condition": { "kind": "isType", "type": "issue", "match": "exact" } });
    let v = value(dispatch(&s, "stdlib/query", &args(&[("where", where_exact)])).await);
    assert_eq!(ids(&v).len(), 0);

    // the `type` arg is a kind-prefix pre-filter.
    let v = value(dispatch(&s, "stdlib/query", &args(&[("type", json!("issue/task"))])).await);
    let mut got = ids(&v);
    got.sort();
    assert_eq!(got, vec!["b", "c"]);
}

#[tokio::test]
async fn query_all_any_not_compose() {
    let s = demo_scope().await;
    // open AND priority < 2  → only a (priority 1). (text compare, as list.)
    let where_ = json!({ "kind": "all", "of": [
        { "kind": "cond", "condition": { "kind": "compare", "field": ["body", "status"], "op": "eq", "value": "open" } },
        { "kind": "cond", "condition": { "kind": "compare", "field": ["body", "priority"], "op": "lt", "value": "2" } },
    ]});
    let v = value(dispatch(&s, "stdlib/query", &args(&[("where", where_)])).await);
    assert_eq!(ids(&v), vec!["a"]);

    // NOT closed → everything except b.
    let where_not = json!({ "kind": "not", "expr":
        { "kind": "cond", "condition": { "kind": "compare", "field": ["body", "status"], "op": "eq", "value": "closed" } } });
    let v = value(dispatch(&s, "stdlib/query", &args(&[("where", where_not), ("type", json!("issue"))])).await);
    let mut got = ids(&v);
    got.sort();
    assert_eq!(got, vec!["a", "c"]);
}

#[tokio::test]
async fn query_contains_on_array_field() {
    let s = demo_scope().await;
    let where_ = json!({ "kind": "cond", "condition":
        { "kind": "contains", "field": ["body", "labels"], "value": "urgent" } });
    let v = value(dispatch(&s, "stdlib/query", &args(&[("where", where_)])).await);
    assert_eq!(ids(&v), vec!["a"]);
}

#[tokio::test]
async fn degenerate_flat_where_is_all_of() {
    let s = demo_scope().await;
    // a bare array of conditions == all-of.
    let where_ = json!([
        { "kind": "compare", "field": ["body", "status"], "op": "eq", "value": "open" },
        { "kind": "isType", "type": "issue/task" },
    ]);
    let v = value(dispatch(&s, "stdlib/query", &args(&[("where", where_)])).await);
    assert_eq!(ids(&v), vec!["c"]);
}

#[tokio::test]
async fn query_returns_page_and_paginates() {
    let s = demo_scope().await;
    // no limit → one Page with the whole set, head:true, cursor:null.
    let v = value(dispatch(&s, "stdlib/query", &args(&[("type", json!("issue"))])).await);
    assert_eq!(v["head"], true);
    assert!(v["cursor"].is_null());
    assert_eq!(ids(&v), vec!["a", "b", "c"]);

    // limit 2 → first page of 2, head:false, cursor = last emitted id ("b").
    let p1 = value(dispatch(&s, "stdlib/query", &args(&[("type", json!("issue")), ("limit", json!(2))])).await);
    assert_eq!(ids(&p1), vec!["a", "b"]);
    assert_eq!(p1["head"], false);
    assert_eq!(p1["cursor"], "b");

    // resume after "b" → the remaining page, head:true.
    let p2 = value(dispatch(&s, "stdlib/query",
        &args(&[("type", json!("issue")), ("limit", json!(2)), ("cursor", json!("b"))])).await);
    assert_eq!(ids(&p2), vec!["c"]);
    assert_eq!(p2["head"], true);
    assert!(p2["cursor"].is_null());
}

#[tokio::test]
async fn count_returns_scalar() {
    let s = demo_scope().await;
    let where_ = json!({ "kind": "cond", "condition": { "kind": "isType", "type": "issue" } });
    let v = value(dispatch(&s, "stdlib/count", &args(&[("where", where_)])).await);
    assert_eq!(v["count"], json!(3));
}

#[tokio::test]
async fn search_lexical_scores_and_ranks() {
    let s = demo_scope().await;
    let v = value(dispatch(&s, "stdlib/search", &args(&[("query", json!("deploy"))])).await);
    let hits = v.as_array().unwrap();
    assert_eq!(hits.len(), 2); // a and b both mention "deploy"
    for h in hits {
        assert!(h["score"].as_f64().unwrap() >= 1.0);
        assert!(h["snippet"].as_str().unwrap().to_lowercase().contains("deploy"));
    }
}

#[tokio::test]
async fn search_unknown_mode_faults() {
    let s = demo_scope().await;
    let code = fault_code(dispatch(&s, "stdlib/search",
        &args(&[("query", json!("x")), ("mode", json!("semantic"))])).await);
    assert_eq!(code, "search-mode-unsupported");
}

#[tokio::test]
async fn graph_bfs_follows_reified_edges() {
    let s = demo_scope().await;
    let v = value(dispatch(&s, "stdlib/graph",
        &args(&[("root", json!({ "id": "a" })), ("direction", json!("out"))])).await);
    // root a at depth 0, b reached at depth 1 via dep1.
    let nodes = v["nodes"].as_array().unwrap();
    let depth_of: std::collections::HashMap<&str, u64> = nodes.iter()
        .map(|n| (n["resource"]["id"]["id"].as_str().unwrap(), n["depth"].as_u64().unwrap()))
        .collect();
    assert_eq!(depth_of.get("a"), Some(&0));
    assert_eq!(depth_of.get("b"), Some(&1));
    let edges = v["edges"].as_array().unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0]["source"], "a");
    assert_eq!(edges[0]["target"], "b");
    assert_eq!(edges[0]["edge"], "dep1");

    // `in` from b reaches a.
    let v = value(dispatch(&s, "stdlib/graph",
        &args(&[("root", json!({ "id": "b" })), ("direction", json!("in"))])).await);
    let got: Vec<&str> = v["nodes"].as_array().unwrap().iter()
        .map(|n| n["resource"]["id"]["id"].as_str().unwrap()).collect();
    assert!(got.contains(&"a") && got.contains(&"b"));
}

#[tokio::test]
async fn graph_depth_bound_and_exceeded() {
    let s = demo_scope().await;
    // depth 0 → only the root.
    let v = value(dispatch(&s, "stdlib/graph",
        &args(&[("root", json!({ "id": "a" })), ("depth", json!(0))])).await);
    assert_eq!(v["nodes"].as_array().unwrap().len(), 1);

    // over the bound → fault.
    let code = fault_code(dispatch(&s, "stdlib/graph",
        &args(&[("root", json!({ "id": "a" })), ("depth", json!(999))])).await);
    assert_eq!(code, "graph-depth-exceeded");
}

#[tokio::test]
async fn graph_missing_root_faults() {
    let s = demo_scope().await;
    let code = fault_code(dispatch(&s, "stdlib/graph", &args(&[("root", json!("nope"))])).await);
    assert_eq!(code, "not-found");
}

#[tokio::test]
async fn via_is_unsupported_first_cut() {
    let s = demo_scope().await;
    let where_ = json!({ "kind": "via", "edge": "dependency", "direction": "out" });
    let code = fault_code(dispatch(&s, "stdlib/query", &args(&[("where", where_)])).await);
    assert_eq!(code, "query-capability-unsupported");
}

#[test]
fn parse_batch_rejects_atomic() {
    let a = args(&[("items", json!([])), ("atomic", json!(true))]);
    let err = parse_batch(&a).unwrap_err();
    assert_eq!(err.problem["code"], "atomic-unsupported");
}

#[test]
fn parse_batch_enforces_max() {
    let items: Vec<Value> = (0..crate::MAX_BATCH + 1).map(|i| json!({ "op": "x", "id": i.to_string() })).collect();
    let err = parse_batch(&args(&[("items", json!(items))])).unwrap_err();
    assert_eq!(err.problem["code"], "limit-exceeded"); // core's static-bound code (pin 25/N)
}

#[test]
fn parse_batch_lowers_items_subject_in_arguments() {
    // pin 25/N: the subject rides in `arguments`; a separate `target` field is dropped (ignored).
    let a = args(&[("items", json!([
        { "id": "x1", "op": "issue/claim", "arguments": [{ "name": "issue", "value": { "id": "a" } }] },
        { "op": "issue/ready", "target": { "id": "a" } },
    ]))]);
    let calls = parse_batch(&a).unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].id, "x1");
    assert_eq!(calls[0].op, "issue/claim");
    assert_eq!(calls[0].args["issue"], json!({ "id": "a" }));
    assert_eq!(calls[1].id, "1"); // index fallback
    assert!(calls[1].args.get("target").is_none(), "the dropped `target` field is not folded into args");
}

#[tokio::test]
async fn matches_regex_and_glob() {
    let s = demo_scope().await;
    // regex on the title (case-sensitive; a[a-z]+h anchored loosely).
    let where_re = json!({ "kind": "cond", "condition":
        { "kind": "matches", "field": ["body", "title"], "pattern": "auth serv", "using": "regex" } });
    let v = value(dispatch(&s, "stdlib/query", &args(&[("where", where_re)])).await);
    assert_eq!(ids(&v), vec!["a"]);

    // glob (case-insensitive): *docs matches "write deploy docs".
    let where_glob = json!({ "kind": "cond", "condition":
        { "kind": "matches", "field": ["body", "title"], "pattern": "*docs", "using": "glob" } });
    let v = value(dispatch(&s, "stdlib/query", &args(&[("where", where_glob)])).await);
    assert_eq!(ids(&v), vec!["b"]);

    // an invalid regex → bad-request (client error, not a capability fault).
    let where_bad = json!({ "kind": "cond", "condition":
        { "kind": "matches", "field": ["body", "title"], "pattern": "a(", "using": "regex" } });
    assert_eq!(fault_code(dispatch(&s, "stdlib/query", &args(&[("where", where_bad)])).await), "bad-request");

    // an unoffered match mode → match-mode-unsupported.
    let where_fuzzy = json!({ "kind": "cond", "condition":
        { "kind": "matches", "field": ["body", "title"], "pattern": "x", "using": "fuzzy" } });
    assert_eq!(fault_code(dispatch(&s, "stdlib/query", &args(&[("where", where_fuzzy)])).await), "match-mode-unsupported");
}

#[test]
fn batch_reply_shape() {
    let out = batch_reply(vec![
        ("x1".into(), json!({ "kind": "success", "value": 1 })),
        ("x2".into(), json!({ "kind": "failure", "error": "closed" })),
    ]);
    assert_eq!(out["kind"], "success");
    let arr = out["value"].as_array().unwrap();
    assert_eq!(arr[0]["id"], "x1");
    assert_eq!(arr[1]["outcome"]["kind"], "failure");
}
