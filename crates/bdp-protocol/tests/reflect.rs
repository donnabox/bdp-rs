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
const OPS: &str = r#"{"arguments":[{"name":"memberType","value":"operation"}],"idempotencyKey":"k1"}"#;

/// A v0 scope pointed at a port nothing listens on: reflect must answer WITHOUT reaching bd.
fn v0() -> bdp_v0::V0Scope {
    bdp_v0::V0Scope::new("http://127.0.0.1:9").unwrap()
}

#[tokio::test]
async fn reflect_over_a_scope_without_call_lists_the_binding_members() {
    with_server(InMemScope::new("t"), |h| async move {
        let (st, v) = post(&h, REFLECT, OPS).await;
        assert_eq!(st, 200, "{v}");
        assert_eq!(v["outcome"]["kind"], "success", "{v}");
        assert!(v["callId"].is_string() && v["cause"].is_string(), "a full Reply envelope: {v}");
        let items = v["outcome"]["value"].as_array().unwrap();
        // A scope with no `call` of its own still lists the binding's members: `reflect`, the stdlib
        // `query` op (gastownhall/bdp#806) and the batch family `count`/`showResources`/
        // `deleteResources` (gastownhall/bdp#810).
        let names: Vec<&str> = items.iter().map(|i| i["memberName"].as_str().unwrap()).collect();
        assert_eq!(names, ["reflect", "query", "count", "showResources", "deleteResources"], "{v}");
        assert_eq!(items[0]["packageAuthority"]["id"], bdp_protocol::reflect::STDLIB_AUTHORITY_URL);
        assert_eq!(items[0]["pure"], true);
        assert_eq!(items[1]["signature"]["parameters"][0]["name"], "where");
        assert_eq!(items[1]["signature"]["parameters"][0]["required"], true);
        // `count`'s one optional `where`; `showResources`/`deleteResources` take `resources`.
        assert_eq!(items[2]["signature"]["parameters"][0]["name"], "where");
        assert_eq!(items[2]["signature"]["parameters"][0]["required"], false);
        assert_eq!(items[3]["signature"]["parameters"][0]["name"], "resources");
        assert_eq!(items[3]["signature"]["parameters"][0]["required"], true);
        assert_eq!(items[4]["memberName"], "deleteResources");
        assert_eq!(items[4]["idempotent"], true, "a batch delete is idempotent: {v}");
        assert_eq!(items[4]["safe"], false, "a batch delete is not safe: {v}");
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
        let ids: Vec<&str> = items.iter().map(|i| i["memberName"].as_str().unwrap()).collect();
        // The BINDING members come first, in order, then the scope's own v0 operations.
        assert_eq!(ids[..5], ["reflect", "query", "count", "showResources", "deleteResources"]);
        assert_eq!(ids[5..], want.iter().map(String::as_str).collect::<Vec<_>>()[..]);

        let get_issue = items.iter().find(|i| i["memberName"] == "getIssue").unwrap();
        assert_eq!(
            get_issue["packageAuthority"],
            json!({"scope": "uri", "id": bdp_v0::V0_AUTHORITY_URL, "rev": bdp_v0::V0_AUTHORITY_REV}),
            "{get_issue}"
        );
        assert_eq!(get_issue["safe"], true, "a GET is safe: {get_issue}");
        assert_eq!(get_issue["signature"]["async"], "no");
        let id_param = get_issue["signature"]["parameters"]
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
        // Skip the binding members: their parameters include scalar/boolean spellings (query's
        // `limit`, deleteResources' flags), and this assertion is about the v0 operations' lowering.
        for m in &items[5..] {
            for p in m["signature"]["parameters"].as_array().unwrap() {
                if p["type"] == any {
                    scalars += 1;
                } else if p["type"] == any_array {
                    arrays += 1;
                } else {
                    panic!("{}.{} has a type outside the #653 any-value spellings: {p}", m["memberName"], p["name"]);
                }
            }
        }
        assert!(scalars > 0 && arrays > 0, "both spellings are exercised ({scalars} scalar, {arrays} array)");
        assert!(!v.to_string().contains("json-schema"), "the retired `json-schema` kind must not appear: {v}");

        let create = items.iter().find(|i| i["memberName"] == "createIssue").unwrap();
        assert!(create.get("safe").is_none(), "a POST's safety is unknown, so absent: {create}");

        // The authority filter, as the bare URL a CLI `--arg` sends: the v0 members only.
        let body = json!({"arguments":[{"name":"authority","value":bdp_v0::V0_AUTHORITY_URL}],"idempotencyKey":"k2"});
        let (_, v) = post(&h, REFLECT, &body.to_string()).await;
        assert_eq!(v["outcome"]["value"].as_array().unwrap().len(), 45, "{v}");
        // No arguments at all = every member type = the 5 binding members + the 45 v0 ops.
        let (_, v) = post(&h, REFLECT, r#"{"arguments":[],"idempotencyKey":"k3"}"#).await;
        assert_eq!(v["outcome"]["value"].as_array().unwrap().len(), 50, "{v}");
    })
    .await;
}

#[tokio::test]
async fn reflect_type_and_channel_are_empty_and_bad_input_is_refused_pre_dispatch() {
    with_server(v0(), |h| async move {
        for t in ["type", "channel"] {
            let body = format!(r#"{{"arguments":[{{"name":"memberType","value":"{t}"}}],"idempotencyKey":"k1"}}"#);
            let (st, v) = post(&h, REFLECT, &body).await;
            assert_eq!((st, &v["outcome"]["value"]), (200, &json!([])), "{t}: {v}");
        }
        for body in [
            r#"{"arguments":[{"name":"memberType","value":"bogus"}],"idempotencyKey":"k1"}"#,
            r#"{"arguments":[{"name":"member-type","value":"operation"}],"idempotencyKey":"k1"}"#,
            r#"{"arguments":[{"name":"authority","value":7}],"idempotencyKey":"k1"}"#,
        ] {
            let (st, v) = post(&h, REFLECT, body).await;
            assert_eq!((st, v["code"].as_str()), (400, Some("invalid-parameter")), "{body}: {v}");
            assert!(v.get("outcome").is_none(), "a bare Problem carries no Outcome: {v}");
        }
        // The Request is still checked like any call's.
        let (st, v) = post(&h, REFLECT, r#"{"arguments":[]}"#).await;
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
        match r.value.unwrap() {
            p::Outcome::Ok(p::CallValue::Reply(p::Reply(v))) => {
                let v: Value = serde_json::from_slice(&v.0).unwrap();
                assert_eq!(v[0]["memberName"], "reflect", "{v}");
            }
            other => panic!("expected success, got {other:?}"),
        }
    })
    .await;
}

/// Reflect NEVER touches the upstream (Donna, 2026-12-06): `V0Scope`'s catalogue is its static
/// generated table, so no request reaches `bd serve` — not even `getContext`. Proved with an
/// upstream port that is CLOSED (bound, then released), and the same scope's `call /sys/packages/asbuilt/health`
/// faulting on that port shows the URL really is unreachable rather than accidentally served.
#[tokio::test]
async fn reflect_over_v0_never_contacts_the_upstream() {
    let closed = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let scope = bdp_v0::V0Scope::new(&format!("http://127.0.0.1:{closed}")).unwrap();
    with_server(scope, |h| async move {
        let (st, v) = post(&h, REFLECT, OPS).await;
        assert_eq!((st, v["outcome"]["kind"].as_str()), (200, Some("success")), "{v}");
        assert_eq!(v["outcome"]["value"].as_array().unwrap().len(), 50, "{v}");

        // The control: anything that DOES reach bd fails on this port.
        let (st, v) = post(&h, "/sys/packages/asbuilt/health/-/call", r#"{"arguments":[],"idempotencyKey":"k2"}"#).await;
        assert_eq!(v["outcome"]["kind"], "fault", "health must fail on a closed port: {st} {v}");
        assert_eq!(v["outcome"]["problem"]["code"], "temporarily-unavailable", "{v}");
    })
    .await;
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
