//! THE ACTION FENCE, exercised END TO END over the HTTP binding (gastownhall/bdp#637).
//!
//! Two things the unit tests in `route.rs` cannot show on their own, because they live at the HTTP
//! edge rather than in the parser:
//!
//!  1. the changefeed primitives are SERVED at their fenced paths — `GET /{channel}/-/pull` and
//!     `POST /{channel}/-/push` (#649) — so the route witness greens once the spec-pin advances to
//!     declare the fence, and the bare `/{channel}` is the channel's descriptor. "Served" means non-404: `push` is not offered by this binding and answers
//!     405, which is a route that EXISTS and declines, not a missing route.
//!
//!  2. a write MINTING a bare `-` id segment is REFUSED (`reject_fence_id`), and the refusal cannot
//!     be dodged by percent-encoding the hyphen: `%2D` decodes to `-`, and the guard reads the
//!     DECODED id, so `PUT /a/%2D/c` is refused exactly as `a/-/c` would be. The fence itself is
//!     matched PRE-decode, so the raw `/a/-/c` is a fence with an unknown action — a 404 — and never
//!     a stored-but-unaddressable resource. Together these close both spellings of the forged fence.

use bdp_inmem::InMemScope;
use bdp_protocol::http::{send, Outgoing};
use bdp_protocol::Server;

struct Got {
    status: u16,
    body: String,
}

async fn hit(addr: &str, method: &'static str, target: &str, ct: Option<&str>, body: &str) -> Got {
    let headers = match ct {
        Some(c) => vec![("content-type".to_string(), c.to_string())],
        None => Vec::new(),
    };
    let r = send(Outgoing { method, host: addr, target, headers, body: body.as_bytes().to_vec() })
        .await
        .expect("transport");
    Got { status: r.status, body: String::from_utf8_lossy(&r.body).to_string() }
}

#[tokio::test]
async fn the_changefeed_is_served_at_its_fenced_path() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let server = Server::new(InMemScope::new("fence"));
    let mut done = false;
    tokio::select! {
        r = server.serve(listener) => { let _ = r; }
        () = async {
            // pull: the feed read, served at the fenced path.
            let pull = hit(&addr, "GET", "/sys/changes/-/pull", None, "").await;
            assert_eq!(
                pull.status, 200,
                "`GET /{{channel}}/-/pull` must serve the changefeed at the fence (#649): {}",
                pull.body
            );

            // push: not offered by THIS binding, so it answers 405 — a route that EXISTS and
            // declines, which the route witness classifies as SERVED (only a 404 is a route
            // divergence). The body is empty, so this witnesses the ROUTE without appending.
            let push = hit(&addr, "POST", "/sys/changes/-/push", Some("application/json"), "").await;
            assert_ne!(push.status, 404, "`POST /{{channel}}/-/push` must be a real route, not a 404");
            assert_eq!(
                push.status, 405,
                "this binding does not offer push, so the fenced route declines with 405: {}",
                push.body
            );

            // The bare channel path is the channel RESOURCE (#649): a `get` of its descriptor, a
            // `rep<Channel>` of type `channel` — never the feed.
            let bare = hit(&addr, "GET", "/sys/changes", None, "").await;
            assert_eq!(bare.status, 200, "the bare channel path serves the descriptor: {}", bare.body);
            let rep: serde_json::Value = serde_json::from_str(&bare.body).expect("a JSON rep");
            assert!(rep.is_object(), "a descriptor is a representation, not a feed: {rep}");
            assert_eq!(rep["id"]["id"], "sys/changes", "{rep}");
            assert_eq!(rep["type"], "channel", "{rep}");
            assert_eq!(rep["storageClass"], "intrinsic", "{rep}");
            assert_eq!(rep["body"]["direction"], "source", "{rep}");
            assert_eq!(rep["body"]["memberName"], "sys/changes", "{rep}");
            assert_eq!(rep["body"]["pullSchema"]["kind"], "json-type", "{rep}");
            assert!(rep["body"].get("pushSchema").is_none(), "a source has no pushSchema: {rep}");

            // And the bare path is no longer a write surface: there is no `POST /{id}`.
            let bare_post = hit(&addr, "POST", "/sys/changes", Some("application/json"), "").await;
            assert_eq!(bare_post.status, 404, "POST to the bare channel path is no route: {}", bare_post.body);

            // A fenced pull/push on an unknown channel is a 404 — not a pull of this feed under a
            // different name.
            let other = hit(&addr, "GET", "/not-a-channel/-/pull", None, "").await;
            assert_eq!(other.status, 404, "pull on an unknown channel must be a 404: {}", other.body);

            done = true;
        } => {}
    }
    assert!(done, "the probe body did not finish");
}

#[tokio::test]
async fn a_write_minting_a_bare_hyphen_id_segment_is_refused_however_it_is_spelled() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let server = Server::new(InMemScope::new("fence"));
    let mut done = false;
    tokio::select! {
        r = server.serve(listener) => { let _ = r; }
        () = async {
            // 1) The RAW fenced spelling `/a/-/c`: matched pre-decode as a fence whose action `c` is
            //    not in the closed set — a 404. It is NEVER read as a resource named `a/-/c`.
            let raw_fence = hit(&addr, "PUT", "/a/-/c", Some("application/json"), r#"{"type":"issue","body":{}}"#).await;
            assert_eq!(
                raw_fence.status, 404,
                "`PUT /a/-/c` is a fence with an unknown action — a 404, not a stored resource: {}",
                raw_fence.body
            );

            // 2) The ENCODED dodge `/a/%2D/c`: no `/-/` in the raw path, so it is not a fence; it
            //    decodes to the id `a/-/c`, whose bare `-` segment the write guard refuses (400
            //    invalid-parameter). This stops a crafted `%2D` from minting an unaddressable id.
            let encoded = hit(&addr, "PUT", "/a/%2D/c", Some("application/json"), r#"{"type":"issue","body":{}}"#).await;
            assert_eq!(
                encoded.status, 400,
                "`PUT /a/%2D/c` decodes to the bare-`-` id `a/-/c` and MUST be refused: {}",
                encoded.body
            );
            assert!(
                encoded.body.contains("invalid-parameter"),
                "the refusal must be `invalid-parameter`: {}",
                encoded.body
            );

            // 3) Minting one through `create` (id in the BODY, not the path) is refused for the same
            //    reason — the guard runs on the requested id whatever route carries it.
            let created = hit(
                &addr,
                "POST",
                "/-/create",
                Some("application/json"),
                r#"{"requestedId":{"kind":"exact","value":"a/-/b"},"type":"issue","body":{}}"#,
            )
            .await;
            assert_eq!(
                created.status, 400,
                "`create` of an id with a bare-`-` segment MUST be refused: {}",
                created.body
            );
            assert!(
                created.body.contains("invalid-parameter"),
                "the refusal must be `invalid-parameter`: {}",
                created.body
            );

            // CONTROL: a hyphen that is not a whole segment (`a/-b/c`) is a perfectly good id, so the
            // guard must not over-reach.
            let ok = hit(
                &addr,
                "POST",
                "/-/create",
                Some("application/json"),
                r#"{"requestedId":{"kind":"exact","value":"a/-b/c"},"type":"issue","body":{}}"#,
            )
            .await;
            assert!(
                (200..300).contains(&ok.status),
                "a hyphen that is not a whole segment is a valid id and must be accepted: {} {}",
                ok.status, ok.body
            );

            done = true;
        } => {}
    }
    assert!(done, "the probe body did not finish");
}
