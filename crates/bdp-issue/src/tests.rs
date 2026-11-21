//! End-to-end tests over `IssueServer::handle` (no sockets — the whole wire stack minus TCP).
//! Exercises CRUD + list + the pack callables, asserting the v0.2.3 `rep<T>` shape and the
//! Outcome/Problem encodings.

use std::collections::HashMap;

use bdp_inmem::InMemScope;
use bdp_protocol::http::HttpRequest;
use serde_json::{json, Value};

use crate::server::IssueServer;

fn srv() -> IssueServer {
    IssueServer::new(InMemScope::new("inmem"), "http://127.0.0.1:0")
}

fn req(method: &str, path: &str, body: Value) -> HttpRequest {
    HttpRequest {
        method: method.into(),
        path: path.into(),
        query: HashMap::new(),
        headers: vec![],
        body: if body.is_null() { vec![] } else { serde_json::to_vec(&body).unwrap() },
    }
}

fn req_q(method: &str, path: &str, query: &[(&str, &str)]) -> HttpRequest {
    HttpRequest {
        method: method.into(),
        path: path.into(),
        query: query.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        headers: vec![],
        body: vec![],
    }
}

fn body_json(resp: &bdp_protocol::http::HttpResponse) -> Value {
    serde_json::from_slice(&resp.body).unwrap()
}

async fn create_issue(s: &IssueServer, id: &str, kind: &str, body: Value) -> Value {
    let r = s.handle(req("POST", "/", json!({
        "requestedId": { "id": id }, "type": kind, "body": body,
    }))).await;
    assert_eq!(r.status, 201, "create {id}: {}", String::from_utf8_lossy(&r.body));
    body_json(&r)
}

#[tokio::test]
async fn create_get_roundtrips_rep_t_shape() {
    let s = srv();
    let pin = create_issue(&s, "issue-1", "issue/bug", json!({ "title": "boom", "status": "open", "priority": 2 })).await;
    assert_eq!(pin["id"], "issue-1");
    assert!(pin["rev"].is_string(), "create returns a pinned ref");

    let r = s.handle(req("GET", "/issue-1", Value::Null)).await;
    assert_eq!(r.status, 200);
    let rep = body_json(&r);
    // v0.2.3 rep<T>: body (NOT properties), type a PathString, computed folded in.
    assert_eq!(rep["type"], "issue/bug");
    assert_eq!(rep["body"]["title"], "boom");
    assert_eq!(rep["body"]["status"], "open");
    assert_eq!(rep["body"]["isBlocked"], json!(false));
    assert_eq!(rep["body"]["blockedByCount"], json!(0));
    assert!(rep["id"]["id"] == "issue-1" && rep["id"]["rev"].is_string());
    assert!(rep.get("properties").is_none(), "must be `body`, not `properties`");
    assert_eq!(rep["storageClass"], json!({ "ephemeral": {} }));
}

#[tokio::test]
async fn missing_get_is_404_problem() {
    let s = srv();
    let r = s.handle(req("GET", "/nope", Value::Null)).await;
    assert_eq!(r.status, 404);
    assert_eq!(body_json(&r)["code"], "not-found");
}

#[tokio::test]
async fn list_filters_by_type_and_field() {
    let s = srv();
    create_issue(&s, "b1", "issue/bug", json!({ "title": "b", "status": "open", "priority": 1 })).await;
    create_issue(&s, "t1", "issue/task", json!({ "title": "t", "status": "open", "priority": 1 })).await;

    // list now returns a `source<Resource>` Page {items, cursor, head} (pin 26/N).
    let all = body_json(&s.handle(req_q("GET", "/", &[])).await);
    assert_eq!(all["items"].as_array().unwrap().len(), 2);
    assert_eq!(all["head"], json!(true));
    assert!(all["cursor"].is_null());

    let bugs = body_json(&s.handle(req_q("GET", "/", &[("type", "issue/bug")])).await);
    assert_eq!(bugs["items"].as_array().unwrap().len(), 1);
    assert_eq!(bugs["items"][0]["id"]["id"], "b1");

    let open = body_json(&s.handle(req_q("GET", "/", &[("where.body.status", "open")])).await);
    assert_eq!(open["items"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn list_paginates_with_cursor() {
    let s = srv();
    for id in ["a", "b", "c"] {
        create_issue(&s, id, "issue/task", json!({ "title": id, "status": "open", "priority": 2 })).await;
    }
    // first page of 2 → head:false, cursor = last emitted id "b".
    let p1 = body_json(&s.handle(req_q("GET", "/", &[("limit", "2")])).await);
    let ids: Vec<&str> = p1["items"].as_array().unwrap().iter().map(|r| r["id"]["id"].as_str().unwrap()).collect();
    assert_eq!(ids, vec!["a", "b"]);
    assert_eq!(p1["head"], json!(false));
    assert_eq!(p1["cursor"], "b");

    // resume after "b" → "c", head:true.
    let p2 = body_json(&s.handle(req_q("GET", "/", &[("limit", "2"), ("cursor", "b")])).await);
    let ids: Vec<&str> = p2["items"].as_array().unwrap().iter().map(|r| r["id"]["id"].as_str().unwrap()).collect();
    assert_eq!(ids, vec!["c"]);
    assert_eq!(p2["head"], json!(true));
    assert!(p2["cursor"].is_null());
}

#[tokio::test]
async fn claim_close_reopen_lifecycle_and_outcomes() {
    let s = srv();
    create_issue(&s, "i1", "issue/task", json!({ "title": "x", "status": "open", "priority": 2 })).await;

    // claim → success, status in_progress, lease recorded
    let r = s.handle(req("POST", "/issue/claim:call", json!({
        "arguments": [{ "name": "issue", "value": { "id": "i1" } }],
        "provenance": { "principals": [{ "id": "alice" }], "inception": "unknown", "committedAt": "" }
    }))).await;
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let reply = body_json(&r);
    assert_eq!(reply["outcome"]["kind"], "success");
    assert_eq!(reply["outcome"]["value"]["body"]["status"], "in_progress");

    // a second claim by bob → declared failure already-claimed (409)
    let r = s.handle(req("POST", "/issue/claim:call", json!({
        "arguments": [{ "name": "issue", "value": { "id": "i1" } }],
        "provenance": { "principals": [{ "id": "bob" }], "inception": "unknown", "committedAt": "" }
    }))).await;
    assert_eq!(r.status, 409);
    assert_eq!(body_json(&r)["outcome"], json!({ "kind": "failure", "error": "already-claimed" }));

    // close → success
    let r = s.handle(req("POST", "/issue/close:call", json!({
        "arguments": [{ "name": "issue", "value": { "id": "i1" } }, { "name": "closeReason", "value": "done" }]
    }))).await;
    assert_eq!(r.status, 200);
    assert_eq!(body_json(&r)["outcome"]["value"]["body"]["closeReason"], "done");

    // close again → already-closed
    let r = s.handle(req("POST", "/issue/close:call", json!({
        "arguments": [{ "name": "issue", "value": { "id": "i1" } }]
    }))).await;
    assert_eq!(body_json(&r)["outcome"], json!({ "kind": "failure", "error": "already-closed" }));

    // reopen → success
    let r = s.handle(req("POST", "/issue/reopen:call", json!({
        "arguments": [{ "name": "issue", "value": { "id": "i1" } }]
    }))).await;
    assert_eq!(body_json(&r)["outcome"]["kind"], "success");
    assert!(body_json(&r)["outcome"]["value"]["body"].get("closedAt").is_none());
}

#[tokio::test]
async fn unknown_operation_is_predispatch_problem() {
    let s = srv();
    let r = s.handle(req("POST", "/issue/nope:call", json!({ "arguments": [] }))).await;
    assert_eq!(r.status, 404);
    assert_eq!(body_json(&r)["code"], "operation-not-found");
}

#[tokio::test]
async fn dep_add_blocks_and_ready_reflects_it() {
    let s = srv();
    create_issue(&s, "a", "issue/task", json!({ "title": "a", "status": "open", "priority": 2 })).await;
    create_issue(&s, "b", "issue/task", json!({ "title": "b", "status": "open", "priority": 2 })).await;

    // both ready initially
    let ready = body_json(&s.handle(req("POST", "/issue/ready:call", json!({ "arguments": [] }))).await);
    assert_eq!(ready["outcome"]["value"].as_array().unwrap().len(), 2);

    // a Blocks b  — SETTLED direction: "source blocks target" (source is the blocker, ready;
    // target is blocked, depends on the source). So a is the blocker (ready), b is blocked.
    let r = s.handle(req("POST", "/issue/dep/add:call", json!({
        "arguments": [
            { "name": "source", "value": { "id": "a" } },
            { "name": "target", "value": { "id": "b" } },
            { "name": "type", "value": "Blocks" }
        ]
    }))).await;
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(body_json(&r)["outcome"]["value"]["type"], "dependency/ready-affecting/hard-blocking/blocks");

    // b (the target) is blocked by its unclosed blocker a; a (the source/blocker) is NOT blocked.
    let b = body_json(&s.handle(req("GET", "/b", Value::Null)).await);
    assert_eq!(b["body"]["isBlocked"], json!(true));
    assert_eq!(b["body"]["blockedByCount"], json!(1));
    let a = body_json(&s.handle(req("GET", "/a", Value::Null)).await);
    assert_eq!(a["body"]["isBlocked"], json!(false));

    // ready now only a (the blocker); b is held back
    let ready = body_json(&s.handle(req("POST", "/issue/ready:call", json!({ "arguments": [] }))).await);
    let ids: Vec<&str> = ready["outcome"]["value"].as_array().unwrap().iter().map(|r| r["id"]["id"].as_str().unwrap()).collect();
    assert_eq!(ids, vec!["a"]);

    // blocked list shows b
    let blocked = body_json(&s.handle(req("POST", "/issue/blocked:call", json!({ "arguments": [] }))).await);
    assert_eq!(blocked["outcome"]["value"][0]["id"]["id"], "b");

    // close a (the blocker) → b unblocked again
    s.handle(req("POST", "/issue/close:call", json!({ "arguments": [{ "name": "issue", "value": { "id": "a" } }] }))).await;
    let b = body_json(&s.handle(req("GET", "/b", Value::Null)).await);
    assert_eq!(b["body"]["isBlocked"], json!(false));
}

#[tokio::test]
async fn ready_excludes_claimed_issues() {
    let s = srv();
    create_issue(&s, "r1", "issue/task", json!({ "title": "a", "status": "open", "priority": 2 })).await;
    create_issue(&s, "r2", "issue/task", json!({ "title": "b", "status": "open", "priority": 2 })).await;
    // both ready initially
    let ready = body_json(&s.handle(req("POST", "/issue/ready:call", json!({ "arguments": [] }))).await);
    assert_eq!(ready["outcome"]["value"].as_array().unwrap().len(), 2);

    // claim r1 → it leaves the claimable frontier
    s.handle(req("POST", "/issue/claim:call", json!({
        "arguments": [{ "name": "issue", "value": { "id": "r1" } }],
        "provenance": { "principals": [{ "id": "alice" }], "inception": "unknown", "committedAt": "" }
    }))).await;
    let ready = body_json(&s.handle(req("POST", "/issue/ready:call", json!({ "arguments": [] }))).await);
    let ids: Vec<&str> = ready["outcome"]["value"].as_array().unwrap().iter().map(|r| r["id"]["id"].as_str().unwrap()).collect();
    assert_eq!(ids, vec!["r2"], "claimed r1 must drop out of ready");

    // release r1 → back in the frontier
    s.handle(req("POST", "/issue/unclaim:call", json!({
        "arguments": [{ "name": "issue", "value": { "id": "r1" } }],
        "provenance": { "principals": [{ "id": "alice" }], "inception": "unknown", "committedAt": "" }
    }))).await;
    let ready = body_json(&s.handle(req("POST", "/issue/ready:call", json!({ "arguments": [] }))).await);
    assert_eq!(ready["outcome"]["value"].as_array().unwrap().len(), 2, "released r1 returns to ready");
}

#[tokio::test]
async fn comment_and_dep_remove_fault_on_missing_ref() {
    let s = srv();
    // comment on a nonexistent issue → not-found (no dangling annotation)
    let r = s.handle(req("POST", "/issue/comment:call", json!({
        "arguments": [{ "name": "issue", "value": { "id": "ghost" } }, { "name": "body", "value": "x" }]
    }))).await;
    assert_eq!(r.status, 404);
    assert_eq!(body_json(&r)["code"], "not-found");

    // dep/remove of a never-created dependency → not-found (no phantom tombstone)
    let r = s.handle(req("POST", "/issue/dep/remove:call", json!({
        "arguments": [{ "name": "dependency", "value": { "id": "dep-blocks-no-such" } }]
    }))).await;
    assert_eq!(r.status, 404);
    assert_eq!(body_json(&r)["code"], "not-found");
}

#[tokio::test]
async fn dep_add_cycle_is_would_cycle_failure() {
    let s = srv();
    create_issue(&s, "x", "issue/task", json!({ "title": "x", "status": "open", "priority": 2 })).await;
    create_issue(&s, "y", "issue/task", json!({ "title": "y", "status": "open", "priority": 2 })).await;
    // x Blocks y
    s.handle(req("POST", "/issue/dep/add:call", json!({
        "arguments": [{ "name": "source", "value": { "id": "x" } }, { "name": "target", "value": { "id": "y" } }, { "name": "type", "value": "Blocks" }]
    }))).await;
    // y Blocks x → would-cycle
    let r = s.handle(req("POST", "/issue/dep/add:call", json!({
        "arguments": [{ "name": "source", "value": { "id": "y" } }, { "name": "target", "value": { "id": "x" } }, { "name": "type", "value": "Blocks" }]
    }))).await;
    assert_eq!(r.status, 409);
    assert_eq!(body_json(&r)["outcome"], json!({ "kind": "failure", "error": "would-cycle" }));
}

#[tokio::test]
async fn comment_is_rev_neutral_on_the_issue() {
    let s = srv();
    let pin = create_issue(&s, "i", "issue/task", json!({ "title": "x", "status": "open", "priority": 2 })).await;
    let rev_before = pin["rev"].as_str().unwrap().to_string();

    let r = s.handle(req("POST", "/issue/comment:call", json!({
        "arguments": [{ "name": "issue", "value": { "id": "i" } }, { "name": "body", "value": "nice" }],
        "provenance": { "principals": [{ "id": "alice" }], "inception": "unknown", "committedAt": "" }
    }))).await;
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let reply = body_json(&r);
    assert_eq!(reply["outcome"]["value"]["body"]["body"], "nice");
    assert_eq!(reply["outcome"]["value"]["body"]["author"], "alice");

    // the issue's head revision is UNCHANGED — the comment is a separate resource.
    let iss = body_json(&s.handle(req("GET", "/i", Value::Null)).await);
    assert_eq!(iss["id"]["rev"].as_str().unwrap(), rev_before, "comment must not advance the issue rev");
}

#[tokio::test]
async fn computed_projections_materialize_into_body() {
    let s = srv();
    create_issue(&s, "i", "issue/task", json!({ "title": "x", "status": "open", "priority": 2 })).await;
    create_issue(&s, "dep-target", "issue/task", json!({ "title": "d", "status": "open", "priority": 2 })).await;

    // a comment (via the op) and a label (via generic create sugar) pointing at `i`
    s.handle(req("POST", "/issue/comment:call", json!({
        "arguments": [{ "name": "issue", "value": { "id": "i" } }, { "name": "body", "value": "hi" }]
    }))).await;
    s.handle(req("POST", "/", json!({
        "requestedId": { "id": "lbl-urgent" }, "type": "issue-label",
        "body": { "issue": { "id": "i" }, "name": "urgent" }
    }))).await;
    // a dependency sourced from `i`
    s.handle(req("POST", "/issue/dep/add:call", json!({
        "arguments": [{ "name": "source", "value": { "id": "i" } }, { "name": "target", "value": { "id": "dep-target" } }, { "name": "type", "value": "Related" }]
    }))).await;

    let rep = body_json(&s.handle(req("GET", "/i", Value::Null)).await);
    let b = &rep["body"];
    assert_eq!(b["comments"].as_array().unwrap().len(), 1, "comments projection");
    assert_eq!(b["labels"][0]["id"], "lbl-urgent", "labels projection is a ref array");
    assert_eq!(b["dependencies"].as_array().unwrap().len(), 1, "dependencies projection");

    // a comment/label resource itself must NOT get issue computed fields folded in
    let lbl = body_json(&s.handle(req("GET", "/lbl-urgent", Value::Null)).await);
    assert!(lbl["body"].get("isBlocked").is_none(), "issue-label must not be treated as an Issue");
    assert_eq!(lbl["type"], "issue-label");
}

#[tokio::test]
async fn readonly_members_ignored_on_write_f5() {
    let s = srv();
    create_issue(&s, "i", "issue/task", json!({ "title": "x", "status": "open", "priority": 2 })).await;
    // read back the materialized rep (body now carries isBlocked/labels/… computed members)
    let rep = body_json(&s.handle(req("GET", "/i", Value::Null)).await);
    assert_eq!(rep["body"]["isBlocked"], json!(false));

    // put the WHOLE materialized body back verbatim — must succeed (read-only members ignored)
    let put_body = json!({ "type": rep["type"], "body": rep["body"] });
    let r = s.handle(req("PUT", "/i", put_body)).await;
    assert_eq!(r.status, 200, "get->put round-trip must be safe: {}", String::from_utf8_lossy(&r.body));

    // the stored body must NOT have frozen the computed members (they recompute on read)
    let after = body_json(&s.handle(req("GET", "/i", Value::Null)).await);
    assert_eq!(after["body"]["isBlocked"], json!(false));
    assert_eq!(after["body"]["title"], "x");

    // a patch targeting a read-only /body member is IGNORED, not faulted
    let r = s.handle(req("PATCH", "/i", json!([
        { "op": "replace", "path": "/body/isBlocked", "value": true },
        { "op": "add", "path": "/body/notes", "value": "kept" }
    ]))).await;
    assert_eq!(r.status, 200, "read-only patch op is dropped, not faulted");
    let after = body_json(&s.handle(req("GET", "/i", Value::Null)).await);
    assert_eq!(after["body"]["isBlocked"], json!(false), "computed not overridden by patch");
    assert_eq!(after["body"]["notes"], "kept", "the real op still applied");
}

#[tokio::test]
async fn stats_aggregates() {
    let s = srv();
    create_issue(&s, "o1", "issue/bug", json!({ "title": "a", "status": "open", "priority": 2 })).await;
    create_issue(&s, "o2", "issue/task", json!({ "title": "b", "status": "open", "priority": 2 })).await;
    create_issue(&s, "c1", "issue/task", json!({ "title": "c", "status": "closed", "priority": 2, "closedAt": "2026-01-01T00:00:00Z" })).await;

    let r = s.handle(req("POST", "/issue/stats:call", json!({ "arguments": [] }))).await;
    assert_eq!(r.status, 200);
    let stats = &body_json(&r)["outcome"]["value"];
    assert_eq!(stats["total"], 3);
    assert_eq!(stats["open"], 2);
    assert_eq!(stats["closed"], 1);
    assert_eq!(stats["byType"]["issue/task"], 2);
}

#[tokio::test]
async fn put_then_patch_roundtrip() {
    let s = srv();
    s.handle(req("PUT", "/p1", json!({ "type": "issue/task", "body": { "title": "v1", "status": "open", "priority": 2 } }))).await;
    let r = s.handle(req("PATCH", "/p1", json!([
        { "op": "add", "path": "/body/status", "value": "in_progress" }
    ]))).await;
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let iss = body_json(&s.handle(req("GET", "/p1", Value::Null)).await);
    assert_eq!(iss["body"]["status"], "in_progress");
    assert_eq!(iss["body"]["title"], "v1");

    // patching /type is refused (flagged not-wired)
    let r = s.handle(req("PATCH", "/p1", json!([{ "op": "replace", "path": "/type", "value": "issue/bug" }]))).await;
    assert_eq!(r.status, 422);
}

// ---- stdlib pack (query / search / graph / batch) over the wire -----------------

#[tokio::test]
async fn discovery_merges_the_stdlib_pack() {
    let s = srv();
    let doc = body_json(&s.handle(req("GET", "/sys/capabilities", Value::Null)).await);
    let packs = doc["packs"].as_array().unwrap();
    let names: Vec<&str> = packs.iter().map(|p| p["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"issue") && names.contains(&"stdlib"), "both packs advertised: {names:?}");

    let stdlib = packs.iter().find(|p| p["name"] == "stdlib").unwrap();
    assert_eq!(stdlib["limits"]["maxGraphDepth"], 32);
    assert_eq!(stdlib["limits"]["via"], false);
    assert_eq!(stdlib["limits"]["searchModes"][0], "lexical");
    // `packs[].operations` is authoritative — the legacy top-level `operations` list is dropped.
    assert!(doc.get("operations").is_none(), "legacy top-level operations list must be gone");
    let ops: Vec<&str> = stdlib["operations"].as_array().unwrap().iter().map(|o| o["path"].as_str().unwrap()).collect();
    assert!(ops.contains(&"stdlib/query") && ops.contains(&"stdlib/batch"));
    // `apply` (runtime-native atomic write) must NOT be advertised as a wire capability.
    let caps: Vec<String> = doc["capabilities"].as_array().unwrap().iter()
        .map(|c| c.as_object().and_then(|o| o.keys().next().cloned()).unwrap_or_else(|| c.as_str().unwrap_or("").to_string()))
        .collect();
    assert!(!caps.iter().any(|c| c == "apply"), "apply must not be in advertised caps: {caps:?}");
    // the dependency rel<> hierarchy is emitted so `type list` is honest.
    let issue_pack = packs.iter().find(|p| p["name"] == "issue").unwrap();
    let types: Vec<&str> = issue_pack["types"].as_array().unwrap().iter().map(|t| t["type"].as_str().unwrap()).collect();
    assert!(types.contains(&"dependency") && types.contains(&"dependency/ready-affecting/hard-blocking/blocks"));
    // the type-level edge sugar is `edgeFlags`, disambiguated from the `dep edges` op.
    let issue_type = issue_pack["types"].as_array().unwrap().iter().find(|t| t["type"] == "issue").unwrap();
    assert!(issue_type.get("edgeFlags").is_some() && issue_type.get("edges").is_none());
}

#[tokio::test]
async fn wire_refs_never_leak_internal_scope_name() {
    let s = srv(); // scope name "inmem"
    let pin = create_issue(&s, "a", "issue/task", json!({ "title": "a", "status": "open", "priority": 1 })).await;
    assert!(pin.get("scope").is_none(), "create ref must not carry the internal scope name");

    let got = body_json(&s.handle(req("GET", "/a", Value::Null)).await);
    assert!(got["id"].get("scope").is_none(), "get rep id is This (absent scope), not 'inmem'");

    let page = body_json(&s.handle(req_q("GET", "/", &[])).await);
    for item in page["items"].as_array().unwrap() {
        assert!(item["id"].get("scope").is_none(), "list item id must not leak 'inmem': {item}");
    }
}

#[tokio::test]
async fn stdlib_query_over_the_wire() {
    let s = srv();
    create_issue(&s, "a", "issue/bug", json!({ "title": "deploy", "status": "open", "priority": 1 })).await;
    create_issue(&s, "b", "issue/task", json!({ "title": "docs", "status": "closed", "priority": 2 })).await;

    // query: open issues — FieldPath is a segment ARRAY, kind-tagged QueryExpr.
    let r = s.handle(req("POST", "/stdlib/query:call", json!({ "arguments": [
        { "name": "where", "value": { "kind": "cond", "condition":
            { "kind": "compare", "field": ["body", "status"], "op": "eq", "value": "open" } } }
    ]}))).await;
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let reply = body_json(&r);
    assert_eq!(reply["outcome"]["kind"], "success");
    // query returns a source<Resource> Page {items, cursor, head} (pin 26/N).
    let page = &reply["outcome"]["value"];
    assert_eq!(page["head"], json!(true));
    let got = page["items"].as_array().unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0]["id"]["id"], "a");
    assert_eq!(got[0]["type"], "issue/bug");

    // count mirrors it.
    let r = s.handle(req("POST", "/stdlib/count:call", json!({ "arguments": [
        { "name": "where", "value": { "kind": "cond", "condition": { "kind": "isType", "type": "issue" } } }
    ]}))).await;
    assert_eq!(body_json(&r)["outcome"]["value"]["count"], 2);
}

#[tokio::test]
async fn stdlib_graph_walks_dependencies_over_the_wire() {
    let s = srv();
    create_issue(&s, "a", "issue/task", json!({ "title": "a", "status": "open", "priority": 2 })).await;
    create_issue(&s, "b", "issue/task", json!({ "title": "b", "status": "open", "priority": 2 })).await;
    s.handle(req("POST", "/issue/dep/add:call", json!({ "arguments": [
        { "name": "source", "value": { "id": "a" } }, { "name": "target", "value": { "id": "b" } }, { "name": "type", "value": "Blocks" }
    ]}))).await;

    let r = s.handle(req("POST", "/stdlib/graph:call", json!({ "arguments": [
        { "name": "root", "value": { "id": "a" } }, { "name": "direction", "value": "out" }
    ]}))).await;
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let sub = &body_json(&r)["outcome"]["value"];
    assert_eq!(sub["nodes"].as_array().unwrap().len(), 2);
    assert_eq!(sub["edges"][0]["source"], "a");
    assert_eq!(sub["edges"][0]["target"], "b");
    assert_eq!(sub["edges"][0]["type"], "dependency/ready-affecting/hard-blocking/blocks");
}

#[tokio::test]
async fn stdlib_batch_fans_out_into_issue_ops() {
    let s = srv();
    create_issue(&s, "a", "issue/task", json!({ "title": "a", "status": "open", "priority": 2 })).await;
    create_issue(&s, "b", "issue/task", json!({ "title": "b", "status": "open", "priority": 2 })).await;

    // a non-atomic batch: claim a (ok), claim a ghost (per-item fault), close b (ok).
    let r = s.handle(req("POST", "/stdlib/batch:call", json!({ "arguments": [
        { "name": "items", "value": [
            { "id": "c1", "op": "issue/claim", "arguments": [{ "name": "issue", "value": { "id": "a" } }] },
            { "id": "c2", "op": "issue/claim", "arguments": [{ "name": "issue", "value": { "id": "ghost" } }] },
            { "id": "c3", "op": "issue/close", "arguments": [{ "name": "issue", "value": { "id": "b" } }] }
        ]}
    ]}))).await;
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let results = body_json(&r)["outcome"]["value"].as_array().unwrap().clone();
    assert_eq!(results.len(), 3);
    assert_eq!(results[0]["id"], "c1");
    assert_eq!(results[0]["outcome"]["kind"], "success");
    assert_eq!(results[1]["id"], "c2");
    assert_eq!(results[1]["outcome"]["kind"], "fault"); // ghost → per-item fault, batch continues
    assert_eq!(results[1]["outcome"]["problem"]["code"], "not-found");
    assert_eq!(results[2]["outcome"]["kind"], "success");

    // the successful items really took effect: a is in_progress, b is closed.
    assert_eq!(body_json(&s.handle(req("GET", "/a", Value::Null)).await)["body"]["status"], "in_progress");
    assert!(body_json(&s.handle(req("GET", "/b", Value::Null)).await)["body"]["closedAt"].is_string());
}

#[tokio::test]
async fn stdlib_batch_atomic_is_forward_faulted() {
    let s = srv();
    let r = s.handle(req("POST", "/stdlib/batch:call", json!({ "arguments": [
        { "name": "items", "value": [] }, { "name": "atomic", "value": true }
    ]}))).await;
    assert_eq!(r.status, 422);
    assert_eq!(body_json(&r)["code"], "atomic-unsupported");
}
