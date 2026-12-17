//! `call` over the HTTP binding — the v0 bridge's S5 (`bdp serve` dispatches) and S6
//! (`RemoteScope::call`), docs/bridge/02 and 03.
//!
//! The scope is [`EchoScope`], whose answer is a pure function of what reached it, so each test
//! asserts what crossed the wire in BOTH directions rather than that two ends of this crate agree.
//! Two layers, as in `roundtrip.rs`: raw HTTP for what the trait hides (status, the `Reply`
//! envelope's members, bare-Problem vs `Reply`), and the trait through `RemoteScope`.

use bdp_inmem::InMemScope;
use bdp_primitives as p;
use bdp_primitives::BdpScope;
use bdp_protocol::http::{send, Outgoing};
use bdp_protocol::testing::EchoScope;
use bdp_protocol::{RemoteScope, Server};
use bytes::Bytes;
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

async fn post(host: &str, target: &str, body: &str) -> (u16, Value) {
    let resp = send(Outgoing {
        method: "POST",
        host,
        target,
        headers: vec![("content-type".into(), "application/json".into())],
        body: body.as_bytes().to_vec(),
    })
    .await
    .expect("transport");
    (resp.status, serde_json::from_slice(&resp.body).unwrap_or(Value::Null))
}

async fn get_json(host: &str, target: &str) -> Value {
    let resp = send(Outgoing { method: "GET", host, target, headers: vec![], body: vec![] })
        .await
        .expect("transport");
    serde_json::from_slice(&resp.body).unwrap()
}

const REQ: &str = r#"{"arguments":{"a":1},"idempotencyKey":"k1"}"#;

fn request(v: Value) -> p::Request {
    p::Request(p::RawJson(Bytes::from(serde_json::to_vec(&v).unwrap())))
}

fn op(path: &str) -> p::ResourceId {
    p::ResourceId::head(p::Scope::This, p::Id(path.into()))
}

fn json_of(r: &p::RawJson) -> Value {
    serde_json::from_slice(&r.0).unwrap()
}

/// The `Reply` envelope's REQUIRED members (core.lumen#Reply: `outcome`, `cause`, `callId`).
fn assert_reply_envelope(v: &Value) {
    assert!(v["outcome"]["kind"].is_string(), "outcome is kind-tagged: {v}");
    assert!(v["cause"].as_str().is_some_and(|s| !s.is_empty()), "cause is required: {v}");
    assert!(v["callId"].as_str().is_some_and(|s| !s.is_empty()), "callId is required: {v}");
}

// ---- the wire ---------------------------------------------------------------------

#[tokio::test]
async fn the_wire_answers_each_outcome_arm_at_cores_aligned_status() {
    with_server(EchoScope, |h| async move {
        // success → 200, and the scope saw the Request EXACTLY as sent, at a multi-segment op path.
        let (st, v) = post(&h, "/echo/x/y/-/call", REQ).await;
        assert_eq!(st, 200, "{v}");
        assert_reply_envelope(&v);
        assert_eq!(v["outcome"]["kind"], "success");
        assert_eq!(v["outcome"]["value"]["operation"], "echo/x/y");
        assert_eq!(v["outcome"]["value"]["request"], serde_json::from_str::<Value>(REQ).unwrap());

        // failure → 409, the declared error under `error`.
        let (st, v) = post(&h, "/fail/x/-/call", REQ).await;
        assert_eq!(st, 409, "{v}");
        assert_reply_envelope(&v);
        assert_eq!(v["outcome"], json!({"kind":"failure","error":{"code":"echo-refused","operation":"fail/x"}}));

        // fault → the PROBLEM's status (404 here), the problem whole under `problem`, `v0` kept.
        let (st, v) = post(&h, "/fault/x/-/call", REQ).await;
        assert_eq!(st, 404, "{v}");
        assert_reply_envelope(&v);
        assert_eq!(v["outcome"]["kind"], "fault");
        let prob = &v["outcome"]["problem"];
        assert_eq!((prob["status"].as_u64(), prob["code"].as_str()), (Some(404), Some("resource-not-found")));
        assert_eq!(prob["v0"], json!({"code":"not_found","status":404}), "extension member survives");
        assert_eq!(prob["type"], "tag:bdp.dev,2026:problem/resource-not-found");

        // canceled → 200 (core aligns no status for a sync `canceled`; filed bdpbridge).
        let (st, v) = post(&h, "/cancel/x/-/call", REQ).await;
        assert_eq!((st, v["outcome"]["kind"].as_str()), (200, Some("canceled")), "{v}");

        // A caller's `causedBy` is the cause the call ran under.
        let (_, v) = post(
            &h,
            "/echo/x/-/call",
            r#"{"arguments":{},"idempotencyKey":"k2","causedBy":"cause-from-caller"}"#,
        )
        .await;
        assert_eq!(v["cause"], "cause-from-caller");

        // Two calls, two callIds.
        let (_, a) = post(&h, "/echo/x/-/call", REQ).await;
        let (_, b) = post(&h, "/echo/x/-/call", &REQ.replace("k1", "k3")).await;
        assert_ne!(a["callId"], b["callId"]);
    })
    .await;
}

#[tokio::test]
async fn a_pre_dispatch_failure_is_a_bare_problem_with_no_outcome() {
    with_server(EchoScope, |h| async move {
        let cases: [(&str, &str, u16, &str); 9] = [
            // the scope's own Err — an operation it does not have
            ("/nope/x/-/call", REQ, 404, "resource-not-found"),
            // not JSON / not an object
            ("/echo/x/-/call", "not json", 400, "malformed-request"),
            ("/echo/x/-/call", "[]", 400, "malformed-request"),
            // core.lumen#Request: `arguments` and `idempotencyKey` are REQUIRED
            ("/echo/x/-/call", r#"{"idempotencyKey":"k"}"#, 400, "malformed-request"),
            ("/echo/x/-/call", r#"{"arguments":{}}"#, 400, "malformed-request"),
            ("/echo/x/-/call", r#"{"arguments":[],"idempotencyKey":"k"}"#, 400, "malformed-request"),
            ("/echo/x/-/call", r#"{"arguments":{"id":1,"\u0069d":2},"idempotencyKey":"k"}"#, 400, "malformed-request"),
            ("/echo/x/-/call", r#"{"arguments":{},"arguments":{},"idempotencyKey":"k"}"#, 400, "malformed-request"),
            // core.lumen#CallCaps: async asked of a scope advertising `async: false`
            ("/echo/x/-/call", r#"{"arguments":{},"idempotencyKey":"k","async":true}"#, 400, "invalid-parameter"),
        ];
        for (target, body, want_st, want_code) in cases {
            let (st, v) = post(&h, target, body).await;
            assert_eq!((st, v["code"].as_str()), (want_st, Some(want_code)), "{target} {body}: {v}");
            assert!(v.get("outcome").is_none(), "a bare Problem carries no Outcome: {v}");
        }
        let (st, v) = post(&h, "/echo/x/-/call?mode=async", REQ).await;
        assert_eq!((st, v["code"].as_str()), (400, Some("invalid-parameter")), "{v}");
    })
    .await;
}

#[tokio::test]
async fn discovery_always_advertises_call_and_an_unresolvable_op_faults_not_found() {
    with_server(EchoScope, |h| async move {
        let caps = get_json(&h, "/sys/capabilities").await;
        assert_eq!(caps["body"]["core"]["call"], json!({}), "{caps}");
    })
    .await;
    with_server(InMemScope::new("t"), |h| async move {
        // CHANGED with `/sys/packages/stdlib/reflect` (gastownhall/bdp#687): the binding answers reflect for
        // every scope, so `call` is advertised even over inmem, which has no `call` of its own.
        let caps = get_json(&h, "/sys/capabilities").await;
        assert_eq!(caps["body"]["core"]["call"], json!({}), "{caps}");
        // ...so `call` IS offered, and an op that resolves to nothing is an UNRESOLVABLE OPERATION
        // — a pre-dispatch 404 `resource-not-found` (core.lumen#call dispatch rule: 404 unresolvable
        // operation), NOT 405 `capability-not-supported`, which the spec reserves for a primitive a
        // scope does not offer at all. Asserting 405 here was the contradiction the conformance
        // grid's `advertised ⟹ implemented: Call` probe caught.
        let (st, v) = post(&h, "/echo/x/-/call", REQ).await;
        assert_eq!((st, v["code"].as_str()), (404, Some("resource-not-found")), "{v}");
    })
    .await;
}

// ---- the trait, through RemoteScope -------------------------------------------------

#[tokio::test]
async fn remote_scope_round_trips_every_arm() {
    with_server(EchoScope, |h| async move {
        let remote = RemoteScope::connect(h).await.expect("connect");
        assert!(
            remote.capabilities().iter().any(|c| matches!(c, p::PrimitiveCapabilities::Call(_))),
            "RemoteScope re-advertises the call it forwards"
        );
        let sent = json!({"arguments":{"a":1},"idempotencyKey":"k1"});

        let r = remote.call(&op("echo/x"), request(sent.clone())).await.unwrap();
        let reply = r.value.unwrap();
        // gastownhall/bdp#682: the Reply envelope's correlation survives the hop. The binding mints
        // `callId`/`cause` for a scope (EchoScope) that tracks none, and `RemoteScope` now KEEPS
        // them rather than collapsing the envelope to the outcome alone.
        assert!(reply.call_id.is_some(), "RemoteScope keeps the wire's callId");
        assert!(reply.cause.is_some(), "RemoteScope keeps the wire's cause");
        match reply.outcome {
            p::Outcome::Ok(p::CallValue::Reply(p::Reply(v))) => {
                assert_eq!(json_of(&v), json!({"operation":"echo/x","request":sent}));
            }
            other => panic!("expected success, got {other:?}"),
        }

        let r = remote.call(&op("fail/x"), request(sent.clone())).await.unwrap();
        match r.value.unwrap().outcome {
            p::Outcome::Refused(p::Refusal(e)) => assert_eq!(json_of(&e)["code"], "echo-refused"),
            other => panic!("expected failure, got {other:?}"),
        }

        let r = remote.call(&op("fault/x"), request(sent.clone())).await.unwrap();
        match r.value.unwrap().outcome {
            p::Outcome::Fault(p::BdpError::Upstream { status, code, extensions, .. }) => {
                assert_eq!((status, code), (404, "resource-not-found"));
                assert_eq!(json_of(&extensions)["v0"]["code"], "not_found", "the client keeps `v0` too");
            }
            other => panic!("expected a verbatim fault, got {other:?}"),
        }

        let r = remote.call(&op("cancel/x"), request(sent.clone())).await.unwrap();
        assert!(matches!(r.value.unwrap().outcome, p::Outcome::Canceled));

        // A bare Problem is an Err, at its own status — never an Outcome.
        match remote.call(&op("nope/x"), request(sent.clone())).await {
            Err(p::BdpError::Upstream { status: 404, code: "resource-not-found", .. }) => {}
            other => panic!("expected a bare 404 Problem, got {other:?}"),
        }
        match remote.call(&op("echo/x"), request(json!({"arguments":{}}))).await {
            Err(p::BdpError::Upstream { status: 400, code: "malformed-request", .. }) => {}
            other => panic!("expected a bare 400 Problem, got {other:?}"),
        }
    })
    .await;
}

#[tokio::test]
async fn remote_scope_maps_an_unresolvable_call_op_to_not_found() {
    with_server(InMemScope::new("t"), |h| async move {
        // The binding advertises `call` (it serves reflect), so the client never sees
        // `not_implemented` for `call` here — that signal (405 `capability-not-supported`) is
        // reserved for a primitive a scope does not offer at all. An op that resolves to nothing
        // is a pre-dispatch 404, which `RemoteScope.call` surfaces (like every call fault) as
        // `BdpError::Upstream`, preserving the status and Core code verbatim — an answer, not the
        // not-implemented signal (core.lumen#call dispatch rule).
        let remote = RemoteScope::connect(h).await.expect("connect");
        let r = remote.call(&op("echo/x"), request(json!({"arguments":{},"idempotencyKey":"k"}))).await;
        assert!(
            matches!(r, Err(p::BdpError::Upstream { status: 404, code: "resource-not-found", .. })),
            "unresolvable call op must fault 404 resource-not-found, got {r:?}"
        );
    })
    .await;
}

// ---- the real backend: V0Scope over a stub `bd serve` -----------------------------------------

/// A one-answer stand-in for `bd serve`: every request gets `status` and `body`. Enough to drive
/// `V0Scope`'s real translation and settle path without a bd binary.
async fn stub_bd(status: u16, body: &'static str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else { return };
            let mut buf = vec![0u8; 8192];
            let _ = s.read(&mut buf).await;
            let resp = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/problem+json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes()).await;
        }
    });
    base
}

/// THE BRIDGE'S FAULT, END TO END: a v0 404 → `V0Scope` → `bdp serve` → `RemoteScope`, and the
/// verbatim v0 problem is still under `v0` at the far end. The bd client maps not-found (and every
/// other v0 error) by that member, so losing it on either hop breaks the bridge silently — the
/// Core code alone (`resource-not-found`) cannot say which v0 code it was.
#[tokio::test]
async fn a_v0_fault_keeps_its_v0_member_through_serve_and_remote_scope() {
    const V0_PROBLEM: &str = r#"{"code":"not_found","title":"Not Found","status":404,"detail":"no issue bd-zzz"}"#;
    let bd = stub_bd(404, V0_PROBLEM).await;
    let scope = bdp_v0::V0Scope::new(&bd).expect("V0Scope");
    with_server(scope, |h| async move {
        // On the wire: the Reply's fault carries `v0` verbatim.
        let body = r#"{"arguments":{"id":"bd-zzz"},"idempotencyKey":"k"}"#;
        let (st, v) = post(&h, "/sys/packages/asbuilt/getIssue/-/call", body).await;
        assert_eq!(st, 404, "{v}");
        assert_eq!(v["outcome"]["kind"], "fault", "{v}");
        let want: Value = serde_json::from_str(V0_PROBLEM).unwrap();
        assert_eq!(v["outcome"]["problem"]["v0"], want, "on the wire: {v}");
        assert_eq!(v["outcome"]["problem"]["code"], "resource-not-found");

        // Through RemoteScope: still there.
        let remote = RemoteScope::connect(h).await.expect("connect");
        let r = remote
            .call(&op("sys/packages/asbuilt/getIssue"), request(json!({"arguments":{"id":"bd-zzz"},"idempotencyKey":"k"})))
            .await
            .expect("dispatched");
        match r.value.unwrap().outcome {
            p::Outcome::Fault(p::BdpError::Upstream { status, code, extensions, .. }) => {
                assert_eq!((status, code), (404, "resource-not-found"));
                assert_eq!(json_of(&extensions)["v0"], want, "after RemoteScope");
            }
            other => panic!("expected an Upstream fault, got {other:?}"),
        }
    })
    .await;
}

/// The client hop keeps the Core-only property: a received code outside Core's register is never
/// rebuilt as `Upstream` (whose code is "a literal some table chose"); it becomes `Backend`.
#[tokio::test]
async fn remote_scope_does_not_rebuild_a_non_core_code_as_upstream() {
    // A peer that answers a bare Problem with a pack code. Raw TCP, so nothing here filters it.
    let peer = stub_bd(404, r#"{"type":"x","title":"t","status":404,"code":"callable-not-found","retry":"never"}"#).await;
    let remote = RemoteScope::with_capabilities(
        peer,
        vec![p::PrimitiveCapabilities::Call(p::CallCaps {})],
        EchoScope.scope_capabilities(),
    );
    match remote.call(&op("x"), request(json!({"arguments":{},"idempotencyKey":"k"}))).await {
        Err(p::BdpError::Backend(m)) => assert!(m.contains("callable-not-found"), "{m}"),
        other => panic!("expected Backend, got {other:?}"),
    }
}

#[tokio::test]
async fn caller_cannot_supply_service_provenance_or_malformed_correlation() {
    with_server(EchoScope, |h| async move {
        let path = "/sys/packages/stdlib/reflect/-/call";
        for invalid in [
            json!({"provenance":{"committedAt":"2020-03-01T00:00:00Z"}}),
            json!({"provenance":{"principals":[{"id":"urn:test","basis":"writer-supplied"}]}}),
            json!({"provenance":{"principals":[{"id":"urn:test","authority":"urn:service"}]}}),
            json!({"provenance":{"principals":[{"id":"relative"}]}}),
            json!({"provenance":{"principals":[{"id":"urn:test","roles":[42]}]}}),
            json!({"idempotencyKey":""}), json!({"idempotencyKey":"a".repeat(257)}),
            json!({"idempotencyKey":"a.b"}), json!({"calledBy":42}), json!({"causedBy":null}),
            json!({"metadata":[]}), json!({"extra":true}),
        ] {
            let mut body = json!({"arguments":{},"idempotencyKey":"t"});
            body.as_object_mut().unwrap().extend(invalid.as_object().unwrap().clone());
            let (status, v) = post(&h, path, &body.to_string()).await;
            assert_eq!((status, v["code"].as_str()), (400, Some("invalid-parameter")), "{body}: {v}");
        }
        let valid = json!({"arguments":{},"idempotencyKey":"k_1-2","metadata":{"extra":true},
            "provenance":{"principals":[{"id":"urn:test","roles":["initiator"]}],"message":"test"}});
        assert_eq!(post(&h, path, &valid.to_string()).await.0, 200);
    }).await;
}

#[tokio::test]
async fn retried_unsafe_call_reuses_one_outcome() {
    with_server(InMemScope::new("retry"), |h| async move {
        let path = "/sys/packages/stdlib/create/-/call";
        let body = r#"{"arguments":{"type":"note","body":{"n":1}},"idempotencyKey":"retry"}"#;
        let first = post(&h, path, body).await;
        assert_eq!(first.1["outcome"]["kind"],"success","{first:?}");
        let reordered = r#"{"arguments":{"body":{"n":1},"type":"note"},"idempotencyKey":"retry"}"#;
        assert_eq!(post(&h, "/stdlib/create/-/call", reordered).await, first);
        assert_eq!(post(&h, path, &body.replace("note","other")).await.0,400);
        let count = post(&h,"/stdlib/count/-/call",r#"{"arguments":{},"idempotencyKey":"count"}"#).await;
        assert_eq!(count.1["outcome"]["value"]["total"],1);
    }).await;
}

#[tokio::test]
async fn v0_comment_retry_reaches_the_upstream_once() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let scope = bdp_v0::V0Scope::new(&format!("http://{}",listener.local_addr().unwrap())).unwrap();
    let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = count.clone();
    tokio::spawn(async move {
        while let Ok((mut s,_))=listener.accept().await {
            use tokio::io::{AsyncBufReadExt, BufReader};
            let mut request = BufReader::new(&mut s);
            let mut line = String::new();
            request.read_line(&mut line).await.unwrap();
            assert!(line.starts_with("POST "));
            let mut length = None;
            loop {
                line.clear();
                assert_ne!(request.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" { break; }
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        length = Some(value.trim().parse::<usize>().unwrap());
                    }
                }
            }
            let mut payload = vec![0; length.unwrap()];
            request.read_exact(&mut payload).await.unwrap();
            assert!(!payload.is_empty());
            seen.fetch_add(1,std::sync::atomic::Ordering::SeqCst);
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").await.unwrap();
        }
    });
    with_server(scope,|h| async move {
        let path="/sys/packages/asbuilt/addComment/-/call";
        let body=r#"{"arguments":{"id":"one","text":"test","author":"test"},"idempotencyKey":"comment"}"#;
        let first=post(&h,path,body).await;
        assert_eq!(first.0,200,"{first:?}");
        assert_eq!(post(&h,path,body).await,first);
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst),1);
    }).await;
}

#[tokio::test]
async fn remote_success_requires_a_value_but_accepts_explicit_null() {
    for (body, present) in [
        (r#"{"outcome":{"kind":"success"}}"#, false),
        (r#"{"outcome":{"kind":"success","value":null}}"#, true),
    ] {
        let remote = RemoteScope::with_capabilities(
            stub_bd(200, body).await,
            vec![p::PrimitiveCapabilities::Call(p::CallCaps {})],
            EchoScope.scope_capabilities(),
        );
        let result = remote.call(&op("x"), request(json!({"arguments":{},"idempotencyKey":"k"}))).await;
        match result {
            Err(p::BdpError::Backend(m)) if !present => assert!(m.contains("missing value"), "{m}"),
            Ok(r) if present => match r.value.unwrap().outcome {
                p::Outcome::Ok(p::CallValue::Reply(p::Reply(v))) => assert_eq!(json_of(&v), Value::Null),
                other => panic!("expected success, got {other:?}"),
            },
            other => panic!("unexpected result for {body}: {other:?}"),
        }
    }
}

#[tokio::test]
async fn remote_call_retains_open_outcomes_and_unavailable_problems() {
    for (status, body) in [
        (202, r#"{"cause":"test","callId":"c","outcome":{"kind":"canceled","reason":"requested"}}"#),
        (200, r#"{"outcome":{"kind":"future","extra":42}}"#),
        (405, r#"{"type":"x","title":"Unavailable","status":405,"code":"capability-not-supported","retry":"never"}"#),
    ] {
        let remote = RemoteScope::with_capabilities(
            stub_bd(status, body).await,
            vec![p::PrimitiveCapabilities::Call(p::CallCaps {})],
            EchoScope.scope_capabilities(),
        );
        let mut document = None;
        let req = request(json!({"arguments":{},"idempotencyKey":"k"}));
        let r = remote.call_with_body(&op("x"), req, &mut document).await.unwrap();
        assert_eq!(document.unwrap(), serde_json::from_str::<Value>(body).unwrap());
        match status {
            202 => assert!(matches!(r.value.unwrap().outcome, p::Outcome::Canceled)),
            405 => assert!(r.not_implemented),
            _ => assert!(matches!(r.value.unwrap().outcome, p::Outcome::Fault(_))),
        }
    }
}
