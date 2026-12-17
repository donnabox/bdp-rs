//! The RC5 scope action and resource fence.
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
            let changes = hit(&addr, "GET", "/-/changes", None, "").await;
            assert_eq!(changes.status, 200, "{}", changes.body);
            assert!(changes.body.is_empty());
            for (method,path) in [("GET","/sys/changes/-/pull"), ("POST","/sys/changes/-/push"),
                                  ("GET","/sys/changes"), ("GET","/other/-/changes")] {
                assert_eq!(hit(&addr, method, path, None, "").await.status, 404, "{path}");
            }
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
