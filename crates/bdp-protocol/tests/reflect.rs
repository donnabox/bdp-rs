//! `call /sys/packages/stdlib/reflect` over the HTTP binding (gastownhall/bdp#653 shape; liberties on #687): the
//! binding answers it for EVERY scope — one with its own `call` and operations (`V0Scope`), and one with neither
//! (`InMemScope`) — on the wire and through `RemoteScope`.

use bdp_inmem::InMemScope;
use bdp_primitives as p;
use bdp_primitives::BdpScope;
use bdp_protocol::http::{send, Outgoing};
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

const REFLECT: &str = "/sys/packages/stdlib/reflect/-/call";
const OPS: &str = r#"{"arguments":{"memberType":"operation"},"idempotencyKey":"k1"}"#;

/// A v0 scope pointed at a port nothing listens on: reflect must answer WITHOUT reaching bd.
fn v0() -> bdp_v0::V0Scope {
    bdp_v0::V0Scope::new("http://127.0.0.1:9").unwrap()
}

#[tokio::test]
async fn reflect_over_a_scope_without_call_lists_itself_and_the_stdlib() {
    with_server(InMemScope::new("t"), |h| async move {
        let (st, v) = post(&h, REFLECT, OPS).await;
        assert_eq!(st, 200, "{v}");
        assert_eq!(v["outcome"]["kind"], "success", "{v}");
        assert!(v["callId"].is_string() && v["cause"].is_string(), "a full Reply envelope: {v}");
        let items = v["outcome"]["value"].as_array().unwrap();
        // reflect, then the stdlib operations the binding answers for every scope.
        assert_eq!(items.len(), 1 + bdp_protocol::stdlib::SERVED.len(), "{v}");
        assert_eq!(items[0]["body"]["memberName"], "reflect");
        assert!(items[1..].iter().all(|i| i["body"]["memberName"].as_str().unwrap().starts_with("stdlib/")), "{v}");
        assert_eq!(items[0]["body"]["packageAuthority"]["id"], bdp_protocol::reflect::STDLIB_AUTHORITY_URL);
        assert_eq!(items[0]["body"]["pure"], true);
    })
    .await;
}

#[tokio::test]
async fn reflect_over_v0_lists_every_callable_v0_operation_after_itself() {
    let want: Vec<String> = bdp_v0::OPERATIONS
        .iter()
        .filter(|o| !o.streaming)
        .map(|o| o.operation_id.to_string())
        .collect();
    assert_eq!(want.len(), 45, "46 table rows less the streaming `watchEvents`");
    with_server(v0(), |h| async move {
        let (st, v) = post(&h, REFLECT, OPS).await;
        assert_eq!(st, 200, "{v}");
        let items = v["outcome"]["value"].as_array().unwrap();
        let ids: Vec<&str> = items.iter().map(|i| i["body"]["memberName"].as_str().unwrap()).collect();
        assert_eq!(ids[0], "reflect");
        assert_eq!(ids[1..], want.iter().map(String::as_str).collect::<Vec<_>>()[..]);

        let get_issue = items.iter().find(|i| i["body"]["memberName"] == "getIssue").unwrap();
        assert_eq!(
            get_issue["body"]["packageAuthority"],
            json!({"scope": "uri", "id": bdp_v0::V0_AUTHORITY_URL, "rev": bdp_v0::V0_AUTHORITY_REV}),
            "{get_issue}"
        );
        assert_eq!(get_issue["body"]["safe"], true, "a GET is safe: {get_issue}");
        assert!(get_issue["body"]["signature"].get("async").is_none(), "Signature has no `async` member");
        let id_param = get_issue["body"]["signature"]["parameters"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "id")
            .unwrap_or_else(|| panic!("getIssue declares `id`: {get_issue}"));
        assert_eq!(id_param["required"], true, "a path parameter is required: {id_param}");

        // THE #653 SPELLINGS. Every parameter type is a BeadSchema in its post-#653 wire form:
        // the any-value type is `JsonType { jsonSchema: Inline { text: "{}" } }`, an array param is
        // `Array { element: <that> }`. The pre-#653 `{"kind":"json-schema","text":"{}"}` is gone,
        // and no v0 parameter is a `ref<T>`, so the `Ref` arm never appears.
        let any = json!({"kind": "json-type", "jsonSchema": {"kind": "inline", "text": "{}"}});
        let any_array = json!({"kind": "array", "element": any.clone()});
        let (mut scalars, mut arrays) = (0, 0);
        for m in items[1..].iter().filter(|m| !m["body"]["memberName"].as_str().unwrap().starts_with("stdlib/")) {
            for p in m["body"]["signature"]["parameters"].as_array().unwrap() {
                if p["type"] == any {
                    scalars += 1;
                } else if p["type"] == any_array {
                    arrays += 1;
                } else {
                    panic!("{}.{} has a type outside the #653 any-value spellings: {p}", m["body"]["memberName"], p["name"]);
                }
            }
        }
        assert!(scalars > 0 && arrays > 0, "both spellings are exercised ({scalars} scalar, {arrays} array)");
        assert!(!v.to_string().contains("json-schema"), "the retired `json-schema` kind must not appear: {v}");

        let create = items.iter().find(|i| i["body"]["memberName"] == "createIssue").unwrap();
        assert!(create["body"].get("safe").is_none(), "a POST's safety is unknown, so absent: {create}");

        // The authority filter, as the bare URL a CLI `--arg` sends: the v0 members only.
        let body = json!({"arguments":{"authority":bdp_v0::V0_AUTHORITY_URL},"idempotencyKey":"k2"});
        let (_, v) = post(&h, REFLECT, &body.to_string()).await;
        assert_eq!(v["outcome"]["value"].as_array().unwrap().len(), 45, "{v}");
        // No arguments at all = every member type = the same 46 on a call-only scope.
        let (_, v) = post(&h, REFLECT, r#"{"arguments":{},"idempotencyKey":"k3"}"#).await;
        assert_eq!(v["outcome"]["value"].as_array().unwrap().len(), 46, "{v}");
    })
    .await;
}

#[tokio::test]
async fn reflect_type_is_empty_and_bad_input_is_refused_pre_dispatch() {
    with_server(v0(), |h| async move {
        for t in ["type"] {
            let body = format!(r#"{{"arguments":{{"memberType":"{t}"}},"idempotencyKey":"k1"}}"#);
            let (st, v) = post(&h, REFLECT, &body).await;
            assert_eq!((st, &v["outcome"]["value"]), (200, &json!([])), "{t}: {v}");
        }
        for body in [
            r#"{"arguments":{"memberType":"channel"},"idempotencyKey":"k1"}"#,
            r#"{"arguments":{"member-type":"operation"},"idempotencyKey":"k1"}"#,
            r#"{"arguments":{"authority":7},"idempotencyKey":"k1"}"#,
        ] {
            let (st, v) = post(&h, REFLECT, body).await;
            assert_eq!((st, v["code"].as_str()), (400, Some("invalid-parameter")), "{body}: {v}");
            assert!(v.get("outcome").is_none(), "a bare Problem carries no Outcome: {v}");
        }
        // The Request is still checked like any call's.
        let (st, v) = post(&h, REFLECT, r#"{"arguments":{}}"#).await;
        assert_eq!((st, v["code"].as_str()), (400, Some("malformed-request")), "{v}");
        let (st, v) = post(&h, &format!("{REFLECT}?mode=async"), OPS).await;
        assert_eq!((st, v["code"].as_str()), (400, Some("invalid-parameter")), "{v}");
    })
    .await;
}

#[tokio::test]
async fn reflect_through_remote_scope() {
    with_server(InMemScope::new("t"), |h| async move {
        let remote = RemoteScope::connect(h).await.expect("connect");
        let req = p::Request(p::RawJson(Bytes::from_static(OPS.as_bytes())));
        let r = remote
            .call(&p::ResourceId::head(p::Scope::This, p::Id("sys/packages/stdlib/reflect".into())), req)
            .await
            .unwrap();
        match r.value.unwrap().outcome {
            p::Outcome::Ok(p::CallValue::Reply(p::Reply(v))) => {
                let v: Value = serde_json::from_slice(&v.0).unwrap();
                assert_eq!(v[0]["body"]["memberName"], "reflect", "{v}");
            }
            other => panic!("expected success, got {other:?}"),
        }
    })
    .await;
}

/// Reflect NEVER touches the upstream (Donna, 2026-12-06): `V0Scope`'s catalogue is its static
/// generated table, so no request reaches `bd serve` — not even `getContext`. Proved with a
/// reserved upstream port with no listener, and the same scope's `call /sys/packages/asbuilt/health`
/// faulting on that port shows the URL really is unreachable rather than accidentally served.
#[tokio::test]
async fn reflect_over_v0_never_contacts_the_upstream() {
    // Keep this socket bound without listening. Dropping a temporary listener
    // would let the test server or another process claim the upstream port.
    let reserved = tokio::net::TcpSocket::new_v4().unwrap();
    reserved.bind(([127, 0, 0, 1], 0).into()).unwrap();
    let closed = reserved.local_addr().unwrap().port();
    // A competing bind must fail even while the service chooses its own port.
    let other = std::net::TcpListener::bind(("127.0.0.1", closed));
    assert_eq!(other.unwrap_err().kind(), std::io::ErrorKind::AddrInUse);
    let scope = bdp_v0::V0Scope::new(&format!("http://127.0.0.1:{closed}")).unwrap();
    let trial = with_server(scope, |h| async move {
        let (st, v) = post(&h, REFLECT, OPS).await;
        assert_eq!((st, v["outcome"]["kind"].as_str()), (200, Some("success")), "{v}");
        assert_eq!(v["outcome"]["value"].as_array().unwrap().len(), 46, "{v}");

        // The control: anything that DOES reach bd fails on this port.
        let (st, v) = post(&h, "/sys/packages/asbuilt/health/-/call", r#"{"arguments":{},"idempotencyKey":"k2"}"#).await;
        assert_eq!(v["outcome"]["kind"], "fault", "health must fail on a closed port: {st} {v}");
        assert_eq!(v["outcome"]["problem"]["code"], "temporarily-unavailable", "{v}");
    });
    tokio::time::timeout(std::time::Duration::from_secs(15), trial)
        .await
        .expect("reflection and the unreachable health control must complete");
    drop(reserved);
}

/// The old call addresses are gone, not aliased (gastownhall/bdp#727): a member is called only at its
/// `/sys/packages/<binding>/<name>` address, so `stdlib/reflect` and `v0/<op>` are unknown operations.
#[tokio::test]
async fn the_pre_727_call_addresses_are_not_served() {
    with_server(v0(), |h| async move {
        for old in ["/stdlib/reflect/-/call", "/v0/health/-/call"] {
            let (st, v) = post(&h, old, OPS).await;
            assert_eq!(st, 404, "{old}: {v}");
        }
    })
    .await;
}
