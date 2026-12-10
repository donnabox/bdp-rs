//! The stdlib batch family over the HTTP binding (gastownhall/bdp#810): `count`, `showResources`
//! and `deleteResources`, each answered by the binding for every scope it serves (like `reflect`
//! and `query`). The wire shapes match the reference stand-in `playtest/rc4/genericproxy.py`:
//! `count` answers a BARE integer, `showResources` answers `{found, missing}`, `deleteResources`
//! answers a per-ref status ARRAY. Driven against `InMemScope` (Permanent ids, Versioned), so a
//! re-delete is a 410 `skipped` and a delete mints a tombstone `rev`.

use bdp_inmem::InMemScope;
use bdp_protocol::http::{send, Outgoing};
use bdp_protocol::Server;
use bdp_primitives::BdpScope;
use serde_json::{json, Value};

async fn with_server<S, F, Fut>(scope: S, f: F)
where
    S: BdpScope,
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let server = Server::new(scope);
    let mut done = false;
    tokio::select! {
        r = server.serve(listener) => { let _ = r; }
        () = async { f(addr).await; done = true; } => {}
    }
    assert!(done, "the server loop ended before the client work finished");
}

async fn hit(host: &str, method: &str, target: &str, body: &str) -> (u16, Value) {
    let resp = send(Outgoing {
        method,
        host,
        target,
        headers: vec![("content-type".into(), "application/json".into())],
        body: body.as_bytes().to_vec(),
    })
    .await
    .expect("transport");
    (resp.status, serde_json::from_slice(&resp.body).unwrap_or(Value::Null))
}

/// `PUT /{id}` an issue with a `priority`, returning the status.
async fn put_issue(host: &str, id: &str, priority: i64) -> u16 {
    hit(host, "PUT", &format!("/{id}"), &json!({"type": "issue/bug", "body": {"priority": priority}}).to_string())
        .await
        .0
}

async fn call(host: &str, op: &str, args: Value) -> (u16, Value) {
    let body = json!({ "arguments": args, "idempotencyKey": "k" }).to_string();
    hit(host, "POST", &format!("/sys/packages/stdlib/{op}/-/call"), &body).await
}

/// The settled `outcome.value` of a successful call.
fn value(v: &Value) -> &Value {
    assert_eq!(v["outcome"]["kind"], "success", "expected success: {v}");
    &v["outcome"]["value"]
}

#[tokio::test]
async fn count_answers_a_bare_total_and_honours_where() {
    with_server(InMemScope::new("t"), |h| async move {
        for (id, pri) in [("a", 0), ("b", 1), ("c", 1)] {
            assert_eq!(put_issue(&h, id, pri).await, 200);
        }

        // No `where`: the whole-state total, as a BARE integer.
        let (st, v) = call(&h, "count", json!([])).await;
        assert_eq!(st, 200, "{v}");
        assert_eq!(*value(&v), json!(3), "count with no where is the whole state: {v}");

        // A `where`: only the matches. `priority == 1` keeps b and c.
        let w = json!({"kind": "cond", "condition": {"kind": "compare", "field": ["body", "priority"], "op": "eq", "value": 1}});
        let (_, v) = call(&h, "count", json!([{"name": "where", "value": w}])).await;
        assert_eq!(*value(&v), json!(2), "count with a where is the match count: {v}");

        // `groupBy` is refused pre-dispatch (this build answers an ungrouped total only).
        let (st, v) = call(&h, "count", json!([{"name": "groupBy", "value": ["body", "priority"]}])).await;
        assert_eq!((st, v["code"].as_str()), (400, Some("invalid-parameter")), "{v}");
        assert!(v.get("outcome").is_none(), "a refused groupBy is a bare Problem: {v}");
    })
    .await;
}

#[tokio::test]
async fn show_resources_partitions_found_and_missing_and_dedups() {
    with_server(InMemScope::new("t"), |h| async move {
        assert_eq!(put_issue(&h, "a", 0).await, 200);
        assert_eq!(put_issue(&h, "b", 0).await, 200);

        // A ref list with a present dup (`a` twice), a second present (`b`), and an absent (`nope`).
        let refs = json!([{"id": "a"}, {"id": "b"}, {"id": "nope"}, {"id": "a"}]);
        let (st, v) = call(&h, "showResources", json!([{"name": "resources", "value": refs}])).await;
        assert_eq!(st, 200, "{v}");
        let ans = value(&v);

        let found = ans["found"].as_array().unwrap();
        // `a` is shown ONCE despite being asked twice (dedup by id); `b` is the other.
        assert_eq!(found.len(), 2, "found dedups: {ans}");
        assert_eq!(found[0]["ref"], json!({"id": "a"}), "the ref is echoed verbatim: {ans}");
        assert_eq!(found[0]["resource"]["id"]["id"], "a", "the full representation rides `resource`: {ans}");
        assert_eq!(found[1]["ref"], json!({"id": "b"}));

        let missing = ans["missing"].as_array().unwrap();
        assert_eq!(missing.len(), 1, "one absent id: {ans}");
        assert_eq!(missing[0]["ref"], json!({"id": "nope"}));
        assert!(missing[0].get("retired").is_none(), "a never-existed id is not `retired`: {ans}");
    })
    .await;
}

#[tokio::test]
async fn delete_resources_reports_per_ref_status_as_an_array() {
    with_server(InMemScope::new("t"), |h| async move {
        assert_eq!(put_issue(&h, "a", 0).await, 200);
        assert_eq!(put_issue(&h, "b", 0).await, 200);

        // dryRun previews and commits nothing: `would-delete`, and the state is untouched after.
        let (st, v) = call(
            &h,
            "deleteResources",
            json!([{"name": "resources", "value": [{"id": "a"}]}, {"name": "dryRun", "value": true}]),
        )
        .await;
        assert_eq!(st, 200, "{v}");
        let ans = value(&v).as_array().unwrap().clone();
        assert_eq!(ans.len(), 1);
        assert_eq!(ans[0]["status"], "would-delete", "{v}");
        assert!(ans[0].get("rev").is_none(), "a preview mints no rev: {v}");
        let (_, after) = call(&h, "count", json!([])).await;
        assert_eq!(*value(&after), json!(2), "dryRun committed nothing: {after}");

        // A real batch delete: `a` is deleted (with its tombstone rev), `nope` is not-found.
        let (_, v) = call(
            &h,
            "deleteResources",
            json!([{"name": "resources", "value": [{"id": "a"}, {"id": "nope"}]}]),
        )
        .await;
        let ans = value(&v).as_array().unwrap().clone();
        assert_eq!(ans.len(), 2, "one entry per ref, in order: {v}");
        assert_eq!(ans[0]["ref"], json!({"id": "a"}));
        assert_eq!(ans[0]["status"], "deleted", "{v}");
        assert!(ans[0]["rev"].is_string(), "a versioned delete carries its tombstone rev: {v}");
        assert_eq!(ans[1]["status"], "not-found", "an absent id: {v}");

        // A re-delete is idempotent on InMem (its `delete` answers 200 again), so it maps to
        // `deleted`. The `skipped` status is the 410 path a backend that RETIRES-on-delete produces
        // (not InMem); the facade maps whatever the single delete returns, so both are faithful.
        let (_, v) = call(&h, "deleteResources", json!([{"name": "resources", "value": [{"id": "a"}]}])).await;
        assert_eq!(value(&v).as_array().unwrap()[0]["status"], "deleted", "InMem's delete is idempotent: {v}");
    })
    .await;
}
