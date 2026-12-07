//! S2 and S3 against goldens, and S4's one round trip against a stub HTTP server.

use std::sync::{Arc, Mutex};

use bytes::Bytes;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use bdp_primitives::{BdpError, BdpScope, CallValue, Id, Outcome, RawJson, Request, ResourceId, Scope};
use bdp_v0::{escape, fault_code, lookup, parse_request, settle, translate, V0Request, V0Scope};

fn args(v: &[(&str, serde_json::Value)]) -> Vec<(String, serde_json::Value)> {
    v.iter().map(|(n, v)| (n.to_string(), v.clone())).collect()
}

// ---- addressing ------------------------------------------------------------------------------

#[test]
fn lookup_by_operation_path() {
    assert_eq!(lookup("sys/packages/asbuilt/getIssue").unwrap().path, "/v0/beads/issues/{id}");
    assert_eq!(lookup("/sys/packages/asbuilt/getIssue").unwrap().method, "GET");
    assert!(lookup("getIssue").is_none(), "the /sys/packages/asbuilt/ prefix is the address");
    assert!(lookup("v0/getIssue").is_none(), "the pre-#727 address is not kept as an alias");
    assert!(lookup("sys/packages/asbuilt/noSuchOp").is_none());
    assert!(lookup("sys/packages/asbuilt/watchEvents").is_none(), "the streaming operation is refused pre-dispatch");
}

// ---- S2 --------------------------------------------------------------------------------------

#[test]
fn path_argument_is_one_escaped_segment() {
    let op = lookup("sys/packages/asbuilt/getIssue").unwrap();
    let r = translate(op, &args(&[("id", json!("xx-foo"))])).unwrap();
    assert_eq!(r, V0Request { method: "GET", path_and_query: "/v0/beads/issues/xx-foo".into(), headers: vec![], body: None });
    // A `/`, `?` or `:` in an id cannot reshape the URL.
    let r = translate(op, &args(&[("id", json!("a/b?c:d"))])).unwrap();
    assert_eq!(r.path_and_query, "/v0/beads/issues/a%2Fb%3Fc%3Ad");
    // The literal text after the parameter is kept as written.
    let claim = lookup("sys/packages/asbuilt/claimIssue").unwrap();
    let r = translate(claim, &args(&[("id", json!("xx-1")), ("actor", json!("me"))])).unwrap();
    assert_eq!(r.path_and_query, "/v0/beads/issues/xx-1:claim");
    assert_eq!(r.method, "POST");
    assert_eq!(r.body, Some(json!({ "actor": "me" })));
}

#[test]
fn setting_key_with_dots_is_one_segment() {
    let op = lookup("sys/packages/asbuilt/getSetting").unwrap();
    let r = translate(op, &args(&[("key", json!("status.custom"))])).unwrap();
    assert_eq!(r.path_and_query, "/v0/beads/config/status.custom");
}

#[test]
fn query_scalars_and_booleans() {
    let op = lookup("sys/packages/asbuilt/getIssue").unwrap();
    let r = translate(op, &args(&[("id", json!("xx-1")), ("include_comments", json!(true))])).unwrap();
    assert_eq!(r.path_and_query, "/v0/beads/issues/xx-1?include_comments=true");
}

#[test]
fn query_array_is_sent_repeated() {
    // Find a query array parameter in the generated table rather than naming one by hand.
    let (op, name) = bdp_v0::OPERATIONS
        .iter()
        .find_map(|o| {
            o.params
                .iter()
                .find(|p| p.loc == bdp_v0::Loc::Query && p.shape == bdp_v0::Shape::Array)
                .map(|p| (o, p.name))
        })
        .expect("the spec has at least one array query parameter");
    let mut a = args(&[(name, json!(["x", "y z"]))]);
    for p in op.params.iter().filter(|p| p.loc == bdp_v0::Loc::Path) {
        a.push((p.name.to_string(), json!("p")));
    }
    let r = translate(op, &a).unwrap();
    let q = r.path_and_query.split_once('?').unwrap().1;
    assert_eq!(q, format!("{n}=x&{n}=y%20z", n = escape(name)));
    // Given twice as scalars, it also repeats.
    a.push((name.to_string(), json!("w")));
    let r = translate(op, &a).unwrap();
    assert!(r.path_and_query.ends_with(&format!("&{}=w", escape(name))));
}

#[test]
fn body_members_by_name_and_empty_body_still_sent() {
    let op = lookup("sys/packages/asbuilt/createIssue").unwrap();
    let r = translate(op, &args(&[("actor", json!("me")), ("title", json!("Hello")), ("priority", json!(2))])).unwrap();
    assert_eq!(r.method, "POST");
    assert_eq!(r.path_and_query, "/v0/beads/issues");
    assert_eq!(r.body, Some(json!({ "actor": "me", "title": "Hello", "priority": 2 })));
    // No member at all: bd, not the bridge, answers the missing `actor`/`title`.
    assert_eq!(translate(op, &[]).unwrap().body, Some(json!({})));
}

#[test]
fn pre_dispatch_refusals() {
    let op = lookup("sys/packages/asbuilt/getIssue").unwrap();
    let param = |e: BdpError| match e {
        BdpError::InvalidParameter { param, .. } => param,
        other => panic!("expected invalid-parameter, got {other:?}"),
    };
    assert_eq!(param(translate(op, &[]).unwrap_err()), "id");
    assert_eq!(param(translate(op, &args(&[("id", json!("a")), ("bogus", json!(1))])).unwrap_err()), "bogus");
    assert_eq!(param(translate(op, &args(&[("id", json!("a")), ("id", json!("b"))])).unwrap_err()), "id");
    assert_eq!(param(translate(op, &args(&[("id", json!({"x": 1}))])).unwrap_err()), "id");
    assert_eq!(param(translate(op, &args(&[("id", json!(null))])).unwrap_err()), "id");
}

#[test]
fn request_parsing() {
    let req = |v: serde_json::Value| Request(RawJson(Bytes::from(serde_json::to_vec(&v).unwrap())));
    let got = parse_request(&req(json!({
        "arguments": {"id":"xx-1" }, "async": false, "idempotencyKey": "k"
    })))
    .unwrap();
    assert_eq!(got, args(&[("id", json!("xx-1"))]));
    assert!(matches!(
        parse_request(&req(json!({ "arguments": {}, "async": true }))),
        Err(BdpError::InvalidParameter { .. })
    ));
    assert!(matches!(parse_request(&req(json!({ "arguments": ["bad"] }))), Err(BdpError::Unprocessable(_))));
}

// ---- S3 --------------------------------------------------------------------------------------

fn problem(status: u16, code: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "type": "about:blank", "status": status, "title": "T", "code": code,
        "detail": "d", "request_id": "r1"
    }))
    .unwrap()
}

#[test]
fn success_carries_the_json_body() {
    let op = lookup("sys/packages/asbuilt/getIssue").unwrap();
    match settle(op, 200, br#"{"id":"xx-1"}"#) {
        Outcome::Ok(CallValue::Reply(r)) => assert_eq!(&r.0 .0[..], br#"{"id":"xx-1"}"#),
        other => panic!("{other:?}"),
    }
}

#[test]
fn declared_409_is_failure_verbatim() {
    let op = lookup("sys/packages/asbuilt/claimIssue").unwrap();
    let body = problem(409, "already_claimed");
    match settle(op, 409, &body) {
        Outcome::Refused(r) => assert_eq!(&r.0 .0[..], &body[..]),
        other => panic!("{other:?}"),
    }
}

#[test]
fn undeclared_409_and_every_other_error_is_fault_with_v0_member() {
    let cases: [(&str, u16, &str, u16, &str); 5] = [
        // An op that declares 409, sent a 409 code it does NOT declare for it.
        ("sys/packages/asbuilt/claimIssue", 409, "not_closable", 409, "identity-taken"),
        // An op with no 409 at all.
        ("sys/packages/asbuilt/getIssue", 409, "already_claimed", 409, "identity-taken"),
        ("sys/packages/asbuilt/getIssue", 404, "not_found", 404, "resource-not-found"),
        ("sys/packages/asbuilt/getIssue", 400, "invalid_argument", 400, "invalid-parameter"),
        ("sys/packages/asbuilt/getContext", 503, "busy", 503, "temporarily-unavailable"),
    ];
    for (path, v0_status, v0_code, want_status, want_code) in cases {
        let body = problem(v0_status, v0_code);
        match settle(lookup(path).unwrap(), v0_status, &body) {
            Outcome::Fault(BdpError::Upstream { status, code, extensions, detail, .. }) => {
                assert_eq!((status, code), (want_status, want_code), "{path} {v0_status} {v0_code}");
                let back: serde_json::Value = serde_json::from_slice(&extensions.0).unwrap();
                assert_eq!(back, json!({ "v0": serde_json::from_slice::<serde_json::Value>(&body).unwrap() }));
                assert_eq!(detail.as_deref(), Some("d"));
            }
            other => panic!("{path} {v0_status}: {other:?}"),
        }
    }
}

#[test]
fn non_json_error_body_still_rides_as_v0() {
    let op = lookup("sys/packages/asbuilt/getIssue").unwrap();
    match settle(op, 502, b"Bad Gateway") {
        Outcome::Fault(BdpError::Upstream { status: 503, extensions, .. }) => {
            assert_eq!(&extensions.0[..], br#"{"v0":"Bad Gateway"}"#)
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn fault_code_table_golden() {
    let got: Vec<(u16, u16, &str)> =
        [400, 401, 403, 404, 405, 409, 410, 412, 413, 415, 429, 500, 503, 302].iter().map(|s| {
            let (st, c) = fault_code(*s);
            (*s, st, c)
        }).collect();
    assert_eq!(got, vec![
        (400, 400, "invalid-parameter"),
        (401, 401, "unauthenticated"),
        (403, 403, "forbidden"),
        (404, 404, "resource-not-found"),
        (405, 405, "capability-not-supported"),
        (409, 409, "identity-taken"),
        (410, 410, "cursor-expired"),
        (412, 412, "precondition-failed"),
        (413, 413, "request-too-large"),
        (415, 400, "malformed-request"),
        (429, 429, "rate-limited"),
        (500, 503, "temporarily-unavailable"),
        (503, 503, "temporarily-unavailable"),
        (302, 503, "temporarily-unavailable"),
    ]);
}

// ---- S4: one round trip against a stub -------------------------------------------------------

#[derive(Debug, Default, Clone)]
struct Seen {
    head: String,
    body: Vec<u8>,
}

/// A one-shot HTTP/1.1 server: records the request, answers `status` with `body`.
async fn stub(status: u16, body: &'static [u8]) -> (String, Arc<Mutex<Seen>>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let s2 = seen.clone();
    tokio::spawn(async move {
        let (mut sock, _) = l.accept().await.unwrap();
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let head_end = loop {
            let n = sock.read(&mut tmp).await.unwrap();
            buf.extend_from_slice(&tmp[..n]);
            if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break i + 4;
            }
        };
        let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
        let len = head
            .lines()
            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()))
            .unwrap_or(0);
        while buf.len() < head_end + len {
            let n = sock.read(&mut tmp).await.unwrap();
            buf.extend_from_slice(&tmp[..n]);
        }
        *s2.lock().unwrap() = Seen { head, body: buf[head_end..head_end + len].to_vec() };
        let ctype = if status < 300 { "application/json" } else { "application/problem+json" };
        let resp = format!(
            "HTTP/1.1 {status} X\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        sock.write_all(resp.as_bytes()).await.unwrap();
        sock.write_all(body).await.unwrap();
    });
    (format!("http://{addr}"), seen)
}

fn call_req(arguments: serde_json::Value) -> Request {
    Request(RawJson(Bytes::from(
        serde_json::to_vec(&json!({ "arguments": arguments, "async": false, "idempotencyKey": "k" })).unwrap(),
    )))
}

fn op_id(path: &str) -> ResourceId {
    ResourceId::head(Scope::This, Id(path.into()))
}

#[tokio::test]
async fn round_trip_success() {
    let (base, seen) = stub(200, br#"{"id":"xx-foo","title":"Hello"}"#).await;
    let s = V0Scope::new(&base).unwrap();
    let res = s.call(&op_id("sys/packages/asbuilt/getIssue"), call_req(json!({"id":"xx-foo" }))).await.unwrap();
    match res.value.unwrap().outcome {
        Outcome::Ok(CallValue::Reply(r)) => assert_eq!(&r.0 .0[..], br#"{"id":"xx-foo","title":"Hello"}"#),
        other => panic!("{other:?}"),
    }
    let seen = seen.lock().unwrap().clone();
    assert!(seen.head.starts_with("GET /v0/beads/issues/xx-foo HTTP/1.1\r\n"), "{}", seen.head);
    let ua = format!("user-agent: {}\r\n", bdp_v0::USER_AGENT).to_ascii_lowercase();
    assert!(seen.head.to_ascii_lowercase().contains(&ua), "{}", seen.head);
    assert!(bdp_v0::USER_AGENT.starts_with("bdp-v0/"));
}

#[tokio::test]
async fn round_trip_body_post() {
    let (base, seen) = stub(200, br#"{"id":"xx-1"}"#).await;
    let s = V0Scope::new(&base).unwrap();
    let res = s
        .call(&op_id("sys/packages/asbuilt/createIssue"), call_req(json!({"actor":"me","title":"Hello"})))
        .await
        .unwrap();
    assert!(matches!(res.value.unwrap().outcome, Outcome::Ok(_)));
    let seen = seen.lock().unwrap().clone();
    assert!(seen.head.starts_with("POST /v0/beads/issues HTTP/1.1\r\n"), "{}", seen.head);
    assert!(seen.head.to_ascii_lowercase().contains("content-type: application/json"));
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&seen.body).unwrap(), json!({ "actor": "me", "title": "Hello" }));
}

#[tokio::test]
async fn round_trip_not_found_is_fault() {
    let (base, _) = stub(404, br#"{"status":404,"title":"Not Found","code":"not_found","request_id":"r"}"#).await;
    let s = V0Scope::new(&base).unwrap();
    let res = s.call(&op_id("sys/packages/asbuilt/getIssue"), call_req(json!({"id":"nope" }))).await.unwrap();
    match res.value.unwrap().outcome {
        Outcome::Fault(BdpError::Upstream { status: 404, code: "resource-not-found", extensions, .. }) => {
            let v: serde_json::Value = serde_json::from_slice(&extensions.0).unwrap();
            assert_eq!(v["v0"]["code"], "not_found");
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn unknown_and_streaming_operations_are_pre_dispatch_404() {
    let s = V0Scope::new("http://127.0.0.1:9").unwrap();
    for path in ["sys/packages/asbuilt/nope", "sys/packages/asbuilt/watchEvents", "getIssue", "v0/getIssue"] {
        assert!(matches!(s.call(&op_id(path), call_req(json!({}))).await, Err(BdpError::NotFound(_))), "{path}");
    }
}

#[tokio::test]
async fn unreachable_service_is_a_fault_not_a_bare_problem() {
    // Port 9 (discard) is closed on loopback here; the request was dispatched and could not land.
    let s = V0Scope::new("http://127.0.0.1:9").unwrap();
    let res = s.call(&op_id("sys/packages/asbuilt/getContext"), call_req(json!({}))).await.unwrap();
    assert!(matches!(res.value.unwrap().outcome, Outcome::Fault(BdpError::Backend(_))));
}
