//! End-to-end wire acceptance for the v0.2.3 HTTP binding.
//!
//! These tests stand a [`Server`] over a REAL backend — `bdp-inmem`, the 0.2.3 reference
//! implementation — and drive it through [`RemoteScope`] over actual HTTP on loopback. That matters:
//! the old spike tested the wire against a hand-rolled stub, which could only ever prove the wire
//! agreed with the stub. Here the backend is the same one the Direct conformance column runs, so a
//! disagreement between Direct and Protocol is a real binding bug rather than a stub artefact.
//!
//! Two layers are asserted, because each can be right while the other is wrong:
//!   * THE TRAIT ROUND-TRIP — `RemoteScope` is a `BdpScope`, so a remote call reads exactly like a
//!     local one and must produce the same values and the same `BdpError`s.
//!   * THE WIRE ITSELF — raw HTTP against the server, checking the things the trait hides: the
//!     method and path (the `/-/` action fence), the status codes, `ETag`, `Location`, the
//!     `application/problem+json` body and its D.9 `code`. A trait-level assertion cannot catch a
//!     409 masquerading as a 412.
//!
//! Every server runs inside a `tokio::select!` beside the client work, on ONE task, so the trait's
//! non-`Send` futures are never required to be `Send`.

use std::sync::Arc;

use bdp_inmem::InMemScope;
use bdp_primitives as p;
use bdp_primitives::BdpScope;
use bdp_protocol::http::{send, Outgoing};
use bdp_protocol::{RemoteScope, Server};
use bytes::Bytes;
use serde_json::Value;

// ---- harness --------------------------------------------------------------------

/// Stand a server over a fresh `InMemScope` and run `f` against a connected `RemoteScope`.
async fn with_remote<F, Fut>(f: F)
where
    F: FnOnce(RemoteScope) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = Server::new(InMemScope::new("test"));
    let mut done = false;
    tokio::select! {
        r = server.serve(listener) => { let _ = r; }
        () = async {
            let remote = RemoteScope::connect(addr.to_string()).await.expect("connect");
            f(remote).await;
        } => { done = true; }
    }
    assert!(done, "the server loop ended before the client work finished");
}

/// Stand a server over a fresh `InMemScope` and run `f` against its raw host:port, for assertions
/// about the wire that the trait deliberately hides.
async fn with_raw<F, Fut>(f: F)
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = Server::new(InMemScope::new("test"));
    let mut done = false;
    tokio::select! {
        r = server.serve(listener) => { let _ = r; }
        () = async {
            f(addr.to_string()).await;
            done = true;
        } => {}
    }
    assert!(done, "the server loop ended before the client work finished");
}

struct Raw {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Raw {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
    /// The RFC 9457 problem `code` — the machine-readable member a client branches on.
    fn code(&self) -> String {
        self.json().get("code").and_then(Value::as_str).unwrap_or_default().to_string()
    }
}

/// `create` PROPOSING AN EXACT ID, with the proposal in the BODY.
///
/// #472 (2026-11-28; MERGED at e96a7f04) moved the
/// caller-proposed identity out of `?id=` — this binding's own undeclared query parameter — into
/// `WriteBody.requestedId`, the tagged `{kind, value}` shape, and
/// made it "the one proposal channel". Fifteen call sites here posted to `/-/create?id=X`; this is
/// the one place the new spelling is built, so a later change to the channel edits one function
/// rather than fifteen string literals.
///
/// The field is injected by PARSING the caller's body and inserting, rather than by string
/// splicing: the bodies at those sites differ (some carry metadata, one is built at runtime, two
/// interpolate the id), and a textual splice would have to know where each one's braces are.
async fn create_proposing(host: &str, id: &str, body: &str) -> Raw {
    let mut v: serde_json::Value = serde_json::from_str(body).expect("create body is JSON");
    v.as_object_mut()
        .expect("create body is an object")
        .insert("requestedId".into(), serde_json::json!({"kind": "exact", "value": id}));
    raw(host, "POST", "/-/create", Some("application/json"), &v.to_string()).await
}

async fn raw(host: &str, method: &str, target: &str, ct: Option<&str>, body: &str) -> Raw {
    let mut headers = Vec::new();
    if let Some(ct) = ct {
        headers.push(("content-type".to_string(), ct.to_string()));
    }
    let resp = send(Outgoing { method, host, target, headers, body: body.as_bytes().to_vec() })
        .await
        .expect("transport");
    Raw { status: resp.status, headers: resp.headers, body: resp.body }
}

async fn raw_h(host: &str, method: &str, target: &str, headers: Vec<(&str, &str)>, body: &str) -> Raw {
    let headers = headers.into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    let resp = send(Outgoing { method, host, target, headers, body: body.as_bytes().to_vec() })
        .await
        .expect("transport");
    Raw { status: resp.status, headers: resp.headers, body: resp.body }
}

fn body(type_path: &str, body_json: &str) -> p::CreateBody {
    p::CreateBody {
        authority: Some(p::ResourceId::head(p::Scope::This, p::Id(Arc::from("pkg:test")))),
        r#type: p::Kind(Arc::from(type_path)),
        body: p::RawJson(Bytes::copy_from_slice(body_json.as_bytes())),
        metadata: None,
    }
}

fn rid(id: &str) -> p::ResourceId {
    p::ResourceId::head(p::Scope::This, p::Id(Arc::from(id)))
}

fn props(r: &p::Resource) -> Value {
    serde_json::from_slice(&r.body.0).unwrap()
}

// ---- the trait round-trip -------------------------------------------------------

#[tokio::test]
async fn the_rep_envelope_survives_the_wire_intact() {
    with_remote(|remote| async move {
        let w = remote
            .put(rid("note-1"), body("issue/task", r#"{"status":"open","prio":3}"#), p::Guards::default())
            .await
            .unwrap();
        let reference = w.value.expect("put returns the pinned ref");
        assert!(reference.rev.is_some(), "a versioned scope returns a PINNED ref over the wire too");

        let got = remote.get(&rid("note-1"), None).await.unwrap().value.expect("get");
        // Every envelope member, not just the body: the whole point of `rep<T>` is that the
        // envelope is uniform, so losing one member on the wire is losing it for every type.
        assert_eq!(&*got.r#type.0, "issue/task");
        assert_eq!(props(&got), serde_json::json!({"status":"open","prio":3}));
        assert_eq!(&*got.authority.expect("authority").id.0, "pkg:test");
        assert!(got.created_at.is_some(), "createdAt survived");
        assert!(got.provenance.is_some(), "provenance survived");
        assert_eq!(got.id.rev, reference.rev, "the read resolves to the revision the write minted");
    })
    .await;
}

#[tokio::test]
async fn deletion_is_terminal_across_the_wire() {
    with_remote(|remote| async move {
        remote.put(rid("doomed"), body("issue", "{}"), p::Guards::default()).await.unwrap();
        remote.delete(rid("doomed"), p::Guards::default()).await.unwrap();

        // 410 for a RETIRED id, 404 for one never used — the distinction 0.2.3 introduced, and the
        // one a client needs to tell "gone" from "never here".
        match remote.get(&rid("doomed"), None).await {
            Err(p::BdpError::Erased { .. }) => {}
            other => panic!("a retired id must read Erased (410) over the wire; got {other:?}"),
        }
        match remote.get(&rid("never-existed"), None).await {
            Err(p::BdpError::NotFound(_)) => {}
            other => panic!("an unused id must read NotFound (404); got {other:?}"),
        }
        // And the identity is not revivable. Which FAULT you get turns on the guard, not the
        // operation: a bare `put` targets the resource, so a retired target is Erased (410) — the
        // same answer `get` gives; a `put` under ifAbsent claims the name, so a spent id is
        // IdentityTaken (409), as a `create` collision is. Both cross the wire intact.
        match remote.put(rid("doomed"), body("issue", "{}"), p::Guards::default()).await {
            Err(p::BdpError::Erased { .. }) => {}
            other => panic!("a BARE put over a retired id must be Erased (410); got {other:?}"),
        }
        match remote.put(rid("doomed"), body("issue", "{}"), p::Guards::if_absent()).await {
            Err(p::BdpError::IdentityTaken(r)) => assert_eq!(&*r.id.0, "doomed"),
            other => panic!("a put under ifAbsent over a spent id must be IdentityTaken (409); got {other:?}"),
        }
    })
    .await;
}

#[tokio::test]
async fn all_three_guards_ride_the_request_line() {
    with_remote(|remote| async move {
        let w = remote
            .put(rid("g1"), body("issue", r#"{"status":"open"}"#), p::Guards::default())
            .await
            .unwrap();
        let rev = w.value.unwrap().rev.expect("minted rev");

        // ifRevision — matching applies, stale is 412 revision-mismatch.
        remote
            .put(rid("g1"), body("issue", r#"{"status":"wip"}"#), p::Guards::if_revision(rev.clone()))
            .await
            .expect("a matching ifRevision applies");
        match remote
            .put(rid("g1"), body("issue", r#"{"status":"nope"}"#), p::Guards::if_revision(rev))
            .await
        {
            Err(p::BdpError::RevisionMismatch { .. }) => {}
            other => panic!("a stale ifRevision must be RevisionMismatch; got {other:?}"),
        }
        // The refused write changed nothing.
        let got = remote.get(&rid("g1"), None).await.unwrap().value.unwrap();
        assert_eq!(props(&got), serde_json::json!({"status":"wip"}));

        // ifAbsent — create-if-absent, colliding with ONE id-taken code.
        match remote.put(rid("g1"), body("issue", "{}"), p::Guards::if_absent()).await {
            Err(p::BdpError::IdentityTaken(_)) => {}
            other => panic!("ifAbsent over a live id must be IdentityTaken; got {other:?}"),
        }
        remote
            .put(rid("g2"), body("issue", "{}"), p::Guards::if_absent())
            .await
            .expect("ifAbsent over an absent id applies");

        // precondition — the state guard, in the same Filter grammar `list.where` uses.
        let want = |status: &str| p::Guards {
            precondition: Some(p::Filter(vec![p::ListCondition::Compare {
                field: p::FieldPath(vec!["body".into(), "status".into()]),
                op: p::CompareOp::Eq,
                value: p::RawJson(Bytes::from(format!("\"{status}\""))),
            }])),
            ..Default::default()
        };
        match remote.put(rid("g1"), body("issue", r#"{"status":"x"}"#), want("closed")).await {
            Err(p::BdpError::PreconditionFailed { .. }) => {}
            other => panic!("a missed precondition must be PreconditionFailed; got {other:?}"),
        }
        remote
            .put(rid("g1"), body("issue", r#"{"status":"done"}"#), want("wip"))
            .await
            .expect("a satisfied precondition applies");
        let got = remote.get(&rid("g1"), None).await.unwrap().value.unwrap();
        assert_eq!(props(&got), serde_json::json!({"status":"done"}));
    })
    .await;
}

#[tokio::test]
async fn patch_is_root_addressed_over_the_wire() {
    with_remote(|remote| async move {
        remote
            .put(rid("p1"), body("issue", r#"{"status":"open","tags":["a"]}"#), p::Guards::default())
            .await
            .unwrap();
        let patch = p::JsonPatch(p::RawJson(Bytes::from_static(
            br#"[{"op":"replace","path":"/body/status","value":"closed"},
                 {"op":"add","path":"/body/tags/-","value":"b"},
                 {"op":"replace","path":"/type","value":"issue/bug"}]"#,
        )));
        remote.patch(rid("p1"), patch, p::Guards::default()).await.unwrap();

        let got = remote.get(&rid("p1"), None).await.unwrap().value.unwrap();
        assert_eq!(props(&got), serde_json::json!({"status":"closed","tags":["a","b"]}));
        // `/type` is mutated by the patch and by nothing else — there is no separate argument.
        assert_eq!(&*got.r#type.0, "issue/bug");
    })
    .await;
}

#[tokio::test]
async fn the_scope_record_proxies_verbatim_while_the_op_set_is_filtered() {
    with_remote(|remote| async move {
        // THE SCOPE-WIDE TRAITS PROXY VERBATIM. inmem is versioned and permanent, and a client must
        // read every answer against those: `versioned` says to expect pinned refs, `permanent` says
        // a retired id is 410 rather than 404. Losing or guessing one is worse than losing an op.
        let sc = remote.scope_capabilities();
        assert_eq!(sc.revision_model, p::RevisionModel::Versioned);
        assert_eq!(sc.id_model, p::IdModel::Permanent);
        assert!(sc.retains_retirement_record(), "so its never-existed 404 is reachable");

        // THE OP SET, by contrast, IS filtered to what this client forwards — `apply` is a trait
        // convenience and not a 0.2.3 primitive, so RemoteScope must not advertise it even though
        // inmem does. Two different rules for two different kinds of thing.
        let caps = remote.capabilities();
        assert!(
            !caps.iter().any(|c| matches!(c, p::PrimitiveCapabilities::Apply(_))),
            "RemoteScope must not advertise an op it does not forward"
        );
        assert!(matches!(remote.apply(&[]).await, Ok(r) if r.not_implemented));

        // The guard flags the server really has, not a guess.
        let put = caps
            .iter()
            .find_map(|c| match c {
                p::PrimitiveCapabilities::Put(x) => Some(x),
                _ => None,
            })
            .expect("put advertised");
        assert!(put.if_match && put.if_none_match && put.precondition);
    })
    .await;
}

#[tokio::test]
async fn list_and_the_changefeed_cross_the_wire() {
    with_remote(|remote| async move {
        remote.put(rid("a"), body("issue", r#"{"status":"open"}"#), p::Guards::default()).await.unwrap();
        remote.put(rid("b"), body("note", r#"{"status":"open"}"#), p::Guards::default()).await.unwrap();

        // A filter is projected onto the query string and reconstructed server-side; the SAME
        // grammar carries the precondition guard, so a drift here would desynchronize both.
        let f = p::Filter(vec![p::ListCondition::IsType {
            r#type: p::TypeRef::bare("issue"),
            r#match: p::TypeMatch::Exact,
        }]);
        let items = remote.list(&f, None, p::Page::default()).await.unwrap().value.unwrap();
        let names: Vec<String> = items.iter().map(|r| r.id.id.0.to_string()).collect();
        assert_eq!(names, vec!["a"], "the filter survived the query string: got {names:?}");

        // The feed is read through `pull` — `changes` retired as a capability name when the wire
        // record closed to rc2's eleven, so this client no longer offers it.
        let feed = rid(p::CHANGEFEED_ID);
        let raw = remote.pull(&feed, p::Page::default(), None, None).await.unwrap().value.unwrap();
        let evs: Vec<p::ChangeEvent> = raw
            .iter()
            .map(|r| {
                serde_json::from_slice::<bdp_protocol::wire::WireChangeEvent>(&r.0)
                    .expect("each pulled item is one change event")
                    .into_trait()
            })
            .collect();
        assert_eq!(evs.len(), 2, "both writes are on the feed");
        assert!(evs.iter().all(|e| e.op == p::ChangeOp::Create));
        assert!(evs.windows(2).all(|w| w[0].ordinal < w[1].ordinal), "ordinals increase");
        // A create carries a full post-image, and it arrives as the rep envelope.
        match &evs[0].content {
            Some(p::ChangeContent::Full { representation }) => {
                assert_eq!(&*representation.r#type.0, "issue");
            }
            other => panic!("a create should carry a Full post-image; got {other:?}"),
        }
    })
    .await;
}

/// `pull` over the changefeed, landed BEFORE anything advertises `pull`.
///
/// A ruling remaps `changes` to `pull` in the caps vocabulary (reading `/sys/changes` IS
/// `pull`), and the primitive's own description agrees: core.lumen L668 names exactly two targets,
/// "the changefeed (well-known `/sys/changes`) or a declared stream". This asserts both of them.
///
/// The second assertion is the one that earns its place, and the 2026-11-26 ruling changed
/// what it must require. The plausible wrong implementation is still the same: drop the local
/// guard and every channel reads the changefeed, so a stream nobody declared answers with the
/// global feed's events and looks like it worked. But `not_implemented` is no longer the right
/// refusal — this scope advertises `pull`, so declining locally contradicts its own capability
/// record. The channel is a resource, so an absent one is **404** and a retired one **410**, and
/// the test now requires that, naming WHICH channel was absent.
///
/// The guard this comment used to describe is GONE: `fetch_channel` takes the channel, so the
/// hazard is handled by asking the origin rather than by refusing locally. Recorded because the
/// old wording outlived the code by one commit, which is the failure this binding keeps finding.
#[tokio::test]
async fn pull_reads_the_changefeed_and_refuses_a_stream_nobody_declared() {
    with_raw(|host| async move {
        let remote = RemoteScope::connect(host.clone()).await.expect("connect");
        remote.put(rid("a"), body("issue", r#"{"status":"open"}"#), p::Guards::default()).await.unwrap();
        remote.put(rid("b"), body("note", r#"{"status":"open"}"#), p::Guards::default()).await.unwrap();

        let feed = rid(p::CHANGEFEED_ID);
        let pulled = remote.pull(&feed, p::Page::default(), None, None).await.unwrap();
        let items = pulled.value.expect("the changefeed is a pull target");
        assert_eq!(items.len(), 2, "both writes arrive through pull");

        // `pull`'s element type is the channel's own (L658: `ChangeEvent` for the changefeed), and
        // it must be the SAME serialized shape the route already serves — not a second
        // hand-written encoding of the same events. This compares against the RAW HTTP response,
        // which is stronger than comparing against another client method: it would catch the two
        // of them agreeing on a shape that is wrong.
        let parsed: Vec<serde_json::Value> = items
            .iter()
            .map(|r| serde_json::from_slice(&r.0).expect("each pulled item is one JSON event"))
            .collect();
        let served = raw(&host, "GET", "/sys/changes/-/pull", None, "").await;
        assert_eq!(served.status, 200, "the changefeed route still serves the feed");
        let served = served.json();
        // #815: the changefeed with no `format` answers a `Page`, not a bare array (Lydia, from
        // Core main 6344d67d — reading (A)). The body carries `items`, and a LIVE source always
        // carries a `cursor` with `head:true` when caught up to the live edge. Pinned against the
        // RAW HTTP body, which is stronger than comparing two client methods: it catches the client
        // and server agreeing on a shape that is wrong.
        assert!(
            served.get("items").and_then(|i| i.as_array()).is_some(),
            "the changefeed answers a Page with an `items` array, not a bare array (#815): {served}"
        );
        assert!(
            served.get("cursor").and_then(|c| c.as_str()).is_some(),
            "a live changefeed Page always carries a cursor (#815): {served}"
        );
        assert_eq!(
            served.get("head").and_then(|h| h.as_bool()),
            Some(true),
            "caught up to the live edge, so head:true (#815): {served}"
        );
        assert_eq!(
            &serde_json::Value::Array(parsed.clone()),
            &served["items"],
            "pull hands back exactly the events the route's Page serves"
        );
        // `created`, not `create`: the lifecycle op names are past-tense on the wire (core.lumen
        // L1333, "lowercased (`created` … `call-leave`)") while the trait enum is
        // `ChangeOp::Create`. This expectation was wrong first time round and the test caught it,
        // so the citation stays beside the string.
        for ev in &parsed {
            assert_eq!(ev["op"].as_str(), Some("created"), "{ev}");
        }

        // AND `changes` IS GONE FROM THIS CLIENT, which is the other half of the biconditional:
        // the peer advertises `pull`, so an unadvertised `changes` must not be implemented.
        let retired = remote.changes(p::Page::default(), None, None).await.unwrap();
        assert!(retired.not_implemented, "changes retired as a capability name");
        assert!(retired.value.is_none(), "and answers with nothing");

        // THE OTHER TARGET, under the 2026-11-26 ruling: `pull` advertises the OPERATION,
        // not a channel inventory, so a channel this scope does not hold is an ABSENT RESOURCE —
        // the origin's 404 — and NOT a local `not_implemented`. Declining locally would have
        // contradicted this scope's own capability record, which advertises `pull`.
        //
        // This assertion replaces one that required `not_implemented`. That was the honest answer
        // only while the breadth question was open; the clarification is exactly what removed its
        // grounding.
        let stream = rid("some/declared/stream");
        match remote.pull(&stream, p::Page::default(), None, None).await {
            Err(p::BdpError::NotFound(id)) => {
                // and it names WHICH channel was absent, not a scopeless id
                assert_eq!(id.id.0.to_string(), "some/declared/stream", "the 404 names the channel");
            }
            other => panic!("an absent channel must fault NotFound (404); got {other:?}"),
        }

        // THE DISCRIMINATING ARM: the changefeed still reads through the same code path, so the
        // fix cannot have been "refuse everything". The hazard the old assertion guarded — the
        // changefeed's events served under another id — is now guarded by the 404 above plus this.
        let feed = remote
            .pull(&rid(p::CHANGEFEED_ID), p::Page::default(), None, None)
            .await
            .expect("the changefeed still pulls");
        assert_eq!(feed.value.as_ref().map(Vec::len), Some(2), "both writes still arrive");
    })
    .await;
}

// ---- the wire itself ------------------------------------------------------------

#[tokio::test]
async fn the_discovery_floor_is_at_its_fixed_paths() {
    with_raw(|host| async move {
        // These three paths are load-bearing: a client MAY hardcode them.
        let desc = raw(&host, "GET", "/", None, "").await;
        assert_eq!(desc.status, 200);
        // `version`, not `bdp` — rc2 `ServiceDescriptor`. This asserted a field name no revision
        // of the spec has used.
        assert_eq!(desc.json().get("version").and_then(Value::as_str), Some("0.2.3"));
        assert!(desc.json().get("bdp").is_none(), "the old field name is gone, not aliased");
        // `links` IS A NAMED-FIELD OBJECT in the body (rc2 `ServiceLinks`); the `{rel, href}`
        // array with registered relation tokens is the `Link` HEADER's shape and belongs only
        // there. This test asserted the header's shape in the body and passed, because the data
        // and the relation names were both right — only the container was wrong.
        let j = desc.json();
        let links = j.get("links").and_then(Value::as_object).expect("links is an object");
        assert_eq!(links.get("serviceDesc").and_then(Value::as_str), Some("/bdp/openapi"));
        assert_eq!(links.get("serviceMeta").and_then(Value::as_str), Some("/sys/capabilities"));
        assert_eq!(links.get("changes").and_then(Value::as_str), Some("/sys/changes"));
        // "A relation's absence means the service does not offer it" — so an unoffered relation is
        // omitted rather than present-and-empty.
        assert!(!links.contains_key("serviceDoc"), "no docs offered, so no key: {j}");

        // THE HEADER STILL CARRIES THE RFC 8288 RELATIONS, built from the same fields, so the two
        // cannot disagree about a rel.
        let link_hdr = desc.header("link").expect("the Link header mirrors them").to_string();
        for rel in ["service-desc", "service-meta", "tag:bdp.dev,2026:rel/changes"] {
            assert!(link_hdr.contains(rel), "the header keeps the registered relation {rel}: {link_hdr}");
        }

        let caps = raw(&host, "GET", "/sys/capabilities", None, "").await;
        assert_eq!(caps.status, 200);
        // Two levels: the per-primitive set under `core`, the scope-wide traits under `scope`.
        let j = caps.json();
        let a = advertisement(&j);
        assert!(a.get("core").and_then(Value::as_object).is_some(), "core is a record: {j}");
        assert!(a["core"].get("show").is_some(), "`show` is the mandatory floor and always present");
        let sc = a.get("scope").expect("scope level");
        // Stated outright, never implied by presence — a client reads every answer against these.
        assert!(sc.get("revisionModel").and_then(Value::as_str).is_some(), "revisionModel stated");
        assert!(sc.get("idModel").and_then(Value::as_str).is_some(), "idModel stated");
        // #734: `revisions` advertises `RevisionsCaps { selector }` — `selector` is REQUIRED, so the
        // rc1-era empty `{}` is non-conformant. inmem is versioned and honours no selector, so it is
        // `false`.
        let rev = a["core"]
            .get("revisions")
            .expect("inmem is versioned, so it advertises `revisions`");
        assert_eq!(
            rev.get("selector").and_then(Value::as_bool),
            Some(false),
            "revisions advertises `selector: false`, not an empty object: {j}"
        );
    })
    .await;
}

#[tokio::test]
async fn the_action_fence_carries_actions_and_an_unknown_one_is_404() {
    with_raw(|host| async move {
        // Create is a scope-level action at the fence with an EMPTY left side.
        let created = create_proposing(
            &host,
            "fence-1",
            r#"{"type":"issue","body":{}}"#,
        )
        .await;
        assert_eq!(created.status, 201, "create is 201: {:?}", created.json());
        assert_eq!(created.header("location"), Some("/fence-1"), "Location names the new resource");

        // An id that merely LOOKS like a verb is an ordinary resource — the ambiguity that killed
        // the sub-path convention is gone.
        let r = raw(&host, "PUT", "/export", Some("application/json"), r#"{"type":"issue","body":{}}"#).await;
        assert_eq!(r.status, 200, "`export` is a perfectly good id");
        assert_eq!(raw(&host, "GET", "/export", None, "").await.status, 200);

        // An unknown action to the right of the fence is a 404 and NOT a resource read.
        let bogus = raw(&host, "GET", "/fence-1/-/bogus", None, "").await;
        assert_eq!(bogus.status, 404);
        assert_eq!(bogus.code(), "resource-not-found");

        // A percent-encoded hyphen cannot forge a fence: the match is pre-decode, so this is a read
        // of the id `a/-/revisions`, which does not exist — 404 from the SCOPE, not a revisions call.
        let forged = raw(&host, "GET", "/a/%2D/revisions", None, "").await;
        assert_eq!(forged.status, 404);
    })
    .await;
}

#[tokio::test]
async fn the_status_and_problem_codes_are_the_d8_d9_vocabulary() {
    with_raw(|host| async move {
        let rep = r#"{"type":"issue","body":{"status":"open"}}"#;
        let put = raw(&host, "PUT", "/s1", Some("application/json"), rep).await;
        assert_eq!(put.status, 200);
        let etag = put.header("etag").expect("a write reports the minted rev as an ETag").to_string();
        // The rev is a STRONG, double-quoted entity-tag, which is what makes `If-Match` conformant.
        assert!(etag.starts_with('"') && etag.ends_with('"'), "ETag must be quoted: {etag}");

        // 404 for an absent resource.
        let missing = raw(&host, "GET", "/nope", None, "").await;
        assert_eq!((missing.status, missing.code().as_str()), (404, "resource-not-found"));
        assert_eq!(
            missing.header("content-type"),
            Some("application/problem+json"),
            "a failing body is an RFC 9457 Problem"
        );
        // The problem type is a stable `tag:` URI, not a dereferenceable URL.
        let ty = missing.json().get("type").and_then(Value::as_str).unwrap_or_default().to_string();
        assert_eq!(ty, "tag:bdp.dev,2026:problem/resource-not-found");

        // 412 revision-mismatch for a stale If-Match...
        let stale = raw_h(&host, "PUT", "/s1", vec![("if-match", "\"rev-bogus\""), ("content-type", "application/json")], rep).await;
        assert_eq!((stale.status, stale.code().as_str()), (412, "revision-mismatch"));
        // ...and 409 identity-taken for an If-None-Match collision. Both are "the write did not
        // apply", and the status alone cannot tell them apart — which is why the code exists.
        let taken = raw_h(&host, "PUT", "/s1", vec![("if-none-match", "*"), ("content-type", "application/json")], rep).await;
        assert_eq!((taken.status, taken.code().as_str()), (409, "identity-taken"));

        // 415 for a direct patch whose media type is not json-patch+json, so an RFC 7396
        // merge-patch is never silently applied as though it were RFC 6902.
        let wrong_ct = raw(
            &host,
            "PATCH",
            "/s1",
            Some("application/json"),
            r#"[{"op":"replace","path":"/body/status","value":"x"}]"#,
        )
        .await;
        assert_eq!((wrong_ct.status, wrong_ct.code().as_str()), (415, "unsupported-media-type"));
        let no_ct = raw(&host, "PATCH", "/s1", None, "[]").await;
        assert_eq!((no_ct.status, no_ct.code().as_str()), (415, "unsupported-media-type"));
        // The same patch with the right media type succeeds.
        let ok_ct = raw(
            &host,
            "PATCH",
            "/s1",
            Some("application/json-patch+json"),
            r#"[{"op":"replace","path":"/body/status","value":"x"}]"#,
        )
        .await;
        assert_eq!(ok_ct.status, 200);

        // 410 Gone for a retired id, distinct from the 404 above.
        assert_eq!(raw(&host, "DELETE", "/s1", None, "").await.status, 200);
        let gone = raw(&host, "GET", "/s1", None, "").await;
        assert_eq!((gone.status, gone.code().as_str()), (410, "resource-erased"));
    })
    .await;
}

#[tokio::test]
async fn delete_returns_a_self_describing_rev_not_a_bare_string() {
    with_raw(|host| async move {
        raw(&host, "PUT", "/d1", Some("application/json"), r#"{"type":"issue","body":{}}"#).await;
        let del = raw(&host, "DELETE", "/d1", None, "").await;
        assert_eq!(del.status, 200);
        // The normative rule: a bare `Rev` return lowers to `{"rev": <Rev>}`, never a raw JSON
        // string — so a reader never has to guess what an unlabelled string meant.
        let j = del.json();
        assert!(j.is_object(), "delete must return an object, got {j}");
        assert!(j.get("rev").and_then(Value::as_str).is_some(), "with a `rev` member: {j}");
        // #731: the body is a `DeleteResult` (core.lumen#DeleteResult), a superset of the bare
        // `{"rev":…}` — `cascaded` is a (here empty) array and `dryRun` echoes the request.
        assert!(
            j.get("cascaded").and_then(Value::as_array).is_some_and(|a| a.is_empty()),
            "cascaded is an empty array (no cascade here): {j}"
        );
        assert_eq!(
            j.get("dryRun").and_then(Value::as_bool),
            Some(false),
            "dryRun echoes the request: {j}"
        );
        assert_eq!(del.header("etag").map(|e| e.trim_matches('"').to_string()),
                   j.get("rev").and_then(Value::as_str).map(str::to_string),
                   "the ETag mirrors the tombstone rev");
    })
    .await;
}

#[tokio::test]
async fn a_closed_create_body_refuses_an_unknown_envelope_member() {
    with_raw(|host| async move {
        // `create` input is CLOSED: an envelope member Core does not define is REFUSED, not ignored.
        // Ignoring it would silently drop data the caller believed it had sent.
        let bad = create_proposing(
            &host,
            "closed-1",
            r#"{"type":"issue","body":{},"properties":{"legacy":true}}"#,
        )
        .await;
        assert_eq!(bad.status, 400, "{:?}", bad.json());
        // `invalid-parameter` since gastownhall/bdp#468 (2026-11-28), which pins the code
        // for input closedness on BOTH ops: "an envelope member Core does not define is refused
        // `400` (`invalid-parameter`), not ignored". The status was already right; the code was
        // `malformed-request` because closedness was enforced incidentally, by
        // `deny_unknown_fields`, and an unknown field is a deserialization error. A client
        // branching on `code` was told to look for a bug in its own serializer.
        assert_eq!(bad.code(), "invalid-parameter", "{:?}", bad.json());
        // ...and the member is NAMED, which an unknown-field parse error could not do while the
        // refusal came out of serde.
        let detail = bad.json().get("detail").and_then(Value::as_str).unwrap_or_default().to_string();
        assert!(
            detail.contains("properties"),
            "the refusal must name the offending member: {detail:?}"
        );
        // Nothing was created.
        assert_eq!(raw(&host, "GET", "/closed-1", None, "").await.status, 404);
    })
    .await;
}

#[tokio::test]
async fn an_unadvertised_body_form_spill_is_refused_not_half_served() {
    with_raw(|host| async move {
        // This scope does not advertise `bodyFormSpill`. "An optional feature is never
        // half-present": the route exists, and it says no with `request-too-large` rather than
        // quietly accepting a guard the capabilities deny.
        let spill = raw(
            &host,
            "POST",
            "/x1/-/put",
            Some("application/vnd.bdp.envelope+json"),
            r#"{"representation":{"type":"issue","body":{}}}"#,
        )
        .await;
        assert_eq!((spill.status, spill.code().as_str()), (413, "request-too-large"));

        // `bodyFormSpill` is a SCOPE-WIDE trait, not a per-op one — it describes the whole scope's
        // willingness to accept a spilled body, so it moved to the scope level with the model traits.
        let caps = raw(&host, "GET", "/sys/capabilities", None, "").await.json();
        assert_eq!(
            advertisement(&caps).get("scope").and_then(|s| s.get("bodyFormSpill")).and_then(Value::as_bool),
            Some(false),
            "the refusal matches the advertisement"
        );
    })
    .await;
}

#[tokio::test]
async fn an_unoffered_primitive_says_capability_not_supported() {
    with_raw(|host| async move {
        // A primitive this binding does not offer is refused with the spec's code for exactly that
        // — so a client is told, not left to infer from a 404 or a 500.
        //
        // `export`, `revisions` and `import` each left this list as their route was bound; `call`
        // left it too once the binding took on answering `/sys/packages/stdlib/reflect` for every scope
        // (gastownhall/bdp#687) — `call` is now OFFERED everywhere, so an op that resolves to
        // nothing faults 404 (unresolvable operation), not 405, and `call` is no longer an
        // un-offered primitive. What remains is `push` on the changefeed (`/sys/changes/-/push`), a channel surface
        // no store here offers. `apply` and `resolve` are absent from this list because they are
        // absent from §3.3 — they have no route to refuse.
        for (method, target) in [
            ("POST", "/sys/changes/-/push"),
        ] {
            let r = raw(&host, method, target, Some("application/json"), "{}").await;
            // 405, not 501: D.8's own 405 line is "pull / push on the wrong channel direction;
            // patch where a Scope offers no patch", so an un-offered primitive is a 405 and
            // `capability-not-supported` is its code. This asserted 501 — which is in NO D.8 list —
            // because the CODE was in the closed D.9 vocabulary and I took the status with it.
            assert_eq!(r.status, 405, "{method} {target} -> {:?}", r.json());
            assert_eq!(r.code(), "capability-not-supported", "{method} {target}");
        }
    })
    .await;
}

#[tokio::test]
async fn protocol_over_protocol_is_transparent() {
    // A `RemoteScope` fronted by another `Server`: the boundary is crossed twice over real sockets.
    // If the binding is faithful, two hops read exactly like none — this is what the conformance
    // grid's Mixed column rests on.
    let inner_l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let inner_addr = inner_l.local_addr().unwrap();
    let backend = InMemScope::new("test");
    let caps = backend.capabilities();
    let scope_caps = backend.scope_capabilities();
    let inner = Server::new(backend);

    let outer_l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let outer_addr = outer_l.local_addr().unwrap();
    let outer = Server::new(RemoteScope::with_capabilities(inner_addr.to_string(), caps, scope_caps));

    let mut done = false;
    tokio::select! {
        r = inner.serve(inner_l) => { let _ = r; }
        r = outer.serve(outer_l) => { let _ = r; }
        () = async {
            let remote = RemoteScope::connect(outer_addr.to_string()).await.expect("connect outer");
            remote
                .put(rid("m1"), body("issue/task", r#"{"status":"open"}"#), p::Guards::default())
                .await
                .unwrap();
            let got = remote.get(&rid("m1"), None).await.unwrap().value.unwrap();
            assert_eq!(&*got.r#type.0, "issue/task");
            assert_eq!(props(&got), serde_json::json!({"status":"open"}));
            // An error must survive BOTH hops with its identity intact — a 410 that decayed to a
            // 500 somewhere in the middle is the classic two-hop failure.
            remote.delete(rid("m1"), p::Guards::default()).await.unwrap();
            match remote.get(&rid("m1"), None).await {
                Err(p::BdpError::Erased { .. }) => {}
                other => panic!("Erased must survive two hops; got {other:?}"),
            }
            done = true;
        } => {}
    }
    assert!(done, "a server loop ended before the client work finished");
}

#[tokio::test]
async fn a_fault_crosses_the_wire_without_losing_its_structured_fields() {
    // The failure this guards against is SILENT: a client that recovers a fault's fields by parsing
    // `detail` cannot, so it rebuilds the error with them empty and the caller sees a less
    // informative fault than the server raised — a Direct-vs-Protocol divergence with nothing
    // failing anywhere. So the fields are structured Problem members, and this asserts they arrive.
    with_remote(|remote| async move {
        let w = remote.put(rid("f1"), body("issue", "{}"), p::Guards::default()).await.unwrap();
        let current = w.value.unwrap().rev.expect("minted rev");

        match remote
            .put(rid("f1"), body("issue", "{}"), p::Guards::if_revision(p::Rev(Arc::from("rev-stale"))))
            .await
        {
            Err(p::BdpError::RevisionMismatch { expected, found, .. }) => {
                assert_eq!(&*expected.0, "rev-stale", "the expected rev survived");
                assert_eq!(
                    found.map(|r| r.0.to_string()),
                    Some(current.0.to_string()),
                    "the FOUND rev survived too — this is the field a detail-parsing client loses"
                );
            }
            other => panic!("expected RevisionMismatch; got {other:?}"),
        }

        remote.delete(rid("f1"), p::Guards::default()).await.unwrap();
        match remote.get(&rid("f1"), None).await {
            Err(p::BdpError::Erased { at, .. }) => {
                // An UNPINNED read carries no rev, so `at` can only have come from the Problem.
                assert!(!at.0.is_empty(), "the tombstone revision survived the wire");
            }
            other => panic!("expected Erased; got {other:?}"),
        }
    })
    .await;
}

// ---- export: the JSONL bulk read --------------------------------------------------

#[tokio::test]
async fn export_crosses_the_wire_as_jsonl_and_stays_whole() {
    with_remote(|remote| async move {
        remote.create(Some(p::RequestedId::Exact(p::Id(Arc::from("e1")))), body("issue", r#"{"n":1}"#)).await.unwrap();
        remote.create(Some(p::RequestedId::Exact(p::Id(Arc::from("e2")))), body("issue", r#"{"n":2}"#)).await.unwrap();

        let out = remote.export(&p::Filter::default(), None, false, p::Page::default()).await.unwrap();
        assert!(!out.not_implemented, "export must be served now that the route is bound");
        let records = out.value.expect("an export stream");

        // THE READER'S OBLIGATION, run on the far side of the wire. This is the assertion that
        // matters: a stream that crossed the transport must still satisfy the same truncation check
        // a local caller owes, and the terminator's count must still agree with the records it
        // closes over. A framing bug that dropped or duplicated a line shows up here and nowhere
        // else.
        assert_eq!(p::ExportRecord::check_terminated(&records), Ok(2));
        assert!(matches!(records.first(), Some(p::ExportRecord::Begin(_))), "opens with a begin line");

        let ids: Vec<String> = records
            .iter()
            .filter_map(|r| match r {
                p::ExportRecord::Record(res) => Some(res.id.id.0.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(ids, vec!["e1".to_string(), "e2".to_string()]);
    })
    .await;
}

#[tokio::test]
async fn the_export_route_serves_jsonl_and_guards_its_query_string() {
    with_raw(|host| async move {
        let r = create_proposing(&host, "x1", r#"{"type":"issue","body":{}}"#).await;
        assert_eq!(r.status, 201);

        let r = raw(&host, "GET", "/-/export", None, "").await;
        assert_eq!(r.status, 200);
        let ct = r
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| v.clone())
            .unwrap_or_default();
        assert_eq!(ct, "application/jsonl", "core.lumen#export fixes the media type");

        let text = String::from_utf8(r.body).unwrap();
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        assert_eq!(lines.len(), 3, "begin + one record + end: {text}");
        assert!(lines[0].contains(r#""kind":"export-begin""#), "{}", lines[0]);
        assert!(lines[0].contains(r#""scope":"#), "the begin line carries its scope: {}", lines[0]);
        assert!(lines[2].contains(r#""kind":"export-end""#), "{}", lines[2]);

        // `?revisions=` IS STRICT. Serving current state to a caller who asked for a full-history
        // backup produces a well-formed stream that nothing downstream can tell from a correct
        // one, so a value that is not exactly `true`/`false` faults instead of defaulting.
        assert_eq!(raw(&host, "GET", "/-/export?revisions=true", None, "").await.status, 200);
        assert_eq!(raw(&host, "GET", "/-/export?revisions=false", None, "").await.status, 200);
        let r = raw(&host, "GET", "/-/export?revisions=yes", None, "").await;
        assert_eq!(r.status, 400, "a misspelled revisions flag must not be read as false");

        // A selector is a refusal the caller fixes (400 invalid-parameter per ea2495c6 + ae703386), not an
        // absent primitive.
        let r = raw(&host, "GET", "/-/export?select=/body", None, "").await;
        assert_eq!(r.status, 400);
        assert_eq!(r.code(), "invalid-parameter");
    })
    .await;
}

/// #814: `where` labels the stream `filtered` (no `partial`); import accepts it, leaves resources
/// it does not carry alone, and refuses a `projected` stream with 400.
#[tokio::test]
async fn export_labels_filtered_and_import_refuses_only_a_projected_stream() {
    with_raw(|host| async move {
        assert_eq!(create_proposing(&host, "x1", r#"{"type":"issue","body":{"s":"open"}}"#).await.status, 201);
        assert_eq!(create_proposing(&host, "x2", r#"{"type":"issue","body":{"s":"done"}}"#).await.status, 201);

        let begin = |bytes: &[u8]| -> Value {
            serde_json::from_str(std::str::from_utf8(bytes).unwrap().lines().next().unwrap()).unwrap()
        };

        let whole = raw(&host, "GET", "/-/export", None, "").await;
        let b = begin(&whole.body);
        for member in ["filtered", "projected", "partial"] {
            assert!(b.get(member).is_none(), "a complete export carries no `{member}`: {b}");
        }

        let where_ = "%5B%7B%22kind%22%3A%22compare%22%2C%22field%22%3A%5B%22body%22%2C%22s%22%5D%2C%22op%22%3A%22eq%22%2C%22value%22%3A%22open%22%7D%5D";
        let cut = raw(&host, "GET", &format!("/-/export?where={where_}"), None, "").await;
        assert_eq!(cut.status, 200, "{:?}", cut.json());
        let b = begin(&cut.body);
        assert_eq!(b["filtered"], true, "{b}");
        assert!(b.get("projected").is_none() && b.get("partial").is_none(), "{b}");

        let stream = String::from_utf8(cut.body).unwrap();
        let r = raw(&host, "POST", "/-/import", Some("application/jsonl"), &stream).await;
        assert_eq!(r.status, 200, "a filtered stream imports: {:?}", r.json());
        assert_eq!(raw(&host, "GET", "/x2", None, "").await.status, 200, "import deletes nothing");

        let projected = stream.replacen(r#""filtered":true"#, r#""projected":true"#, 1);
        assert_ne!(projected, stream);
        let r = raw(&host, "POST", "/-/import", Some("application/jsonl"), &projected).await;
        assert_eq!(r.status, 400, "{:?}", r.json());
    })
    .await;
}

/// #811: `?revive=true` brings a deleted resource back, continuing its history.
#[tokio::test]
async fn put_revive_brings_a_deleted_resource_back() {
    with_raw(|host| async move {
        let put = |target: &'static str, headers: Vec<(&'static str, &'static str)>| {
            let host = host.clone();
            async move {
                let mut h = vec![("content-type", "application/json")];
                h.extend(headers);
                raw_h(&host, "PUT", target, h, r#"{"type":"issue","body":{"n":1}}"#).await
            }
        };

        let caps = raw(&host, "GET", "/sys/capabilities", None, "").await.json();
        assert_eq!(advertisement(&caps)["core"]["put"]["revive"], true);

        assert_eq!(put("/r1", vec![]).await.status, 200);
        let deleted = raw(&host, "DELETE", "/r1", None, "").await;
        assert_eq!(deleted.status, 200);
        let tombstone = deleted.json()["rev"].as_str().expect("tombstone rev").to_string();

        // Nothing revives by accident, and the other claiming paths are unchanged.
        let r = put("/r1", vec![]).await;
        assert_eq!((r.status, r.code().as_str()), (410, "resource-erased"));
        assert_eq!(put("/r1?revive=false", vec![]).await.status, 410);
        let r = put("/r1?revive=true", vec![("if-none-match", "*")]).await;
        assert_eq!((r.status, r.code().as_str()), (409, "identity-taken"));
        let r = create_proposing(&host, "r1", r#"{"type":"issue","body":{}}"#).await;
        assert_eq!((r.status, r.code().as_str()), (409, "identity-taken"));
        let r = raw(&host, "PATCH", "/r1?revive=true", Some("application/json-patch+json"), "[]").await;
        assert_eq!(r.status, 410, "patch cannot revive");
        let r = put("/r1?revive=yes", vec![]).await;
        assert_eq!((r.status, r.code().as_str()), (400, "invalid-parameter"));

        let r = put("/r1?revive=true", vec![]).await;
        assert_eq!(r.status, 200, "{:?}", r.json());
        let read = raw(&host, "GET", "/r1", None, "").await;
        assert_eq!(read.status, 200);
        let prov = read.json()["provenance"].clone();
        assert_eq!(prov["inception"], "revive", "{prov}");
        assert_eq!(prov["previousRevision"], tombstone.as_str(), "{prov}");

        // On a never-used id and on a live one it is an ordinary put.
        assert_eq!(put("/r2?revive=true", vec![]).await.status, 200);
        let first = raw(&host, "GET", "/r2", None, "").await.json();
        assert_eq!(first["provenance"]["inception"], "create");
        assert_eq!(put("/r2?revive=true", vec![]).await.status, 200);
        let again = raw(&host, "GET", "/r2", None, "").await.json();
        assert_eq!(again["id"], first["id"], "an unchanged live put mints nothing");
    })
    .await;
}

/// The client sends `revive` alongside `precondition`.
#[tokio::test]
async fn the_remote_client_carries_revive() {
    with_remote(|remote| async move {
        let t = rid("rv");
        remote.put(t.clone(), body("issue", "{}"), p::Guards::default()).await.unwrap();
        remote.delete(t.clone(), p::Guards::default()).await.unwrap();
        let revive = p::Guards { revive: true, ..Default::default() };
        remote.put(t.clone(), body("issue", "{}"), revive).await.unwrap();
        let read = remote.get(&t, None).await.unwrap().value.unwrap();
        assert_eq!(read.provenance.unwrap().inception, p::Inception::Revive);
    })
    .await;
}

/// #800: `{"kind":"not","condition":…}` on enumerate `where`, export `where` and `precondition`.
/// `not` over an absent member matches.
#[tokio::test]
async fn the_not_condition_applies_wherever_a_filter_does() {
    with_raw(|host| async move {
        for (id, b) in [("yes", r#"{"pinned":true}"#), ("no", r#"{"pinned":false}"#), ("unset", "{}")] {
            let rep = format!(r#"{{"type":"issue","body":{b}}}"#);
            assert_eq!(create_proposing(&host, id, &rep).await.status, 201);
        }
        let not_pinned = bdp_protocol::http::pct_encode(
            r#"[{"kind":"not","condition":{"kind":"compare","field":["body","pinned"],"op":"eq","value":true}}]"#,
        );

        let caps = raw(&host, "GET", "/sys/capabilities", None, "").await.json();
        let kinds = advertisement(&caps)["core"]["enumerate"]["conditions"].clone();
        assert!(kinds.as_array().unwrap().iter().any(|k| k == "not"), "{kinds}");

        let r = raw(&host, "GET", &format!("/-/enumerate?where={not_pinned}"), None, "").await;
        assert_eq!(r.status, 200, "{:?}", r.json());
        let mut ids: Vec<String> = r.json()["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["id"]["id"].as_str().unwrap().to_string())
            .collect();
        ids.sort();
        assert_eq!(ids, ["no", "unset"]);

        let r = raw(&host, "GET", &format!("/-/export?where={not_pinned}"), None, "").await;
        assert_eq!(r.status, 200);
        let text = String::from_utf8(r.body).unwrap();
        assert!(text.contains(r#""count":2"#), "{text}");

        let patch = |id: &str| {
            let target = format!("/{id}?precondition={not_pinned}");
            let host = host.clone();
            async move {
                raw(&host, "PATCH", &target, Some("application/json-patch+json"),
                    r#"[{"op":"add","path":"/body/seen","value":true}]"#).await
            }
        };
        assert_eq!(patch("unset").await.status, 200);
        let r = patch("yes").await;
        assert_eq!((r.status, r.code().as_str()), (412, "precondition-failed"));

        // The roots rule reaches inside `not`.
        let bad = bdp_protocol::http::pct_encode(
            r#"[{"kind":"not","condition":{"kind":"has","field":["nonsense"]}}]"#,
        );
        let r = raw(&host, "GET", &format!("/-/enumerate?where={bad}"), None, "").await;
        assert_eq!((r.status, r.code().as_str()), (400, "invalid-parameter"));
    })
    .await;
}

/// #793: a number the scope cannot keep exactly is refused `validation-failed`, never rounded.
#[tokio::test]
async fn a_body_number_that_cannot_be_kept_exactly_is_refused() {
    with_raw(|host| async move {
        let put = |id: &'static str, rep: &'static str| {
            let host = host.clone();
            async move { raw(&host, "PUT", id, Some("application/json"), rep).await }
        };
        for rep in [
            r#"{"type":"issue","body":{"n":123456789012345678901234567890}}"#,
            r#"{"type":"issue","body":{"n":0.1000000000000000000001}}"#,
            r#"{"type":"issue","body":{"n":1e400}}"#,
            r#"{"type":"issue","body":{},"metadata":{"n":18446744073709551616}}"#,
        ] {
            let r = put("/n1", rep).await;
            assert_eq!((r.status, r.code().as_str()), (400, "validation-failed"), "{rep}");
        }
        assert_eq!(raw(&host, "GET", "/n1", None, "").await.status, 404, "nothing was written");

        // Past 2^53 but still an exact integer: accepted, and it reads back digit for digit.
        let r = put("/n2", r#"{"type":"issue","body":{"n":9007199254740993,"f":0.1}}"#).await;
        assert_eq!(r.status, 200, "{:?}", r.json());
        for target in ["/n2", "/-/enumerate", "/-/export"] {
            let r = raw(&host, "GET", target, None, "").await;
            let text = String::from_utf8(r.body).unwrap();
            assert!(text.contains("9007199254740993"), "{target}: {text}");
        }

        let r = raw(&host, "PATCH", "/n2", Some("application/json-patch+json"),
            r#"[{"op":"replace","path":"/body/n","value":18446744073709551616}]"#).await;
        assert_eq!((r.status, r.code().as_str()), (400, "validation-failed"), "{:?}", r.json());
    })
    .await;
}

/// #794: a resource's `authority` is served absolute on every read and every change event, and
/// writing the served form back changes nothing.
#[tokio::test]
async fn a_resources_authority_is_served_absolute_on_every_read() {
    with_raw(|host| async move {
        let base = format!("http://{host}");
        let rep = r#"{"type":"issue","authority":{"id":"defs/issue"},"body":{}}"#;
        assert_eq!(create_proposing(&host, "a1", rep).await.status, 201);

        let want = serde_json::json!({"scope": base, "id": "defs/issue"});
        let shown = raw(&host, "GET", "/a1", None, "").await.json();
        assert_eq!(shown["authority"], want, "show");
        let listed = raw(&host, "GET", "/-/enumerate", None, "").await.json();
        assert_eq!(listed["items"][0]["authority"], want, "enumerate");
        let history = raw(&host, "GET", "/a1/-/revisions", None, "").await.json();
        assert_eq!(history["items"][0]["authority"], want, "revisions");
        let export = String::from_utf8(raw(&host, "GET", "/-/export", None, "").await.body).unwrap();
        let line: Value = serde_json::from_str(export.lines().nth(1).unwrap()).unwrap();
        assert_eq!(line["authority"], want, "export");
        let feed = raw(&host, "GET", "/sys/changes/-/pull", None, "").await.json();
        assert_eq!(feed["items"][0]["content"]["representation"]["authority"], want, "event: {feed}");

        let r = raw(&host, "PUT", "/a1", Some("application/json"), &shown.to_string()).await;
        assert_eq!(r.status, 200, "{:?}", r.json());
        let again = raw(&host, "GET", "/a1", None, "").await.json();
        assert_eq!(again["id"], shown["id"], "a show -> put round-trip mints nothing");
        let r = raw(&host, "POST", "/-/import", Some("application/jsonl"), &export).await;
        assert_eq!(r.status, 200);
        assert_eq!(raw(&host, "GET", "/a1", None, "").await.json()["id"], shown["id"]);

        // Another scope's URL, and a plain URI, are served as given.
        for (id, authority) in [
            ("a2", r#"{"scope":"https://types.example/scope","id":"issue"}"#),
            ("a3", r#"{"scope":"uri","id":"https://types.example/issue.md"}"#),
        ] {
            let rep = format!(r#"{{"type":"issue","authority":{authority},"body":{{}}}}"#);
            assert_eq!(create_proposing(&host, id, &rep).await.status, 201);
            let got = raw(&host, "GET", &format!("/{id}"), None, "").await.json();
            assert_eq!(got["authority"], serde_json::from_str::<Value>(authority).unwrap());
        }
    })
    .await;
}

/// #766: `lt`/`le`/`gt`/`ge` match only a value of the operand's JSON type.
#[tokio::test]
async fn ordering_operators_match_only_the_operands_json_type() {
    with_raw(|host| async move {
        for (id, v) in [
            ("s19", r#""2019""#), ("s21", r#""2021""#), ("n9", "9"), ("n10", "10"),
            ("yes", "true"), ("nul", "null"), ("obj", "{}"), ("arr", "[1]"),
        ] {
            let rep = format!(r#"{{"type":"issue","body":{{"v":{v}}}}}"#);
            assert_eq!(create_proposing(&host, id, &rep).await.status, 201);
        }
        for (op, value, want) in [
            ("lt", r#""2020""#, vec!["s19"]),
            ("ge", r#""2020""#, vec!["s21"]),
            // Numerically: 9 < 10, which as text it is not.
            ("lt", "10", vec!["n9"]),
            ("ge", "9", vec!["n10", "n9"]),
            ("gt", "false", vec!["yes"]),
            ("lt", "null", vec![]),
        ] {
            let filter = bdp_protocol::http::pct_encode(&format!(
                r#"[{{"kind":"compare","field":["body","v"],"op":"{op}","value":{value}}}]"#
            ));
            let r = raw(&host, "GET", &format!("/-/enumerate?where={filter}"), None, "").await;
            assert_eq!(r.status, 200, "{:?}", r.json());
            let mut ids: Vec<String> = r.json()["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| i["id"]["id"].as_str().unwrap().to_string())
                .collect();
            ids.sort();
            assert_eq!(ids, want, "{op} {value}");
        }
    })
    .await;
}

/// #639: a `rev` where an unpinned reference is expected is declined. The URL cannot carry one, so
/// the client must refuse rather than drop it.
#[tokio::test]
async fn the_remote_client_refuses_a_pinned_ref_where_unpinned_is_expected() {
    with_remote(|remote| async move {
        let t = rid("u1");
        let pinned = remote
            .put(t.clone(), body("issue", "{}"), p::Guards::default())
            .await
            .unwrap()
            .value
            .unwrap();
        assert!(pinned.rev.is_some());
        let refused = |e: p::BdpError| {
            assert!(matches!(e, p::BdpError::InvalidParameter { .. }), "got {e:?}")
        };
        let patch = p::JsonPatch(p::RawJson(Bytes::from_static(b"[]")));
        refused(remote.put(pinned.clone(), body("issue", "{}"), p::Guards::default()).await.unwrap_err());
        refused(remote.patch(pinned.clone(), patch, p::Guards::default()).await.unwrap_err());
        refused(remote.revisions(&pinned, None, p::Page::default()).await.unwrap_err());
        refused(remote.pull(&pinned, p::Page::default(), None, None).await.unwrap_err());
        refused(remote.delete(pinned, p::Guards::default()).await.unwrap_err());
        remote.get(&t, None).await.expect("nothing was deleted");
    })
    .await;
}

/// #695: an intrinsic resource has a validator but no revisions.
#[tokio::test]
async fn an_intrinsic_resource_is_conditional_but_never_pinned() {
    with_raw(|host| async move {
        for target in ["/sys/capabilities", "/sys/changes"] {
            let r = raw(&host, "GET", target, None, "").await;
            assert_eq!(r.status, 200);
            let rev = r.json()["id"]["rev"].as_str().expect("validator rev").to_string();
            let tag = format!("\"{rev}\"");
            assert_eq!(r.header("etag"), Some(tag.as_str()));

            let same = raw_h(&host, "GET", target, vec![("if-none-match", &tag)], "").await;
            assert_eq!(same.status, 304, "{target}");
            assert!(same.body.is_empty());
            let stale = raw_h(&host, "GET", target, vec![("if-none-match", "\"old\"")], "").await;
            assert_eq!(stale.status, 200, "{target}");

            // Pinned at any rev, the current one included.
            for pin in [rev.as_str(), "old"] {
                let r = raw(&host, "GET", &format!("{target}?revision={pin}"), None, "").await;
                assert_eq!((r.status, r.code().as_str()), (400, "invalid-parameter"), "{target}");
            }
            let r = raw(&host, "GET", &format!("{target}/-/revisions"), None, "").await;
            assert_eq!((r.status, r.code().as_str()), (400, "invalid-parameter"), "{target}");
        }
    })
    .await;
}

/// #816: a write equal as a JSON value mints no revision and no event.
#[tokio::test]
async fn a_write_equal_as_a_json_value_changes_nothing() {
    with_raw(|host| async move {
        let put = |rep: &'static str| {
            let host = host.clone();
            async move { raw(&host, "PUT", "/eq", Some("application/json"), rep).await }
        };
        assert_eq!(put(r#"{"type":"issue","body":{"n":1,"l":[100],"s":"x"}}"#).await.status, 200);
        let first = raw(&host, "GET", "/eq", None, "").await.json();

        // Reordered, respaced, numbers and a string respelled.
        let r = put(r#"{ "body": { "s": "\u0078", "l": [1e2], "n": 1.0 }, "type": "issue" }"#).await;
        assert_eq!(r.status, 200);
        assert_eq!(r.header("bdp-transaction"), None);
        let r = raw(&host, "PATCH", "/eq", Some("application/json-patch+json"),
            r#"[{"op":"replace","path":"/body/n","value":1.0}]"#).await;
        assert_eq!(r.status, 200, "{:?}", r.json());

        assert_eq!(raw(&host, "GET", "/eq", None, "").await.json()["id"], first["id"]);
        let feed = raw(&host, "GET", "/sys/changes/-/pull", None, "").await.json();
        assert_eq!(feed["items"].as_array().unwrap().len(), 1, "{feed}");
    })
    .await;
}

/// #795: an ad-hoc type is never `is-a` a Core type, whatever its path.
#[tokio::test]
async fn an_ad_hoc_type_is_never_a_subtype_of_a_core_type() {
    with_raw(|host| async move {
        for (id, rep) in [
            ("adhoc", r#"{"type":"channel/custom","body":{}}"#),
            ("declared", r#"{"type":"channel/custom","authority":{"id":"defs/c"},"body":{}}"#),
            ("mine", r#"{"type":"issue/bug","body":{}}"#),
        ] {
            assert_eq!(create_proposing(&host, id, rep).await.status, 201);
        }
        for (want, ids) in [
            ("channel", vec!["declared"]),
            // Not a Core type, so the path reading still holds for ad-hoc types.
            ("issue", vec!["mine"]),
        ] {
            let filter = bdp_protocol::http::pct_encode(&format!(
                r#"[{{"kind":"is-type","type":{{"type":"{want}"}}}}]"#
            ));
            let r = raw(&host, "GET", &format!("/-/enumerate?where={filter}"), None, "").await;
            let got: Vec<String> = r.json()["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| i["id"]["id"].as_str().unwrap().to_string())
                .collect();
            assert_eq!(got, ids, "is-a {want}");
        }
    })
    .await;
}

/// #768: the core authority is a pinned reference to the core spec, at the revision `GET /` reports.
#[tokio::test]
async fn core_types_are_served_under_the_core_authority() {
    with_raw(|host| async move {
        let revision = raw(&host, "GET", "/", None, "").await.json()["revision"].clone();
        let pin = include_str!("../../../scripts/spec-pin").trim();
        assert!(revision.as_str().is_some_and(|r| r.starts_with(pin)), "{revision}");
        let core = serde_json::json!({
            "scope": "uri",
            "id": "https://github.com/gastownhall/bdp/blob/main/specs/generated/core.md",
            "rev": revision,
        });
        let caps = raw(&host, "GET", "/sys/capabilities", None, "").await.json();
        assert_eq!(caps["type"], "capabilities");
        assert_eq!(caps["authority"], core);
        let feed = raw(&host, "GET", "/sys/changes", None, "").await.json();
        assert_eq!(feed["type"], "channel");
        assert_eq!(feed["authority"], core);
        assert_eq!(feed["body"]["packageAuthority"], core);
    })
    .await;
}

/// #743 and #767: no read here has a selector, so each refuses one and none ignores it.
#[tokio::test]
async fn a_selector_is_refused_on_every_read() {
    with_raw(|host| async move {
        assert_eq!(create_proposing(&host, "sel", r#"{"type":"issue","body":{}}"#).await.status, 201);
        for path in [
            "/sel",
            "/sys/capabilities",
            "/sys/changes",
            "/-/enumerate",
            "/sel/-/revisions",
            "/-/export",
            "/sys/changes/-/pull",
        ] {
            for q in ["select=%7B%7D", "include=body", "omit=body", "expand=nosuch", "expand=authority"] {
                let r = raw(&host, "GET", &format!("{path}?{q}"), None, "").await;
                assert_eq!((r.status, r.code().as_str()), (400, "invalid-parameter"), "{path}?{q}");
            }
        }
    })
    .await;
}

/// #747: `is-type` takes a `TypeRef`, and the path-prefix reading holds only within its authority.
#[tokio::test]
async fn is_type_takes_a_type_ref_and_stays_within_its_authority() {
    with_raw(|host| async move {
        for (id, rep) in [
            ("a1", r#"{"type":"issue","authority":{"id":"defs/a"},"body":{}}"#),
            ("a2", r#"{"type":"issue/bug","authority":{"id":"defs/a"},"body":{}}"#),
            ("b1", r#"{"type":"issue/bug","authority":{"id":"defs/b"},"body":{}}"#),
            ("c1", r#"{"type":"issue/bug","body":{}}"#),
        ] {
            assert_eq!(create_proposing(&host, id, rep).await.status, 201);
        }
        let matching = |filter: serde_json::Value| {
            let host = host.clone();
            async move {
                let q = bdp_protocol::http::pct_encode(&filter.to_string());
                let r = raw(&host, "GET", &format!("/-/enumerate?where={q}"), None, "").await;
                assert_eq!(r.status, 200, "{:?}", r.json());
                r.json()["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|i| i["id"]["id"].as_str().unwrap().to_string())
                    .collect::<Vec<_>>()
            }
        };
        let is_type = |t: serde_json::Value, m: &str| serde_json::json!([{"kind":"is-type","type":t,"match":m}]);

        // The bytes a deployed client sends, verbatim.
        let wire = r#"[{"kind":"is-type","type":{"type":"issue"},"match":"is-a"}]"#;
        let q = bdp_protocol::http::pct_encode(wire);
        let r = raw(&host, "GET", &format!("/-/enumerate?where={q}"), None, "").await;
        assert_eq!(r.status, 200, "{:?}", r.json());
        assert_eq!(r.json()["items"].as_array().unwrap().len(), 4);

        // No authority: the path, under any.
        assert_eq!(matching(is_type(serde_json::json!({"type":"issue"}), "is-a")).await, ["a1", "a2", "b1", "c1"]);
        let a = serde_json::json!({"authority":{"id":"defs/a"},"type":"issue"});
        assert_eq!(matching(is_type(a.clone(), "is-a")).await, ["a1", "a2"]);
        assert_eq!(matching(is_type(a.clone(), "exact")).await, ["a1"]);

        // The authority exactly as a read serves it, with this scope's URL.
        let served = raw(&host, "GET", "/a1", None, "").await.json()["authority"].clone();
        assert!(served["scope"].as_str().is_some_and(|s| s.contains("://")), "{served}");
        let t = serde_json::json!({"authority":served,"type":"issue"});
        assert_eq!(matching(is_type(t.clone(), "is-a")).await, ["a1", "a2"]);
        let not = serde_json::json!([{"kind":"not","condition":{"kind":"is-type","type":t}}]);
        assert_eq!(matching(not).await, ["b1", "c1"]);

        // The same grammar guards a write.
        for (id, status) in [("a2", 200), ("b1", 412)] {
            let q = bdp_protocol::http::pct_encode(&is_type(t.clone(), "is-a").to_string());
            let r = raw(&host, "PUT", &format!("/{id}?precondition={q}"), Some("application/json"),
                r#"{"type":"issue/bug","authority":{"id":"defs/a"},"body":{"n":1}}"#).await;
            assert_eq!(r.status, status, "{id}: {:?}", r.json());
        }

        // Hard cutover.
        for old in [
            r#"[{"kind":"isType","type":"issue","exact":false}]"#,
            r#"[{"kind":"is-type","type":"issue"}]"#,
            r#"[{"kind":"is-type","type":{"type":"issue"},"exact":true}]"#,
            r#"[{"kind":"containsAny","field":["body","l"],"values":[1]}]"#,
        ] {
            let q = bdp_protocol::http::pct_encode(old);
            let r = raw(&host, "GET", &format!("/-/enumerate?where={q}"), None, "").await;
            assert_eq!((r.status, r.code().as_str()), (400, "invalid-parameter"), "{old}");
        }
        let caps = raw(&host, "GET", "/sys/capabilities", None, "").await.json();
        let kinds = advertisement(&caps)["core"]["enumerate"]["conditions"].as_array().unwrap().clone();
        assert!(kinds.contains(&"is-type".into()), "{kinds:?}");
        assert!(!kinds.contains(&"isType".into()), "{kinds:?}");
    })
    .await;
}

/// `eq`, `ne` and `in` compare by JSON value: a number is never its string.
#[tokio::test]
async fn equality_is_by_json_value_not_by_text() {
    with_raw(|host| async move {
        for (id, rep) in [
            ("num", r#"{"type":"t","body":{"v":1,"o":{"a":1,"b":[2]}}}"#),
            ("str", r#"{"type":"t","body":{"v":"1"}}"#),
            ("flag", r#"{"type":"t","body":{"v":true}}"#),
            ("word", r#"{"type":"t","body":{"v":"true"}}"#),
            ("none", r#"{"type":"t","body":{}}"#),
        ] {
            assert_eq!(create_proposing(&host, id, rep).await.status, 201);
        }
        for (cond, ids) in [
            (r#""field":["body","v"],"op":"eq","value":1"#, vec!["num"]),
            (r#""field":["body","v"],"op":"eq","value":1.0"#, vec!["num"]),
            (r#""field":["body","v"],"op":"eq","value":"1""#, vec!["str"]),
            (r#""field":["body","v"],"op":"eq","value":true"#, vec!["flag"]),
            (r#""field":["body","v"],"op":"ne","value":1"#, vec!["flag", "str", "word"]),
            (r#""field":["body","v"],"op":"in","value":[1,"true"]"#, vec!["num", "word"]),
            (r#""field":["body","v"],"op":"in","value":[]"#, vec![]),
            // Deep equality, member order aside.
            (r#""field":["body","o"],"op":"eq","value":{"b":[2.0],"a":1}"#, vec!["num"]),
            // An absent envelope member matches nothing, `ne` included.
            (r#""field":["authority"],"op":"ne","value":1"#, vec![]),
            (r#""field":["retired"],"op":"ne","value":true"#, vec![]),
        ] {
            let q = bdp_protocol::http::pct_encode(&format!(r#"[{{"kind":"compare",{cond}}}]"#));
            let r = raw(&host, "GET", &format!("/-/enumerate?where={q}"), None, "").await;
            assert_eq!(r.status, 200, "{cond}: {:?}", r.json());
            let mut got: Vec<String> = r.json()["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| i["id"]["id"].as_str().unwrap().to_string())
                .collect();
            got.sort();
            assert_eq!(got, ids, "{cond}");
        }
        let q = bdp_protocol::http::pct_encode(r#"[{"kind":"compare","field":["body","v"],"op":"in","value":1}]"#);
        let r = raw(&host, "GET", &format!("/-/enumerate?where={q}"), None, "").await;
        assert_eq!((r.status, r.code().as_str()), (400, "invalid-parameter"));
    })
    .await;
}

/// A member holding `null` is present; only `missing` matches an absent one.
#[tokio::test]
async fn a_null_member_is_present() {
    with_raw(|host| async move {
        for (id, rep) in [
            ("nil", r#"{"type":"t","body":{"v":null}}"#),
            ("empty", r#"{"type":"t","body":{"v":""}}"#),
            ("word", r#"{"type":"t","body":{"v":"x"}}"#),
            ("none", r#"{"type":"t","body":{}}"#),
        ] {
            assert_eq!(create_proposing(&host, id, rep).await.status, 201);
        }
        let v = r#""field":["body","v"]"#;
        for (cond, ids) in [
            (format!(r#""kind":"has",{v}"#), vec!["empty", "nil", "word"]),
            (format!(r#""kind":"missing",{v}"#), vec!["none"]),
            (format!(r#""kind":"compare",{v},"op":"eq","value":null"#), vec!["nil"]),
            (format!(r#""kind":"compare",{v},"op":"ne","value":"x""#), vec!["empty", "nil"]),
            // These resources have no authority at all.
            (r#""kind":"has","field":["authority"]"#.to_string(), vec![]),
            (r#""kind":"missing","field":["authority"]"#.to_string(), vec!["empty", "nil", "none", "word"]),
        ] {
            let q = bdp_protocol::http::pct_encode(&format!("[{{{cond}}}]"));
            let r = raw(&host, "GET", &format!("/-/enumerate?where={q}"), None, "").await;
            assert_eq!(r.status, 200, "{cond}: {:?}", r.json());
            let mut got: Vec<String> = r.json()["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| i["id"]["id"].as_str().unwrap().to_string())
                .collect();
            got.sort();
            assert_eq!(got, ids, "{cond}");
        }
        // The same table governs a precondition.
        for (id, status) in [("none", 412), ("nil", 200)] {
            let q = bdp_protocol::http::pct_encode(&format!(r#"[{{"kind":"has",{v}}}]"#));
            let r = raw(&host, "PUT", &format!("/{id}?precondition={q}"), Some("application/json"),
                r#"{"type":"t","body":{"v":1}}"#).await;
            assert_eq!(r.status, status, "{id}: {:?}", r.json());
        }
    })
    .await;
}

/// A live record over a retired id is that record's conflict: no 410, no revival, and the records
/// after it still load.
#[tokio::test]
async fn importing_over_a_retired_id_conflicts_that_record_and_loads_the_rest() {
    with_raw(|host| async move {
        for id in ["r1", "r2", "r3"] {
            assert_eq!(create_proposing(&host, id, r#"{"type":"issue","body":{"v":"saved"}}"#).await.status, 201);
        }
        let export = String::from_utf8(raw(&host, "GET", "/-/export", None, "").await.body).unwrap();
        assert_eq!(raw(&host, "DELETE", "/r2", None, "").await.status, 200);
        let r = raw(&host, "PUT", "/r3", Some("application/json"), r#"{"type":"issue","body":{"v":"later"}}"#).await;
        assert_eq!(r.status, 200);

        for query in ["", "?dryRun=true", "?dedup=true"] {
            let r = raw(&host, "POST", &format!("/-/import{query}"), Some("application/jsonl"), &export).await;
            assert_eq!(r.status, 200, "{query}: {:?}", r.json());
            let ack = r.json();
            assert_eq!(ack["acceptedThrough"], 3, "{ack}");
            assert_eq!(ack["complete"], true, "{ack}");
            assert_eq!(ack["results"][1]["kind"], "conflicted", "{query}: {ack}");
            assert_eq!(ack["results"][1]["ordinal"], 2);
            assert_eq!(ack["results"][1]["id"]["id"], "r2");
            assert_eq!(ack["tallies"]["conflicts"].as_array().unwrap().len(), 1, "{ack}");
        }
        assert_eq!(raw(&host, "GET", "/r2", None, "").await.status, 410, "import never revives");
        // The record after the conflicted one was applied by the first import.
        assert_eq!(raw(&host, "GET", "/r3", None, "").await.json()["body"]["v"], "saved");
    })
    .await;
}

/// `/sys/capabilities`, unwrapped to the ADVERTISEMENT BODY — and the envelope asserted on the way.
///
/// The route is a `get`, so its 200 is a `Resource` and the two advertisement levels (`core`,
/// `scope`) sit under `body`, not at the root. Every caps assertion in this file used to index the
/// ROOT, which is how six tests came to pin a bare `{core, scope}` the spec never described: the
/// server emitted it, this crate's client parsed it, and these tests asserted it — three places
/// agreeing because one person wrote all three. A foreign server was the first disagreement.
///
/// One helper, so the envelope is unwrapped in exactly one place, and so every existing caps test
/// now also checks the `id`/`type` wrapper for free rather than ignoring it.
fn advertisement(caps: &Value) -> &Value {
    assert_eq!(
        caps["type"], "capabilities",
        "the discovery resource names its type: {caps}"
    );
    assert_eq!(caps["id"]["id"], "sys/capabilities", "and its id: {caps}");
    caps.get("body")
        .expect("the advertisement rides in `body` — this route is a `get`, which returns a rep")
}

#[tokio::test]
async fn the_capabilities_document_advertises_only_what_the_binding_routes() {
    with_raw(|host| async move {
        let r = raw(&host, "GET", "/sys/capabilities", None, "").await;
        assert_eq!(r.status, 200);
        let doc: Value = serde_json::from_slice(&r.body).unwrap();
        // `core` IS A RECORD keyed by primitive (rc2 `CoreCapabilities`), not an array of
        // singletons. The keys are read directly now instead of scanning one-key objects — which
        // is the whole gain: `core.put.ifRevision` is addressable.
        let keys: Vec<String> = advertisement(&doc)["core"]
            .as_object()
            .expect("core is a record keyed by primitive")
            .keys()
            .cloned()
            .collect();

        // THE DOCUMENT MUST SAY WHAT THE BINDING ROUTES. This test was written when the server
        // advertised `export` and `import` while refusing both — an asymmetry the conformance
        // suite could not see, because its only protocol client filtered the same ops out on its
        // own side, so a server over-promising and a client under-advertising cancelled to a green
        // probe. Both are routed now; what the test still pins is that nothing non-core creeps in.
        assert!(keys.iter().any(|k| k == "export"), "export is routed, so it is advertised: {keys:?}");
        // `import` JOINED the advertisement when its route was bound. It was the example this test
        // was written around — the asymmetry where the server promised a primitive the binding
        // refused — so its moving here is the asymmetry closing, not the test weakening.
        assert!(keys.iter().any(|k| k == "import"), "import is routed now, so it is advertised: {keys:?}");
        assert!(!keys.iter().any(|k| k == "apply"), "apply is not a 0.2.3 primitive: {keys:?}");
        assert!(!keys.iter().any(|k| k == "resolve"), "resolve is not a 0.2.3 primitive: {keys:?}");
    })
    .await;
}


// ---- revisions: one resource's history ------------------------------------------

#[tokio::test]
async fn revisions_crosses_the_wire_oldest_first() {
    with_remote(|remote| async move {
        remote.create(Some(p::RequestedId::Exact(p::Id(Arc::from("h1")))), body("issue", r#"{"n":1}"#)).await.unwrap();
        remote.put(rid("h1"), body("issue", r#"{"n":2}"#), p::Guards::default()).await.unwrap();
        remote.put(rid("h1"), body("issue", r#"{"n":3}"#), p::Guards::default()).await.unwrap();

        let out = remote.revisions(&rid("h1"), None, p::Page::default()).await.unwrap();
        assert!(!out.not_implemented, "revisions must be served now that the route is bound");
        let hist = out.value.expect("a history");
        assert_eq!(hist.len(), 3, "three writes, three revisions");

        // OLDEST-FIRST, asserted on the BODIES rather than on the count. A history returned in the
        // wrong order has the right length, so a length check passes on exactly the bug that
        // matters to a caller walking a chain.
        let ns: Vec<Value> = hist.iter().map(|r| props(r)["n"].clone()).collect();
        assert_eq!(ns, vec![Value::from(1), Value::from(2), Value::from(3)], "oldest-first");

        // Every revision is distinctly identified — a chain whose entries share a rev is not a
        // chain, and this is the field a caller pins against.
        let revs: Vec<String> =
            hist.iter().filter_map(|r| r.id.rev.as_ref().map(|v| v.0.to_string())).collect();
        assert_eq!(revs.len(), 3, "each revision carries its own rev");
        let mut uniq = revs.clone();
        uniq.sort();
        uniq.dedup();
        assert_eq!(uniq.len(), 3, "revs must be distinct: {revs:?}");
    })
    .await;
}

#[tokio::test]
async fn revisions_pages_and_separates_absent_from_empty() {
    with_remote(|remote| async move {
        remote.create(Some(p::RequestedId::Exact(p::Id(Arc::from("h2")))), body("issue", r#"{"n":1}"#)).await.unwrap();
        remote.put(rid("h2"), body("issue", r#"{"n":2}"#), p::Guards::default()).await.unwrap();

        let page = p::Page { after: None, from: None, limit: Some(1) };
        let first = remote.revisions(&rid("h2"), None, page).await.unwrap().value.unwrap();
        assert_eq!(first.len(), 1, "limit is honored across the wire");
        assert_eq!(props(&first[0])["n"], Value::from(1), "and it is the OLDEST, not the newest");

        // A NEVER-EXISTING id is NotFound, which is the distinction an empty-vec answer would
        // erase — and it has to survive the wire, where a 404 and a 200-with-[] look nothing alike
        // to a client but are one line apart in a backend.
        match remote.revisions(&rid("no-such-id"), None, p::Page::default()).await {
            Err(p::BdpError::NotFound(_)) => {}
            other => panic!("expected NotFound for an id that never existed; got {other:?}"),
        }
    })
    .await;
}

/// `GET /-/enumerate?select=` IS REFUSED ON THE WIRE, and this test exists because measuring the grid
/// showed nothing covered it.
///
/// THREE GUARDS SIT ON THIS ONE RULE, on three different inputs, and each is reachable alone:
///   1. this route guard, which reads `?select=` off the request line — no in-process caller can
///      produce that, and the grid never sends it, because `RemoteScope::list` does not serialize
///      a selector. Covered by THIS test and by nothing else.
///   2. `RemoteScope::list`'s local refusal, which covers the six `protocol`/`mixed` grid
///      subjects. Measured: removing it reddens exactly those six and leaves the three `direct`
///      ones green.
///   3. `BdpScope::list`'s `reject_unsupported_selector`, which covers the three `direct`
///      subjects. Measured: removing it reddens exactly those three and leaves the six others
///      green.
///
/// Complementary, not redundant — the two grid runs partition the nine subjects 3 + 6 with no
/// overlap, so neither guard is passing on the other's work. That is the test a pair of guards has
/// to survive before both are worth keeping, and it is the test the `base`/`under` double-trim in
/// `RequestedId` failed earlier today.
#[tokio::test]
async fn the_list_route_refuses_a_selector_on_the_wire() {
    with_raw(|host| async move {
        let r = create_proposing(&host, "lsel-1", r#"{"type":"issue","body":{}}"#).await;
        assert_eq!(r.status, 201);

        // THE CONTROL FIRST. Without it "400" is satisfied by a route that is simply broken, and
        // the refusal below would read as a guard while proving nothing about `select`.
        let ok = raw(&host, "GET", "/-/enumerate", None, "").await;
        assert_eq!(ok.status, 200, "list answers without a selector: {:?}", ok.json());

        let r = raw(&host, "GET", "/-/enumerate?select=/body", None, "").await;
        assert_eq!(r.status, 400, "an unadvertised selector is refused: {:?}", r.json());
        assert_eq!(r.code(), "invalid-parameter", "list declares [400] only: {:?}", r.json());
        assert!(
            r.json().get("detail").and_then(Value::as_str).unwrap_or_default().contains("no selector on `enumerate`"),
            "the refusal names the flag the caller should read: {:?}", r.json()
        );

        // AND THE ADVERTISEMENT AGREES WITH THE BEHAVIOUR. A refusal is only correct here because
        // the scope advertises `false`; if this flag ever reads `true` the refusal becomes the
        // defect, which is why the guard reads the advertisement rather than restating it.
        let doc: Value = serde_json::from_slice(&raw(&host, "GET", "/sys/capabilities", None, "").await.body).unwrap();
        let a = advertisement(&doc);
        assert_eq!(
            a["core"]["enumerate"]["selector"], Value::Bool(false),
            "this test asserts a refusal, which is right only while the flag is false: {:#}", a["core"]["enumerate"]
        );
    })
    .await;
}

#[tokio::test]
async fn the_revisions_route_refuses_a_selector_and_advertises_itself() {
    with_raw(|host| async move {
        let r = create_proposing(&host, "h3", r#"{"type":"issue","body":{}}"#).await;
        assert_eq!(r.status, 201);

        let r = raw(&host, "GET", "/h3/-/revisions", None, "").await;
        assert_eq!(r.status, 200, "{:?}", r.json());
        let arr: Value = serde_json::from_slice(&r.body).unwrap();
        // A `Page`, NOT a bare array — rc2's return-unified rule (which predates rc2 and which
        // this asserted the opposite of until the line was pointed out). A bare array was
        // conformant with neither `page` nor `jsonl`, so it was never right.
        assert!(arr["items"].is_array(), "revisions returns a Page window: {arr}");
        // The whole history fits in one page, so there is nothing to continue: no channel and no
        // cursor. `head` is a live source's member and a finite read omits it.
        for absent in ["cursor", "channel", "head"] {
            assert!(arr.get(absent).is_none(), "`{absent}` is absent when every value fits: {arr}");
        }

        // A selector is a refusal the caller fixes, not an absent primitive.
        let r = raw(&host, "GET", "/h3/-/revisions?select=/body", None, "").await;
        assert_eq!(r.status, 400);
        assert_eq!(r.code(), "invalid-parameter", "revisions declares [400,404] and never 422");

        // ADVERTISED, because inmem is versioned. The whole point of the capability family is that
        // a client reads this once rather than probing the route.
        let doc: Value = serde_json::from_slice(&raw(&host, "GET", "/sys/capabilities", None, "").await.body).unwrap();
        // Addressable by key now that `core` is a record: presence of the field IS the
        // advertisement, which is rc2's own wording ("a primitive is supported iff its field is
        // present").
        let a = advertisement(&doc);
        assert!(
            a["core"].get("revisions").is_some(),
            "a versioned scope advertises revisions: {:#}", a["core"]
        );
    })
    .await;
}

#[tokio::test]
async fn a_revisions_page_can_actually_be_resumed() {
    with_remote(|remote| async move {
        remote.create(Some(p::RequestedId::Exact(p::Id(Arc::from("r1")))), body("issue", r#"{"n":1}"#)).await.unwrap();
        remote.put(rid("r1"), body("issue", r#"{"n":2}"#), p::Guards::default()).await.unwrap();
        remote.put(rid("r1"), body("issue", r#"{"n":3}"#), p::Guards::default()).await.unwrap();

        // THIS IS THE TEST THAT WAS MISSING, and its absence is why bdp-rs#4 shipped. The earlier
        // paging test asserted that a limit returns one row — which it did — and never asked
        // whether a caller could request the NEXT one. The cursor came back `None` on all nine
        // subjects and every assertion still passed, because nothing walked the pages.
        //
        // `revisions` is snapshot-style, so this envelope cursor is the ONLY resumption mechanism:
        // `Resource` carries no ordinal by design, so a client cannot derive one from the payload.
        // Unresumable here means unresumable, full stop.
        let mut seen = Vec::new();
        let mut page = p::Page { after: None, from: None, limit: Some(1) };
        for step in 0..3 {
            let res = remote.revisions(&rid("r1"), None, page.clone()).await.unwrap();
            let batch = res.value.expect("a page");
            assert_eq!(batch.len(), 1, "step {step}: one row per page");
            seen.push(props(&batch[0])["n"].clone());

            // `head` must be false while rows remain and true on the last page — a caller loops on
            // it, so a wrong value either stops early or spins.
            assert_eq!(
                res.protocol.head,
                Some(step == 2),
                "step {step}: head must mark only the final page"
            );
            // A finite channel's last page carries no cursor; every earlier one must.
            match res.protocol.cursor.clone() {
                Some(c) => page = p::Page { after: Some(c), from: None, limit: Some(1) },
                None => assert_eq!(step, 2, "step {step}: no cursor, so the read cannot be resumed"),
            }
        }

        // Walking the pages yields the whole history, in order, with nothing repeated or dropped —
        // which is the property a cursor exists for and the one a single-page test cannot see.
        assert_eq!(
            seen,
            vec![Value::from(1), Value::from(2), Value::from(3)],
            "three single-row pages must reconstruct the history exactly"
        );
    })
    .await;
}


// ---- import: the rc1 acknowledgement over the wire -------------------------------

#[tokio::test]
async fn import_crosses_the_wire_and_acks_each_record() {
    with_remote(|remote| async move {
        let src = InMemScope::new("src");
        src.create(Some(p::RequestedId::Exact(p::Id(Arc::from("i1")))), body("issue", r#"{"n":1}"#)).await.unwrap();
        src.create(Some(p::RequestedId::Exact(p::Id(Arc::from("i2")))), body("issue", r#"{"n":2}"#)).await.unwrap();
        let stream = src
            .export(&p::Filter::default(), None, false, p::Page::default())
            .await
            .unwrap()
            .value
            .unwrap();

        let res = remote.import(&stream, p::ImportStrategy::default()).await.unwrap();
        assert!(!res.not_implemented, "import must be served now that the route is bound");
        let ack = res.value.expect("an ack");

        // THE ACK IS THE POINT, not the 200. `accepted_through` is what a resuming importer reads,
        // `complete` says the terminator was consumed, and `results` carries one fate per offered
        // record in stream order — none of which a status check can see.
        assert_eq!(ack.accepted_through, p::Ordinal(2));
        assert!(ack.complete, "one-shot import acks already complete");
        assert_eq!(ack.credit, 0);
        assert_eq!(ack.tallies.imported, 2);
        assert_eq!(
            ack.results,
            vec![
                p::ImportResult::Accepted { ordinal: p::Ordinal(1) },
                p::ImportResult::Accepted { ordinal: p::Ordinal(2) },
            ]
        );

        // And the resources actually arrived — an ack claiming two imports over a store that wrote
        // nothing is the failure the ack alone cannot reveal.
        let ids = remote.list(&p::Filter::default(), None, p::Page::default()).await.unwrap().value.unwrap();
        assert_eq!(ids.len(), 2, "both resources landed: {ids:?}");
    })
    .await;
}

#[tokio::test]
async fn a_dry_run_import_writes_nothing_and_still_acks() {
    with_remote(|remote| async move {
        let src = InMemScope::new("src");
        src.create(Some(p::RequestedId::Exact(p::Id(Arc::from("d1")))), body("issue", r#"{"n":1}"#)).await.unwrap();
        let stream = src
            .export(&p::Filter::default(), None, false, p::Page::default())
            .await
            .unwrap()
            .value
            .unwrap();

        let strategy = p::ImportStrategy { dry_run: true, ..Default::default() };
        let ack = remote.import(&stream, strategy).await.unwrap().value.expect("an ack");
        assert_eq!(ack.tallies.imported, 1, "the tally reports what WOULD have been written");
        assert!(ack.complete);

        // Nothing written is the whole contract of a dry run, and the tally cannot attest to it —
        // the ack looks identical to a real import's.
        let ids = remote.list(&p::Filter::default(), None, p::Page::default()).await.unwrap().value.unwrap();
        assert!(ids.is_empty(), "dryRun must write nothing, found {ids:?}");
    })
    .await;
}

#[tokio::test]
async fn the_import_route_guards_its_strategy_and_its_media_type() {
    with_raw(|host| async move {
        let stream = "{\"kind\":\"export-end\",\"count\":0}\n";

        // An empty-but-terminated stream is a legal import.
        let r = raw(&host, "POST", "/-/import", Some("application/jsonl"), stream).await;
        assert_eq!(r.status, 200, "{:?}", r.json());

        // rc2 FIXES `application/jsonl` on import's request, so an absent type is refused too.
        // This asserted the opposite under rc1, which stated nothing for import and where
        // requiring it would have been inventing a rule. The leniency expired with the spec.
        let r = raw(&host, "POST", "/-/import", Some("application/json"), stream).await;
        assert_eq!((r.status, r.code().as_str()), (415, "unsupported-media-type"));
        let r = raw(&host, "POST", "/-/import", None, stream).await;
        assert_eq!((r.status, r.code().as_str()), (415, "unsupported-media-type"));

        // STRICT STRATEGY FLAGS. `dryRun=yes` read as false would WRITE a bulk load the caller
        // asked to have validated and discarded — the worst outcome this route can produce.
        assert_eq!(raw(&host, "POST", "/-/import?dryRun=yes", Some("application/jsonl"), stream).await.status, 400);
        assert_eq!(raw(&host, "POST", "/-/import?dryRun=true", Some("application/jsonl"), stream).await.status, 200);

        // `idRoot` is declined rather than guessed: rc1 does not fix the join semantics. 400, not
        // 422: the caller drops `idRoot`, and no smaller stream succeeds (ea2495c6 + ae703386).
        assert_eq!(raw(&host, "POST", "/-/import?idRoot=team-a", Some("application/jsonl"), stream).await.status, 400);

        // A stream with no terminator is refused — the reader's obligation, over the wire — and
        // with 400, NOT 422. I expected 422 and was wrong: rc1's `ExportEnd` says outright that "a
        // reader that takes a whole export lacking it refuses it (`400`)", and this binding
        // reserves 422 for `limit-exceeded` (an advertised bound exceeded). A truncated stream is
        // malformed, not over-bound. The implementation was right and the expectation was not.
        let cut = "{\"id\":{\"scope\":\"bdp\",\"id\":\"x\"},\"type\":\"issue\",\"body\":{}}\n";
        let r = raw(&host, "POST", "/-/import", Some("application/jsonl"), cut).await;
        assert_eq!(r.status, 400, "{:?}", r.json());
        assert_eq!(r.code(), "malformed-request");
    })
    .await;
}

#[tokio::test]
async fn a_selector_is_refused_on_every_read_that_advertises_none() {
    with_raw(|host| async move {
        let r = create_proposing(&host, "s1", r#"{"type":"issue","body":{}}"#).await;
        assert_eq!(r.status, 201);

        // All three reads that advertise `selector: false` answer the SAME way. They did not
        // before: `export` and `revisions` refused while `/sys/changes` silently dropped the
        // parameter, so a caller's projection vanished without an error. One table, so the next
        // read added here has an obvious precedent to match.
        for target in ["/-/export?select=/body", "/s1/-/revisions?select=/body", "/sys/changes/-/pull?select=/body"] {
            let r = raw(&host, "GET", target, None, "").await;
            assert_eq!(r.status, 400, "{target} must refuse a selector: {:?}", r.json());
            assert_eq!(r.code(), "invalid-parameter", "{target}");

            // THE BODY'S `status` MEMBER MUST EQUAL THE HTTP STATUS LINE, which is normative
            // (ruled 2026-11-28; RFC 9457 makes the body's copy advisory and SHOULD-match). The
            // two were set in separate statements until `problem()` took ownership of the copy, and
            // moving `validation-failed` to 400 updated only one of them -- the binding served
            // HTTP 409 with a body reading `"status":400`. Nothing asserted the pair, so the
            // structural fix would have been removable in silence; this is what makes it stick.
            assert_eq!(
                r.json()["status"].as_u64().map(|n| n as u16),
                Some(r.status),
                "{target}: the Problem body's `status` must equal the HTTP status line; body {:?}",
                r.json()
            );
        }

        // And each still works WITHOUT one — a guard that refused everything would satisfy the
        // loop above while breaking the route.
        for target in ["/-/export", "/s1/-/revisions", "/sys/changes/-/pull"] {
            assert_eq!(raw(&host, "GET", target, None, "").await.status, 200, "{target}");
        }
    })
    .await;
}

// ---- rc2: the tombstone is a real, pinnable revision ----------------------------

#[tokio::test]
async fn a_tombstone_crosses_the_wire_and_stays_pinnable() {
    with_remote(|remote| async move {
        remote.create(Some(p::RequestedId::Exact(p::Id(Arc::from("t9")))), body("issue", r#"{"n":1}"#)).await.unwrap();
        remote.put(rid("t9"), body("issue", r#"{"n":2}"#), p::Guards::default()).await.unwrap();
        let tomb_rev = remote.delete(rid("t9"), p::Guards::default()).await.unwrap();
        let tomb_rev = tomb_rev.protocol.rev.or_else(|| tomb_rev.value.and_then(|r| r.rev))
            .expect("delete returns the tombstone rev");

        // IT IS PART OF THE HISTORY (rc2 `rep`), which this suite asserted the opposite of until
        // the spec settled: two writes plus the retirement.
        let hist = remote.revisions(&rid("t9"), None, p::Page::default()).await.unwrap().value.unwrap();
        assert_eq!(hist.len(), 3, "two writes plus the tombstone");
        let tomb = hist.last().unwrap();
        assert_eq!(tomb.retired, Some(true), "`retired` survives the wire");
        assert_eq!(&*tomb.body.0, b"null", "and so does the null body");
        assert!(hist[..2].iter().all(|r| r.retired.is_none()), "live revisions carry no `retired`");

        // PINNED READ REACHES IT; unpinned still faults 410. That pair is the whole of "retirement
        // is observable, not merely an error" — before rc2 the 410 named a revision that could not
        // then be read by any means.
        let pinned = p::ResourceId { scope: p::Scope::This, id: p::Id(Arc::from("t9")), rev: Some(tomb_rev.clone()) };
        let got = remote.get(&pinned, None).await.expect("a pinned tombstone read succeeds").value.unwrap();
        assert_eq!(got.retired, Some(true));
        assert_eq!(&*got.body.0, b"null");
        match remote.get(&rid("t9"), None).await {
            Err(p::BdpError::Erased { at, .. }) => assert_eq!(at, tomb_rev, "the 410 names the readable revision"),
            other => panic!("an unpinned read of a retired resource must fault 410; got {other:?}"),
        }
    })
    .await;
}

#[tokio::test]
async fn retired_is_service_managed_on_the_wire() {
    with_raw(|host| async move {
        // REFUSED ON CREATE. `create`'s input is closed (rc2), and `retired` is service-managed —
        // minted only by `delete` — so a client cannot forge a tombstone at birth.
        let r = create_proposing(&host, "sm1",
                    r#"{"type":"issue","body":{},"retired":true}"#).await;
        assert_eq!(r.status, 400, "create must refuse a forged `retired`: {:?}", r.json());

        let r = create_proposing(&host, "sm1", r#"{"type":"issue","body":{}}"#).await;
        assert_eq!(r.status, 201);

        // AND READ-ONLY TO PATCH. `/retired` joins `/id`, `/provenance`, `/createdAt` in rc2's
        // refused envelope paths — satisfied here by the applier's ALLOWLIST of patchable roots,
        // so rc2 adding a member to its denylist needed no change on this side. A write can
        // neither forge nor clear a tombstone.
        // EXACT, AND OVER THE WHOLE SET. This asserted `r.status >= 400` on `/retired` alone —
        // a dead floor of the kind a peer swept for: true at 400, at 409, and at a 500 from a
        // backend crash, so it could not tell "correctly refused" from "blew up", which is the one
        // distinction the test exists to make. Measured: all four refused paths answer
        // 400 `malformed-request`.
        //
        // And the rule is about the SET, so testing one member is how you miss the day the
        // allowlist changes — `/id`, `/provenance` and `/createdAt` are named in the same rc2 rule
        // and were untested. A floor over one member of a set is two omissions wearing one
        // assertion.
        for path in ["/retired", "/id", "/provenance", "/createdAt"] {
            let r = raw(&host, "PATCH", "/sm1", Some("application/json-patch+json"),
                        &format!(r#"[{{"op":"replace","path":"{path}","value":true}}]"#)).await;
            assert_eq!(
                (r.status, r.code().as_str()),
                (400, "malformed-request"),
                "patching the read-only {path} must be refused exactly, not merely fault: {:?}",
                r.json()
            );
        }

        // BUT `put` IGNORES IT rather than refusing — rc2 gives the two ops different answers,
        // so a client round-tripping a representation it read is not punished for a field it does
        // not control, while it still cannot forge a tombstone at birth.
        let r = raw(&host, "PUT", "/sm1", Some("application/json"),
                    r#"{"type":"issue","body":{"n":1},"retired":true}"#).await;
        assert_eq!(r.status, 200, "put must IGNORE `retired`, not refuse it: {:?}", r.json());
        let v: Value = serde_json::from_slice(&raw(&host, "GET", "/sm1", None, "").await.body).unwrap();
        assert!(v.get("retired").is_none(), "and the write must not have set it: {v}");

        // A live resource reports no `retired` key at all, rather than `false` — which is what
        // `retired?: bool` means and what distinguishes "not retired" from "not reported".
        let r = raw(&host, "GET", "/sm1", None, "").await;
        assert_eq!(r.status, 200);
        let v: Value = serde_json::from_slice(&r.body).unwrap();
        assert!(v.get("retired").is_none(), "a live revision omits `retired`: {v}");
    })
    .await;
}

#[tokio::test]
async fn export_rejects_an_ordinal_resume_at_every_transport() {
    with_raw(|host| async move {
        let r = create_proposing(&host, "x1", r#"{"type":"issue","body":{}}"#).await;
        assert_eq!(r.status, 201);

        // rc2 (`a61a499e`) rejects `from` on export: a snapshot resumes by cut `Cursor`, and an
        // ordinal would resume against a position in a different ordering from the one the cut
        // fixed. `after` and `limit` are still honored.
        assert_eq!(raw(&host, "GET", "/-/export?from=1", None, "").await.status, 400);
        assert_eq!(raw(&host, "GET", "/-/export?limit=1", None, "").await.status, 200);
        assert_eq!(raw(&host, "GET", "/-/export", None, "").await.status, 200);

        // GUARDED AT THE TRAIT, not at the route, so the code is the same whichever transport
        // asks — the bdp-rs#5 defect was a guard that lived only in the binding, and this is the
        // first chance to not repeat it rather than the second chance to fix it.
        let r = raw(&host, "GET", "/-/export?from=1", None, "").await;
        // `invalid-parameter` since #470 (2026-11-28), which made `from` pull-only across
        // every snapshot read: "`from` ... applies ONLY to a changefeed (`pull`) ... a SNAPSHOT read
        // (`list` / `revisions` / `export` / stdlib `query`) ... REJECTS `from` with `400`
        // (`invalid-parameter`)". The refusal itself is older than the ruling — export alone already
        // refused — and it refused as `malformed-request`, which is the wrong code for a parameter
        // that is simply not valid for this operation.
        assert_eq!(r.code(), "invalid-parameter", "{:?}", r.json());

        // AND THE RULING REACHES THE READS THAT DID NOT REFUSE IT, which is the part export's own
        // guard concealed: `list` accepted `from` on `bdp-fs` (as an index offset) and IGNORED it
        // on inmem and postgres, so a client that passed it got a resumed page on one backend and
        // the whole set on two others, with nothing anywhere saying which it had received.
        for target in ["/-/enumerate?from=1", "/x1/-/revisions?from=1"] {
            let r = raw(&host, "GET", target, None, "").await;
            assert_eq!(r.status, 400, "{target}: {:?}", r.json());
            assert_eq!(r.code(), "invalid-parameter", "{target}: {:?}", r.json());
        }
        // ...while the changefeed, the one reader for which an ordinal IS the coordinate, still
        // takes it. A rule applied to every read would have broken `pull`, which is the whole
        // distinction #470 draws.
        assert_eq!(raw(&host, "GET", "/sys/changes/-/pull?from=1", None, "").await.status, 200);
    })
    .await;
}

#[tokio::test]
async fn a_current_state_import_of_a_tombstone_leaves_the_id_retired() {
    with_remote(|remote| async move {
        remote.create(Some(p::RequestedId::Exact(p::Id(Arc::from("k1")))), body("issue", r#"{"n":1}"#)).await.unwrap();

        // THE STREAM IS BUILT BY HAND, and the reason is the finding. A tombstone reaches an
        // importer only in a stream that carries one, and this scope's own `export` cannot produce
        // such a stream: current state excludes retired ids, and a HISTORY export is refused 422
        // (`historyRestore: false`). So the path rc2 specifies —
        //
        //   "a current-state import of a tombstone leaves the id retired"
        //
        // — is reached by a stream with ONE record per id where one of them is a tombstone. That is
        // not a history file (nothing repeats an id), so it is accepted, and rc2 contemplates it
        // explicitly. Had I only driven this from my own export I would have concluded the branch
        // was unreachable and deleted it.
        let src = InMemScope::new("src");
        src.create(Some(p::RequestedId::Exact(p::Id(Arc::from("k2")))), body("issue", r#"{"n":2}"#)).await.unwrap();
        let live = src
            .export(&p::Filter::default(), None, false, p::Page::default())
            .await
            .unwrap()
            .value
            .unwrap();
        let rep = live
            .iter()
            .find_map(|r| match r {
                p::ExportRecord::Record(res) => Some(res.clone()),
                _ => None,
            })
            .expect("a live record to base the tombstone on");
        let mut tomb = rep.clone();
        tomb.id = p::ResourceId::head(p::Scope::This, p::Id(Arc::from("k1")));
        tomb.retired = Some(true);
        tomb.body = p::RawJson(Bytes::from_static(b"null"));
        let stream = vec![
            p::ExportRecord::Record(rep),
            p::ExportRecord::Record(tomb),
            p::ExportRecord::End(p::ExportEnd { count: 2 }),
        ];

        let ack = remote
            .import(&stream, p::ImportStrategy::default())
            .await
            .expect("a one-record-per-id stream is not a history file")
            .value
            .expect("an ack");
        assert!(ack.complete);
        assert_eq!(ack.tallies.imported, 2, "the live record AND the retirement both applied");

        // k2 arrived live; k1 is RETIRED rather than overwritten with a null body. Asserting the
        // 410 rather than absence is the point: a null body written as a live revision would also
        // make `get` "work", and only the fault distinguishes minted-tombstone from
        // wrote-null-and-called-it-alive.
        assert!(remote.get(&rid("k2"), None).await.is_ok(), "the live record imported");
        match remote.get(&rid("k1"), None).await {
            Err(p::BdpError::Erased { .. }) => {}
            other => panic!("an imported tombstone must leave the id retired (410); got {other:?}"),
        }
    })
    .await;
}

#[tokio::test]
async fn a_history_stream_is_refused_422_not_501() {
    with_remote(|remote| async move {
        let src = InMemScope::new("src");
        src.create(Some(p::RequestedId::Exact(p::Id(Arc::from("h7")))), body("issue", r#"{"n":1}"#)).await.unwrap();
        src.put(rid("h7"), body("issue", r#"{"n":2}"#), p::Guards::default()).await.unwrap();
        let hist = src
            .export(&p::Filter::default(), None, true, p::Page::default())
            .await
            .unwrap()
            .value
            .unwrap();

        // 400, not 405/501: `import` IS offered, and what is unoffered is a MODE of it. 405 tells
        // a caller to stop asking this scope for import at all; 400 tells them this stream is not
        // one it accepts and current state would work. ea2495c6 moved this off 422 (D.8's
        // membership test); ae703386 chose 400 over 405 for it.
        //
        // ASSERTS THE DETAIL, NOT `param`: the Problem has no `param` member, so `wire.rs` folds
        // the name into `detail` and `client.rs` rebuilds the error with `param` EMPTY. That is
        // pre-existing and carried as a question; pinning `param` here would assert a
        // field the wire does not carry.
        match remote.import(&hist, p::ImportStrategy::default()).await {
            Err(p::BdpError::InvalidParameter { param, detail }) => {
                assert!(param.is_empty(), "the wire carries no `param` member; got {param:?}");
                assert!(detail.contains("historyRestore"), "the refusal must name the mode: {detail}");
            }
            other => panic!("expected 400 invalid-parameter; got {other:?}"),
        }
    })
    .await;
}

#[tokio::test]
async fn the_import_route_follows_rc2_on_type_and_resume() {
    with_raw(|host| async move {
        let stream = "{\"kind\":\"export-end\",\"count\":0}\n";

        // rc2 FIXES `application/jsonl` on import's request, so an absent type is now refused —
        // it was accepted under rc1, which stated nothing. The leniency expired with the spec, not
        // with a decision of mine.
        assert_eq!(raw(&host, "POST", "/-/import", Some("application/jsonl"), stream).await.status, 200);
        let r = raw(&host, "POST", "/-/import", None, stream).await;
        assert_eq!((r.status, r.code().as_str()), (415, "unsupported-media-type"));
        let r = raw(&host, "POST", "/-/import", Some("application/json"), stream).await;
        assert_eq!((r.status, r.code().as_str()), (415, "unsupported-media-type"));

        // RESUME IS REFUSED because no store here advertises `ImportCaps.window`. Accepting
        // `importId`/`fromOrdinal` would promise a session this binding does not keep — batch two
        // would be applied as batch one with ordinals restarting at 1.
        let jl = Some("application/jsonl");
        // 400, not 422: `window: None` is UNADVERTISED rather than a bound exceeded, so the
        // caller drops the param and no smaller request succeeds (ea2495c6 + ae703386).
        assert_eq!(raw(&host, "POST", "/-/import?importId=abc", jl, stream).await.status, 400);
        assert_eq!(raw(&host, "POST", "/-/import?fromOrdinal=7", jl, stream).await.status, 400);

        // BUT `fromOrdinal=1` IS THE ONE-SHOT CASE — rc2: "Omit ⇒ 1 (a fresh import)" — so a
        // caller who states the default explicitly must not be punished for it. Refusing this too
        // would reject a conformant one-shot client, which is the easy over-correction here.
        assert_eq!(raw(&host, "POST", "/-/import?fromOrdinal=1", jl, stream).await.status, 200);
    })
    .await;
}

#[tokio::test]
async fn a_list_page_can_actually_be_resumed() {
    with_remote(|remote| async move {
        for id in ["a1", "a2", "a3"] {
            remote.create(Some(p::RequestedId::Exact(p::Id(Arc::from(id)))), body("issue", r#"{}"#)).await.unwrap();
        }

        // `after` WAS SILENTLY IGNORED on list in both versioned stores — only `limit` was read,
        // so a caller resuming a walk got page one again, forever, with a 200 each time. rc2 names
        // that outright: "returning the whole set from the start … is NON-CONFORMANT". A peer's
        // ledger typed the obligation PARTIAL on exactly this evidence, which is what found it.
        //
        // The test is the LOOP, not a single page: walking to exhaustion is the only thing that
        // distinguishes a honored cursor from an ignored one, since page one looks identical
        // either way.
        // THE EXPECTATION AND THE BOUND ARE DERIVED FROM AN UNPAGED READ, not hand-picked.
        // A peer bounded the same loop at a constant and it broke when the scope held more than
        // had been seeded — `list` returns the whole scope, so a literal passes on a small suite
        // and fails as the suite grows, and the failure then reads as a binding bug. A derived
        // bound cannot drift from the thing it bounds.
        let whole: Vec<String> = remote
            .list(&p::Filter::default(), None, p::Page::default())
            .await
            .unwrap()
            .value
            .unwrap()
            .iter()
            .map(|r| r.id.id.0.to_string())
            .collect();
        // EXACT, not `>= 3`: the scope is fresh and three ids were seeded, so the floor admitted
        // a fourth that should not exist. The paging arithmetic below depends on the total being
        // three, so the floor was covered by a later assertion rather than by itself — which is
        // the weaker of the two and the kind that stops being covered when the later one moves.
        assert_eq!(whole.len(), 3, "exactly the three seeds: {whole:?}");

        let mut seen = Vec::new();
        let mut page = p::Page { after: None, from: None, limit: Some(1) };
        // Bounded so an IGNORED cursor fails with a diagnostic instead of looping forever — a
        // non-terminating test reports nothing at all.
        for step in 0..whole.len() {
            let res = remote.list(&p::Filter::default(), None, page.clone()).await.unwrap();
            let batch = res.value.expect("a page");
            assert_eq!(batch.len(), 1, "step {step}");
            seen.push(batch[0].id.id.0.to_string());
            let last = step == whole.len() - 1;
            assert_eq!(res.protocol.head, Some(last), "step {step}: head marks only the last page");
            match res.protocol.cursor.clone() {
                Some(c) => page = p::Page { after: Some(c), from: None, limit: Some(1) },
                None => {
                    assert!(last, "only the final page may omit a cursor (step {step})");
                    break;
                }
            }
        }
        assert_eq!(seen, whole, "the single-row pages reconstruct the unpaged read exactly");
    })
    .await;
}

#[tokio::test]
async fn an_unoffered_primitive_is_405_with_its_code_not_405_alone() {
    with_raw(|host| async move {
        // THE CODE DISCRIMINATES, NOT THE STATUS. D.8 gives 405 two meanings — an un-offered
        // primitive AND "pull / push on the wrong channel direction" — so a client that read 405
        // alone as "not offered" would turn a pushed-to-a-source-channel fault into "this scope
        // has no push", hiding a caller's mistake as a capability gap.
        // `push` on the changefeed (`/sys/changes/-/push`) carries this check: `call` can no longer, since the
        // binding offers it everywhere via `/sys/packages/stdlib/reflect` (gastownhall/bdp#687).
        let r = raw(&host, "POST", "/sys/changes/-/push", Some("application/json"), "{}").await;
        assert_eq!(r.status, 405);
        assert_eq!(r.code(), "capability-not-supported");
        let v: Value = r.json();
        assert_eq!(
            v["type"], Value::from("tag:bdp.dev,2026:problem/capability-not-supported"),
            "the stable problem-type URI travels with it: {v}"
        );
    })
    .await;
}

/// THE PRODUCING CONDITION FOR `patch`/409, over the wire rather than through the trait.
///
/// gastownhall/bdp#453 proposes undeclaring 409 from `patch` and `delete` because `ifAbsent` is
/// the only 409 guard and `ifAbsent` is `put`-only. That holds for `identity-taken`. It does not
/// hold for the status: the GRAPH capability enforces family-scoped acyclicity on every write that
/// rederives edges, and the patch path rederives them exactly as `create` and `put` do. The fault
/// crosses as `validation-failed`, which is a different code AND — since the 2026-11-28 Decision 2
/// ruling (Decision 2; PR #466 merged at `bf3b6b67`) — a different STATUS: 400, not 409. The original note said "same status as
/// `identity-taken`, different code, which is precisely why the code member exists", and that
/// reasoning was correct about the code member and is no longer an instance of it. The code member
/// still earns its keep on the 400 block, where `malformed-request`, `invalid-parameter` and
/// `validation-failed` share a status.
///
/// Asserted on the raw response, because the declaration under review is the status on the PATCH
/// route, not the trait error behind it. Two arms again: the same patch document applied where it
/// closes no cycle must return 200, so a malformed body cannot pass for the cycle fault.
#[tokio::test]
async fn patch_produces_400_validation_failed_when_it_closes_a_cycle() {
    with_raw(|host| async move {
        let dep = |to: &str| format!(r#"{{"type":"issue","body":{{"dependsOn":{{"id":"{to}"}}}}}}"#);
        let bare = r#"{"type":"issue","body":{}}"#;
        for (id, rep) in [("A", dep("B")), ("B", dep("C")), ("C", bare.into()), ("Z", bare.into())] {
            let r = raw(&host, "PUT", &format!("/{id}"), Some("application/json"), &rep).await;
            assert!(r.status < 300, "seeding /{id} failed: {} {}", r.status, String::from_utf8_lossy(&r.body));
        }

        let closing = r#"[{"op":"add","path":"/body/dependsOn","value":{"id":"A"}}]"#;

        // C -> A closes A -> B -> C -> A.
        let cyc = raw(&host, "PATCH", "/C", Some(bdp_protocol::wire::JSON_PATCH_MEDIA_TYPE), closing).await;
        assert_eq!((cyc.status, cyc.code().as_str()), (400, "validation-failed"),
            "a patch closing a cycle must be 400 validation-failed; body {}", String::from_utf8_lossy(&cyc.body));

        // THE DISCRIMINATING ARM: identical document, no cycle closed, must apply.
        let ok = raw(&host, "PATCH", "/Z", Some(bdp_protocol::wire::JSON_PATCH_MEDIA_TYPE), closing).await;
        assert!(ok.status < 300, "the same patch must apply where it closes no cycle; got {} {}",
            ok.status, String::from_utf8_lossy(&ok.body));
    })
    .await;
}

/// THE ACYCLICITY ADVERTISEMENT DOES NOT CROSS THE WIRE, and that is rc2 working as ruled.
///
/// `InMemScope` advertises `Apply(ApplyCaps { acyclicity: true })` on the trait, and core.lumen is
/// explicit that "the stdlib packs (apply = batch, eval = query) advertise under their own
/// packages, not core". rc2 closed `CoreCapabilities` to eleven fields and `caps_to_wire` drops
/// every key outside them — `apply` among them. So the one field advertising constraint
/// enforcement is visible in-process and invisible to any client.
///
/// Consequence worth pinning: an over-the-wire conformance case CANNOT gate on acyclicity, so it
/// can require the 409's spelling where a cycle is constructible and never its existence. The
/// in-process trait view says otherwise, which is exactly how I over-corrected once already.
///
/// Discriminating assertions: a core field MUST be present and the record MUST parse, so an
/// error page or an empty body cannot pass for "acyclicity absent".
#[tokio::test]
async fn the_acyclicity_advertisement_is_trait_only_and_never_reaches_a_client() {
    with_raw(|host| async move {
        let caps = raw(&host, "GET", "/sys/capabilities", None, "").await;
        assert_eq!(caps.status, 200, "capabilities must be served: {}", String::from_utf8_lossy(&caps.body));
        let text = String::from_utf8_lossy(&caps.body).to_string();

        // The record parsed and carries core content, so absence below is absence and not a blank.
        // `get` sits under `core`, not at the root. My first draft asserted the root and the
        // discriminating arm caught it, which is the arm earning its place.
        let v = caps.json();
        let core = advertisement(&v)
            .get("core")
            .expect("the record must carry a `core` member: {text}");
        assert!(core.get("show").is_some(), "a core field must be present for this test to mean anything: {text}");
        // delete's `precondition` DOES cross, which is the core.lumen:1677 MUST made observable.
        assert_eq!(core.pointer("/delete/precondition").and_then(Value::as_bool), Some(true));

        assert!(!text.contains("acyclicity"), "the acyclicity advertisement must not cross the core record: {text}");
        assert!(!text.contains("apply"), "`apply` advertises under its own package, not core: {text}");
    })
    .await;
}

/// THE RETIRED HALF of the 2026-11-26 channel ruling (absent → 404, retired → 410 under its
/// own code), plus the third case, which has since been RULED: an id that exists and is not a
/// channel is also 404.
///
/// The 404-for-absent half is asserted in `list_and_the_changefeed_cross_the_wire`. All three
/// targets now live here or there, so `pull`'s whole not-a-channel surface is covered: nothing at
/// the id (404), a retired channel (410), and a non-channel resource at the id (404).
#[tokio::test]
async fn pull_of_a_retired_channel_is_410_and_of_a_non_channel_id_is_404() {
    with_remote(|remote| async move {
        // A channel id that exists as a resource, then is retired. Under `permanent` idModel
        // deletion is terminal, so the id is spent rather than absent.
        let ch = rid("stream/retired");
        remote.put(ch.clone(), body("issue", r#"{"v":1}"#), p::Guards::default()).await.unwrap();
        remote.delete(ch.clone(), p::Guards::default()).await.unwrap();

        match remote.pull(&ch, p::Page::default(), None, None).await {
            Err(p::BdpError::Erased { id, .. }) => {
                assert_eq!(id.id.0.to_string(), "stream/retired", "the 410 names the channel");
            }
            other => panic!("pull of a RETIRED channel must fault Erased (410); got {other:?}"),
        }

        // RULED, 2026-11-27 — and this assertion is the one the previous version told whoever
        // read it to update. It required `Err(Backend(_))` and said: "KNOWN GAP, not a ruling ...
        // If this ever changes, the third case was ruled and this assertion is the thing to
        // update." It changed; this is the update.
        //
        // An adjudication: `pull` of an id that EXISTS and is not a
        // channel answers **404 `resource-not-found`**, extending the absent-channel rule. From
        // `pull`'s view the target is the channel space — nothing at the id and a non-channel at
        // the id are both "no pullable channel here", and the client needs no finer distinction.
        // `invalid-target` was ruled out as the ALIAS code (core.lumen:413), not a general
        // wrong-kind code. 405 is more HTTP-pure and was declined as a higher bar with no client
        // benefit.
        let plain = rid("not-a-channel");
        remote.put(plain.clone(), body("issue", r#"{"v":1}"#), p::Guards::default()).await.unwrap();
        match remote.pull(&plain, p::Page::default(), None, None).await {
            Err(p::BdpError::NotFound(id)) => {
                assert_eq!(id.id.0.to_string(), "not-a-channel", "the 404 names the target");
            }
            other => panic!("pull of an existing NON-channel must fault NotFound (404); got {other:?}"),
        }

        // ...AND THE SAME ANSWER WHEN PULL-INTENT PARAMS ARE PRESENT. Noted (2026-11-27)
        // that `pull` declares 404 since #456, so a server CAN emit it directly when the client
        // signals pull-intent — the `format` header or pull's own `after`/`from`/`limit` let a
        // server route to the pull handler instead of defaulting to `get`. Both realizations are
        // conformant; this binding is the client-synthesis one, because `get` is
        // `pathItem=resource` → `/{id}` and `pull` is `pathItem=channel` → `/{channel}`, the SAME
        // HTTP pattern, so a bare request is genuinely ambiguous.
        //
        // Which makes this arm the reachable variant worth pinning: my client sends pull's page
        // params, and my server ignores them and serves the representation either way. Measured
        // across `limit`, `after` and `from` — 200 + object in every case — so the synthesis must
        // not depend on the params being absent.
        let paged = p::Page { limit: Some(5), ..Default::default() };
        match remote.pull(&plain, paged, None, None).await {
            Err(p::BdpError::NotFound(_)) => {}
            other => panic!("the 404 must not depend on pull params being absent; got {other:?}"),
        }

        // THE DISCRIMINATING ARM: the resource is still readable as a resource, so the 404 is
        // about the CHANNEL space and not about the id being gone. Without this the fix could have
        // been "make pull fail for everything that is not /sys/changes", which is what the
        // previous implementation effectively did.
        assert!(
            remote.get(&plain, None).await.is_ok(),
            "the resource itself must still be readable; the 404 is scoped to the channel space"
        );
    })
    .await;
}

/// `transport` IS `pull`'S ALONE (core.lumen#Transport). The other three reads have one pattern
/// each, so a `transport` sent to them is not read; `pull` honours it or refuses it.
#[tokio::test]
async fn the_transport_is_read_only_by_pull() {
    with_raw(|host| async move {
        raw(&host, "PUT", "/p1", Some("application/json"), r#"{"type":"issue","body":{}}"#).await;
        let ct = |r: &Raw| r.headers.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| v.clone()).unwrap_or_default();

        for (target, media) in [
            ("/-/enumerate", "application/json"),
            ("/p1/-/revisions", "application/json"),
            ("/-/export", "application/jsonl"),
        ] {
            for t in ["page", "jsonl", "sse", "nope"] {
                let r = raw_h(&host, "GET", target, vec![("transport", t)], "").await;
                assert_eq!(r.status, 200, "GET {target} must not read `transport: {t}`");
                assert_eq!(ct(&r), media, "GET {target} has one pattern whatever is asked");
            }
        }

        let feed = "/sys/changes/-/pull";
        for hdrs in [vec![], vec![("transport", "page")]] {
            assert_eq!(raw_h(&host, "GET", feed, hdrs.clone(), "").await.status, 200, "{hdrs:?}");
        }
        for t in ["jsonl", "sse", "nope"] {
            let r = raw_h(&host, "GET", feed, vec![("transport", t)], "").await;
            assert_eq!((r.status, r.code().as_str()), (400, "invalid-parameter"), "transport: {t}");
        }
        // The query form is the same parameter, so a conflicting pair is malformed.
        let q = raw(&host, "GET", "/sys/changes/-/pull?transport=sse", None, "").await;
        assert_eq!(q.status, 400, "the query form is honoured");
        let both = raw_h(&host, "GET", "/sys/changes/-/pull?transport=page", vec![("transport", "sse")], "").await;
        assert_eq!(both.status, 400, "header and query disagree");
    })
    .await;
}



/// `/bdp/openapi` ANSWERS 404 `resource-not-found` WHEN NO STATIC DOCUMENT IS SERVED — and this
/// route had no status coverage at all, so the previous answer (501 `capability-not-supported`)
/// could be changed with the whole suite green.
///
/// An adjudication (2026-11-27): the old pairing was mis-scoped on both axes.
/// `capability-not-supported` is the enforce side of the `/sys/capabilities` advertisement
/// (core.lumen:1611), so it belongs to un-offered primitives and advertised optional features;
/// `/bdp/*` is reserved and "holds static artifacts only", outside the mandatory floor, so a fixed
/// artifact path is not a capability. And 501 occurs nowhere in core.lumen.
///
/// The arms discriminate: the route must NOT be confused with an absent resource at an arbitrary
/// path (both are 404, so the detail is what separates them), and the ServiceDescriptor must still
/// LINK to it — a 404 here is "no static document", not "no such route".
#[tokio::test]
async fn bdp_openapi_is_404_with_the_reason_in_the_detail() {
    with_raw(|host| async move {
        let r = raw(&host, "GET", "/bdp/openapi", None, "").await;
        assert_eq!(
            (r.status, r.code().as_str()),
            (404, "resource-not-found"),
            "a reserved static-artifact path with no document is an absent resource: {:?}",
            r.json()
        );

        // THE DISTINGUISHING INFORMATION IS IN THE DETAIL, which is the whole reason 404 is
        // acceptable here rather than losing what the 501 said.
        let detail = r.json().get("detail").and_then(Value::as_str).unwrap_or_default().to_string();
        assert!(
            detail.contains("does not serve /bdp/openapi"),
            "the reason must survive the status change: {detail:?}"
        );

        // AND THE ROUTE IS STILL ADVERTISED. A 404 here means "no static document", not "no such
        // route" — so the ServiceDescriptor keeps linking it, and a client can tell this 404 from
        // one at a path that was never a route.
        let desc = raw(&host, "GET", "/", None, "").await;
        assert_eq!(
            desc.json().pointer("/links/serviceDesc").and_then(Value::as_str),
            Some("/bdp/openapi"),
            "the descriptor still links the artifact path"
        );

        // ...and an arbitrary absent path is also 404 but carries no such detail, so the two are
        // distinguishable by the member built for it.
        let other = raw(&host, "GET", "/never-existed", None, "").await;
        assert_eq!((other.status, other.code().as_str()), (404, "resource-not-found"));
        let od = other.json().get("detail").and_then(Value::as_str).unwrap_or_default().to_string();
        assert!(!od.contains("/bdp/openapi"), "an ordinary 404 must not claim to be the artifact one");
    })
    .await;
}



/// THE SERVICE-MANAGED ENVELOPE MEMBERS ARE REFUSED ON `create` FOR THE RIGHT REASON — and `id`
/// is the exemption that makes the set non-uniform.
///
/// Found by a peer sweeping the class after I named it and guarded one member of it. `retired` was
/// refused explicitly; `provenance` and `createdAt` were refused only because
/// `deny_unknown_fields` did not recognise them — the right status for the wrong reason, and only
/// while they stayed undeclared. A revision that puts them in the representation makes them known
/// members and they would be silently accepted. Both are now declared and refused explicitly.
///
/// THE DISCRIMINATING ARM IS `id`, and it corrects the rule I'd stated too broadly ("the rule is
/// about the SET"). A named set is not always uniform under the rule that names it: `id` sits in
/// the immutable envelope and is nonetheless caller-PROPOSABLE at creation, so a case refusing the
/// whole envelope would be wrong in the other direction. Here it rides the query string rather
/// than the body, and must be accepted.
///
/// THE DETAIL ASSERTION GUARDS SOMETHING NARROWER THAN I FIRST CLAIMED, and the correction is
/// worth keeping because the wrong rationale is the one anyone would reach for. I wrote that the
/// status and code are identical whether a member is refused explicitly or as an unknown field, so
/// the detail is the only place the reason shows.
///
/// **That comparison can no longer happen, and the fix is why.** Once a member is DECLARED there
/// is no incidental-refusal path left: dropping the explicit guard does not produce a same-code
/// refusal, it produces a **201** — my own red-green showed exactly that, and I wrote the
/// superseded rationale anyway, with the evidence in hand.
///
/// So the `(status, code)` assertion above is the real discriminator, and this one guards a
/// smaller true thing: the refusal STATES its reason, so a later rewrite cannot quietly replace an
/// explanatory refusal with a bare one. A check that fires correctly and explains itself wrongly
/// sends the next reader somewhere there is nothing to find.
#[tokio::test]
async fn create_refuses_service_managed_members_explicitly_but_accepts_a_proposed_id() {
    with_raw(|host| async move {
        // all three refused, and the DETAIL must say service-managed — which is what separates an
        // explicit refusal from an unknown-field accident at the same status and code.
        for (member, body) in [
            ("retired",    r#"{"type":"issue","body":{},"retired":true}"#),
            ("provenance", r#"{"type":"issue","body":{},"provenance":{"x":1}}"#),
            ("createdAt",  r#"{"type":"issue","body":{},"createdAt":"2026-01-01T00:00:00Z"}"#),
        ] {
            let r = raw(&host, "POST", "/-/create", Some("application/json"), body).await;
            // `invalid-parameter`, NOT `malformed-request`, since gastownhall/bdp#468
            // (2026-11-28): a read-only member supplied on `create` "is refused `400`
            // (`invalid-parameter`)". The status never moved; the CODE did, and the code is what a
            // client branches on — `malformed-request` told it to go look for a bug in its own
            // serializer.
            assert_eq!(
                (r.status, r.code().as_str()),
                (400, "invalid-parameter"),
                "create must refuse `{member}`: {:?}",
                r.json()
            );
            let detail = r.json().get("detail").and_then(Value::as_str).unwrap_or_default().to_string();
            assert!(
                detail.contains("service-managed"),
                "the refusal of `{member}` must STATE its reason, so a later rewrite cannot \
                 quietly replace an explanatory refusal with a bare one: {detail:?}"
            );
        }

        // THE EXEMPTION: a caller-proposed id is accepted. The set is not uniform.
        let ok = create_proposing(&host, "proposed-1",
                     r#"{"type":"issue","body":{}}"#).await;
        assert_eq!(ok.status, 201, "a proposed id is legal at creation: {:?}", ok.json());

        // ...and a plain create still works, so the refusals are not refusing everything.
        let plain = raw(&host, "POST", "/-/create", Some("application/json"),
                        r#"{"type":"issue","body":{}}"#).await;
        assert_eq!(plain.status, 201);
    })
    .await;
}


/// A `get` → `put` round-trip of a WHOLE representation, with the body GENERATED BY THE PRODUCER.
///
/// core.lumen:472's rationale is "so a `get` -> `put` round-trip of a whole representation is safe",
/// and this server did not satisfy it: a representation it produced one line earlier was refused by
/// its own `put` with 400 "unknown field `id`" (`storageClass` behind it). The letter of 472 is
/// scoped to a type's BODY properties, and 1133 lists the envelope separately -- so I recorded the
/// conflict as a tripwire rather than guessing, and asked.
///
/// RULED (2026-11-26, from core.lumen:198; ratification pending): the RATIONALE
/// governs. 198 already says `retired` -- an envelope member -- is "refused on `create` and ignored
/// on `put`", so the ignore-on-put rule ALREADY reaches the envelope and was never confined to body
/// properties. Once one service-set envelope member is ignored on `put`, refusing the others is the
/// inconsistency. So `put` ignores `id`, `provenance`, `createdAt`, `storageClass`, `retired`; and
/// `create` refuses all five, since `create` input is CLOSED. The tripwire did its job: it flipped.
#[tokio::test]
async fn a_read_representation_round_trips_through_put_whole() {
    with_raw(|host| async move {
        let r = create_proposing(&host, "rt1",
                    r#"{"type":"issue","body":{"n":1}}"#).await;
        assert_eq!(r.status, 201, "create: {:?}", r.json());

        let got = raw(&host, "GET", "/rt1", None, "").await;
        assert_eq!(got.status, 200);
        let rep = String::from_utf8(got.body.to_vec()).unwrap();

        // The producer really does emit the members `put` must now tolerate. Asserted, so this
        // stops claiming to exercise a tolerance the response no longer needs.
        let v: serde_json::Value = serde_json::from_str(&rep).unwrap();
        for m in ["id", "createdAt", "storageClass", "provenance"] {
            assert!(v.get(m).is_some(), "get emits `{m}`, which is what makes this a test: {rep}");
        }

        let back = raw(&host, "PUT", "/rt1", Some("application/json"), &rep).await;
        assert_eq!(
            back.status, 200,
            "a representation this server produced must be acceptable to its own `put` \
             (core.lumen:472's rationale): {:?}",
            back.json()
        );

        // Ignored, not APPLIED -- the round-trip must not have written anything from them.
        let after: serde_json::Value =
            serde_json::from_slice(&raw(&host, "GET", "/rt1", None, "").await.body).unwrap();
        assert!(after.get("retired").is_none(), "still live: {after}");
        assert_eq!(after["body"]["n"], 1, "the writable members survived: {after}");
    })
    .await;
}

/// `id` is the one service-set envelope member that can CONTRADICT the request, so it gets the one
/// behaviour that is not plain ignore: redundant → ignored, contradictory → 400.
///
/// Both arms, because an ignore rule tested only where it ignores is the shape that ships unable to
/// discriminate: a `put` that dropped the body `id` unread would pass the matching arm and silently
/// write this resource from a body the client addressed to another.
#[tokio::test]
async fn a_body_id_is_ignored_when_it_matches_the_url_and_faults_when_it_does_not() {
    with_raw(|host| async move {
        for id in ["m1", "m2"] {
            let r = create_proposing(&host, id,
                        r#"{"type":"issue","body":{"n":0}}"#).await;
            assert_eq!(r.status, 201, "create {id}: {:?}", r.json());
        }

        // MATCHING: redundant, ignored, the write proceeds.
        let r = raw(&host, "PUT", "/m1", Some("application/json"),
                    r#"{"id":{"id":"m1"},"type":"issue","body":{"n":1}}"#).await;
        assert_eq!(r.status, 200, "a body id naming the target is redundant: {:?}", r.json());
        let v: serde_json::Value =
            serde_json::from_slice(&raw(&host, "GET", "/m1", None, "").await.body).unwrap();
        assert_eq!(v["body"]["n"], 1, "and the write landed: {v}");

        // MISMATCHING: 400. Not honoured (the URL is authoritative), and not silently ignored --
        // that writes m1 from a body addressed to m2 and reports success.
        let r = raw(&host, "PUT", "/m1", Some("application/json"),
                    r#"{"id":{"id":"m2"},"type":"issue","body":{"n":99}}"#).await;
        assert_eq!(
            (r.status, r.code().as_str()),
            (400, "malformed-request"),
            "a body id naming another resource must fault, not be dropped: {:?}",
            r.json()
        );

        // And it must have written NEITHER resource -- a refusal that still wrote is the failure
        // this arm exists to catch.
        for (id, expect) in [("m1", 1), ("m2", 0)] {
            let v: serde_json::Value =
                serde_json::from_slice(&raw(&host, "GET", &format!("/{id}"), None, "").await.body)
                    .unwrap();
            assert_eq!(v["body"]["n"], expect, "{id} untouched by the refused put: {v}");
        }

        // `rev` inside a body id is ignored even when it is stale: guards ride the request line, so
        // a round-tripped `rev` must never act as a silent `If-Match`.
        let r = raw(&host, "PUT", "/m1", Some("application/json"),
                    r#"{"id":{"id":"m1","rev":"00000000-0000-0000-0000-000000000000"},"type":"issue","body":{"n":2}}"#).await;
        assert_eq!(r.status, 200, "a stale body `rev` is not a guard: {:?}", r.json());
    })
    .await;
}

/// EVERY WRITE REFUSAL CARRIES ONE CODE — `invalid-parameter` — AND THE COUNT IS PINNED.
///
/// #468 (2026-11-28) pins a single code across both halves of the write model: a read-only
/// member on `create`, and an undefined envelope member on EITHER `create` or `put` (put's input
/// became closed in the same ruling). This binding answered all of them `malformed-request` — the
/// right status for the wrong code.
///
/// THIS TEST IS ALSO THE ANSWER TO A SCANNER PROBLEM, and that is deliberate. The refusals share
/// one emit helper (`refused_member`), so a check that counts emit sites by reading LITERAL
/// (status, code) pairs out of the source sees ONE site here, not seven — a peer lost two sites
/// to exactly that collapse. The fix is not to scatter the literal back across seven arms, which
/// is how six arms drift from the seventh: it is to pin the behaviour of every arm and the COUNT
/// of arms here, where the assertion is about what the binding answers rather than about what its
/// source text looks like. A behavioural enumeration is what a registry check should read.
#[tokio::test]
async fn create_refuses_every_service_set_envelope_member_explicitly() {
    with_raw(|host| async move {
        // The service-managed four, plus `id`. #468 keys the create-refusal on the
        // `serviceManaged`/`computed` ACCESS MODE and not on envelope membership, and names `id`
        // as the reason why: it "is an envelope member a client MAY propose at `create` where the
        // scope advertises `clientProposedId`". This binding carries a proposed id on the body's
        // `requestedId` (the control below proves that path works), so refusing `id` in the BODY
        // refuses a redundant spelling rather than the proposal itself.
        //
        // That reading used to be flagged as this binding's own choice rather than conformance, and
        // #472 (merged e96a7f04) settled it: `requestedId` is "the one proposal channel", so the
        // two members are distinct and refusing `id` cannot break `clientProposedId`. This comment
        // said `?id=` until 2026-11-29 — the proposal moved and the sentence did not.
        let refusals: [(&str, &str); 6] = [
            ("id", r#""id":{"id":"x"}"#),
            ("storageClass", r#""storageClass":"durable""#),
            ("retired", r#""retired":true"#),
            ("provenance", r#""provenance":{}"#),
            ("createdAt", r#""createdAt":"2026-01-01T00:00:00Z""#),
            // CLOSEDNESS: a member Core does not define at all. Refused, not ignored.
            ("undefined-member", r#""frobnicate":1"#),
        ];
        for (member, frag) in refusals {
            let b = format!(r#"{{"type":"issue","body":{{}},{frag}}}"#);
            let r = create_proposing(&host, "c1", &b).await;
            assert_eq!(
                (r.status, r.code().as_str()),
                (400, "invalid-parameter"),
                "`create` must refuse `{member}` at 400 `invalid-parameter` (#468 pins one code \
                 for the whole write model): {:?}",
                r.json()
            );
        }
        assert_eq!(
            refusals.len(), 6,
            "the refusal set is pinned at six arms. They share one emit helper, so this count is \
             the only thing standing between a dropped arm and a check that counts source literals \
             and sees one site either way"
        );

        // THE `id` REFUSAL'S DETAIL MUST POINT AT THE LIVE PROPOSAL CHANNEL.
        //
        // Why this assertion exists: until 2026-11-29 that detail read "a proposed id rides `?id=`
        // where the scope advertises `clientProposedId`" — a WIRE-VISIBLE instruction to use a
        // query parameter this same handler refuses, so a client who followed it earned a second
        // 400. The arms above assert status and code and never read the message, so the suite was
        // green across the whole rot. A refusal that names the alternative is only useful if the
        // alternative is real, and nothing here was checking that.
        //
        // BOTH DIRECTIONS OVER THE SAME PROBE, because either alone is satisfiable by an accident:
        // a bare `!contains("?id=")` passes on an empty detail, and a bare `contains("requestedId")`
        // passes on a message that offers both channels.
        let r = create_proposing(&host, "c1", r#"{"type":"issue","body":{},"id":{"id":"x"}}"#).await;
        let detail = r.json().get("detail").and_then(Value::as_str).unwrap_or_default().to_string();
        assert!(
            detail.contains("requestedId"),
            "the body-`id` refusal must name `requestedId` as the live proposal channel, since a \
             client reading only this message has to learn where the proposal went: {detail:?}"
        );
        assert!(
            !detail.contains("?id="),
            "the body-`id` refusal must NOT point at `?id=`: that parameter is itself refused a \
             few lines later in the same handler, so naming it sends a conformant client into a \
             second 400: {detail:?}"
        );

        // `put` IS CLOSED TOO as of #468, and only for UNDEFINED members: a service-managed member
        // on `put` is IGNORED, never faulted, so a `get` → `put` round-trip stays safe. Both
        // halves, because a binding that refused the second would break the round-trip the ruling
        // exists to protect.
        let r = create_proposing(&host, "p1",
                    r#"{"type":"issue","body":{}}"#).await;
        assert_eq!(r.status, 201, "seed for the put arms: {:?}", r.json());

        let r = raw(&host, "PUT", "/p1", Some("application/json"),
                    r#"{"type":"issue","body":{},"frobnicate":1}"#).await;
        assert_eq!(
            (r.status, r.code().as_str()),
            (400, "invalid-parameter"),
            "`put`'s input is CLOSED as of #468 — an undefined envelope member is refused, not \
             ignored, at the same code `create` gives: {:?}",
            r.json()
        );

        let r = raw(&host, "PUT", "/p1", Some("application/json"),
                    r#"{"type":"issue","body":{},"retired":true,"createdAt":"2026-01-01T00:00:00Z","storageClass":"durable","provenance":{}}"#).await;
        assert_eq!(
            r.status, 200,
            "a service-managed member on `put` is IGNORED, never faulted (#468 keeps 472's \
             round-trip safety): {:?}",
            r.json()
        );

        // The control: without any of them the same create succeeds, so the five assertions above
        // are about those members and not about a body this route rejects for another reason.
        let r = create_proposing(&host, "c1",
                    r#"{"type":"issue","body":{}}"#).await;
        assert_eq!(r.status, 201, "control create: {:?}", r.json());
    })
    .await;
}

/// THE TENTH FIELD. A tripwire on this crate's own structure, not an implementation of a ruling.
///
/// `WireCreateBody` declares all nine members of this revision's `rep<T>` envelope, and the two
/// handlers partition them: `do_create` refuses the five service-set members, and `into_trait`
/// carries the four writable ones (`authority`, `type`, `body`, `metadata`) — which is how `put`
/// ignores the other five. 5 + 4 = 9 is what makes this crate's behaviour identical to the
/// complement rule (writable set, everything else ignored on put and refused on create), even
/// though it is spelled per-member.
///
/// THE HAZARD IS THE TENTH. Declare a field here without also adding it to `do_create`'s refusals
/// or deciding it is writable, and it is SILENTLY ACCEPTED on both ops — and `deny_unknown_fields`
/// cannot help, because declaring the field is exactly what stops it being unknown. That is the
/// trap the `retired` field doc has warned about since rc2 ("the day a revision of the spec puts
/// them in the representation they become KNOWN members and are silently accepted again"), and
/// `id` and `storageClass` were two instances of it: refused at the right status for the wrong
/// reason until they were declared and handled.
///
/// So the declared set is pinned against the two handled sets, and the guard turned out to be TWO
/// LAYERS — which I learned by breaking it, not by designing it:
///
///   1. the struct literal below is EXHAUSTIVE, so declaring a field without touching this test is
///      a COMPILE error (`missing field ... in initializer`). Measured: that is what a tenth field
///      actually produced, before any assertion ran.
///   2. an author who also adds the field to the literal — satisfying the compiler, which is the
///      diligent-but-incomplete case — then trips the key-set assertion BY NAME. Measured
///      separately, because layer 1 masks layer 2, and a guard whose second layer is never
///      exercised is a guard with one layer.
///
/// Either way the reader must say which side the new member is on. A proposed
/// complement-over-this-revision form makes all of this unnecessary by construction — one check
/// instead of five arms — and lands when it is ruled; until then the maintenance is per-member and
/// this is what makes per-member safe.
/// THE PROPOSAL CHANNEL IS THE BODY, THE OLD ONE IS REFUSED, AND BOTH ARMS ARE HONOURED.
///
/// #472 (2026-11-28; MERGED at e96a7f04) made
/// `WriteBody.requestedId` — tagged `{kind, value}` — "the one proposal channel". Four arms here,
/// because each is a different way to get this wrong:
///
///   1. `requestedId` with `kind: "exact"` proposes the id. (The happy path, also exercised by the
///      fifteen call sites that used to post `?id=`.)
///   2. `?id=` is REFUSED, not ignored. This was this binding's own undeclared query parameter, and
///      dropping it silently would mint a DIFFERENT id and answer 201 — a caller who asked for
///      `x` getting a uuid and a success. That is the accepted-and-ignored defect this binding
///      spent the day removing from `from`, `select` and the write model, so retiring a parameter
///      is the one moment it would have been easiest to reintroduce.
///   3. `kind: "prefix"` MINTS a fresh leaf under the value, segment-bounded at `/`, and the
///      minted id resolves. It was DECLINED 400 here until 2026-11-30, under a long argument that
///      the decline was conformant — which it was: `clientProposedId` is "one bool across both
///      RequestedId arms — a scope advertising `true` MAY support a subset ... and declines an
///      unsupported arm `400`; per-arm support is discovered by proposing" (#472, MERGED at
///      e96a7f04; locate it by that wording rather than a line number). What changed is not the
///      spec and not a defect — `BdpScope::create` took an exact `Id`, so no backend COULD mint,
///      and the refusal reported a real limit truthfully. The hold on the trait
///      signature was lifted and the three live backends now mint. **A conformant refusal was never a settled
///      design**: the subset rule makes per-arm support discoverable, which is what lets a scope
///      ship one arm — not a reason to stop at one.
///   4. An unknown `kind` is a 400 naming both arms — not a deserialization error, which is why
///      `kind` is a `String` on the wire type rather than a Rust enum.
#[tokio::test]
async fn the_id_proposal_rides_the_body_and_both_arms_are_honoured() {
    with_raw(|host| async move {
        // 1. the exact arm proposes the id, and the resource is really there under it.
        let ok = create_proposing(&host, "prop-exact", r#"{"type":"issue","body":{}}"#).await;
        assert_eq!(ok.status, 201, "an exact proposal is accepted: {:?}", ok.json());
        assert_eq!(raw(&host, "GET", "/prop-exact", None, "").await.status, 200);

        // 2. the retired query channel is refused, and nothing is created by it.
        let old = raw(&host, "POST", "/-/create?id=prop-query", Some("application/json"),
                      r#"{"type":"issue","body":{}}"#).await;
        assert_eq!(old.status, 400, "`?id=` is refused: {:?}", old.json());
        assert_eq!(old.code(), "invalid-parameter", "{:?}", old.json());
        assert!(
            old.json().get("detail").and_then(Value::as_str).unwrap_or_default().contains("requestedId"),
            "the refusal must name where the proposal went: {:?}", old.json()
        );
        assert_eq!(
            raw(&host, "GET", "/prop-query", None, "").await.status, 404,
            "a refused proposal creates nothing — least of all under the id it named"
        );

        // 3. the prefix arm MINTS a leaf, segment-bounded, and the resource is there under it.
        //
        // The value carries a TRAILING SLASH on purpose: `tree/` and `tree` must mint the same
        // shape, so a doubled separator (`tree//uuid`) would be a different id than the one a
        // caller spelling it the other way would get. Two implementations in a playtest are
        // exactly where that disagreement would surface, which is why the join lives in one
        // function and is asserted here rather than trusted.
        let pre = raw(&host, "POST", "/-/create", Some("application/json"),
                      r#"{"type":"issue","body":{},"requestedId":{"kind":"prefix","value":"tree/"}}"#).await;
        assert_eq!(pre.status, 201, "the prefix arm mints a leaf: {:?}", pre.json());
        let minted = pre.json().get("id").and_then(Value::as_str).unwrap_or_default().to_string();
        assert!(
            minted.starts_with("tree/"),
            "a minted leaf lives UNDER the prefix: got {minted:?}"
        );
        let leaf = &minted["tree/".len()..];
        assert!(
            !leaf.is_empty() && !leaf.starts_with('/'),
            "the separator is applied once and the leaf is non-empty: got {minted:?}"
        );
        assert_eq!(
            raw(&host, "GET", &format!("/{minted}"), None, "").await.status, 200,
            "the minted id is the id the resource is really at — a 201 reporting an id that does \
             not resolve is the accepted-and-ignored defect wearing a success"
        );

        // 3b. A FRESH LEAF EACH TIME. One mint proves the join; two prove it is a mint and not a
        // deterministic restatement of the prefix, which would make the second create collide
        // with the first and turn `prefix` into a one-shot.
        let pre2 = raw(&host, "POST", "/-/create", Some("application/json"),
                       r#"{"type":"issue","body":{},"requestedId":{"kind":"prefix","value":"tree"}}"#).await;
        assert_eq!(pre2.status, 201, "a second mint under the same prefix succeeds: {:?}", pre2.json());
        let minted2 = pre2.json().get("id").and_then(Value::as_str).unwrap_or_default().to_string();
        assert!(minted2.starts_with("tree/"), "spelled without the trailing slash: {minted2:?}");
        assert_ne!(minted, minted2, "each mint is a FRESH leaf, not the same id twice");

        // 3c. THE FENCE IS CHECKED ON THIS ARM TOO. `-` as a prefix would mint `-/{uuid}`, whose
        // first segment is the action fence, so the resource could never be addressed. The exact
        // arm has always been refused for this; the prefix arm reaches the same defect by the
        // other route, and a guard that reads only one arm would let it through.
        let fence = raw(&host, "POST", "/-/create", Some("application/json"),
                        r#"{"type":"issue","body":{},"requestedId":{"kind":"prefix","value":"-"}}"#).await;
        assert_eq!(fence.status, 400, "a bare-fence prefix is refused: {:?}", fence.json());
        assert_eq!(fence.code(), "invalid-parameter", "{:?}", fence.json());

        // 4. an unknown kind names both arms rather than failing as a malformed body.
        let bad = raw(&host, "POST", "/-/create", Some("application/json"),
                      r#"{"type":"issue","body":{},"requestedId":{"kind":"nearby","value":"x"}}"#).await;
        assert_eq!(bad.status, 400, "{:?}", bad.json());
        assert_eq!(
            bad.code(), "invalid-parameter",
            "an unknown `kind` is a parameter fault, not `malformed-request`: {:?}", bad.json()
        );

        // ...and `put` IGNORES a `requestedId` it is handed, so a body carrying one still
        // round-trips. The URL is authoritative on `put`; the proposal is a create-time thing and
        // faulting here would break the round-trip §472 keeps safe.
        let p = raw(&host, "PUT", "/prop-exact", Some("application/json"),
                    r#"{"type":"issue","body":{"n":1},"requestedId":{"kind":"exact","value":"somewhere-else"}}"#).await;
        assert_eq!(p.status, 200, "put ignores a requestedId rather than faulting: {:?}", p.json());
        assert_eq!(
            raw(&host, "GET", "/somewhere-else", None, "").await.status, 404,
            "and ignoring it means it did NOT re-target the write"
        );
    })
    .await;
}

#[tokio::test]
async fn the_create_put_body_declares_exactly_this_revisions_envelope() {
    // Every field Some, so `skip_serializing_if` hides nothing.
    let full = bdp_protocol::wire::WireCreateBody {
        retired: Some(false),
        id: Some(bdp_protocol::wire::WireResourceId {
            scope: None,
            id: "x".into(),
            rev: None,
        }),
        storage_class: Some("durable".into()),
        provenance: Some(serde_json::value::RawValue::from_string("{}".into()).unwrap()),
        created_at: Some("2026-01-01T00:00:00Z".into()),
        authority: None,
        r#type: "issue".into(),
        body: serde_json::value::RawValue::from_string("{}".into()).unwrap(),
        metadata: Some(serde_json::value::RawValue::from_string("{}".into()).unwrap()),
        requested_id: Some(bdp_protocol::wire::WireRequestedId {
            kind: "exact".into(),
            value: "x".into(),
        }),
    };
    let v: Value = serde_json::from_str(&serde_json::to_string(&full).unwrap()).unwrap();
    let mut declared: Vec<&str> = v.as_object().unwrap().keys().map(|k| k.as_str()).collect();
    declared.sort_unstable();

    let service_set = ["createdAt", "id", "provenance", "retired", "storageClass"];
    let writable = ["authority", "body", "metadata", "type"];
    // A THIRD CATEGORY, added with `requestedId` (#472). It is neither service-set — no service
    // ever sets it — nor writable into the representation, because it is not part of any
    // representation at all: it is a create-time PROPOSAL, read by `create` and ignored by `put`.
    // Forcing it into either of the two existing buckets would have made the partition assert
    // something false about it, so the partition grew a bucket instead.
    let proposal = ["requestedId"];

    // `authority` is None above — genuinely optional on a write — so it is named in `writable` and
    // excluded from what the serialized value is expected to carry.
    let mut expected: Vec<&str> = service_set
        .iter()
        .chain(writable.iter())
        .chain(proposal.iter())
        .copied()
        .filter(|k| *k != "authority")
        .collect();
    expected.sort_unstable();
    assert_eq!(
        declared, expected,
        "the create/put body's declared members changed. A NEW member is silently accepted on \
         both ops until `do_create` refuses it or it is carried by `into_trait` — decide which \
         side it is on, then update this test. Service-set: {service_set:?}; writable: {writable:?}"
    );

    // The partition itself: disjoint, and together the whole envelope. That is the property making
    // the per-member spelling equivalent to the complement rule.
    assert_eq!(
        service_set.len() + writable.len() + proposal.len(),
        10,
        "5 service-set + 4 writable + 1 proposal = 10"
    );
    for k in service_set {
        assert!(!writable.contains(&k), "`{k}` cannot be both service-set and writable");
        assert!(!proposal.contains(&k), "`{k}` cannot be both service-set and a proposal");
    }
    for k in writable {
        assert!(!proposal.contains(&k), "`{k}` cannot be both writable and a proposal");
    }
}

/// The whole `enumerate` walk over raw HTTP (core.lumen#enumerate), so the wire is checked without
/// this crate's own client in the loop.
#[tokio::test]
async fn enumerate_answers_a_page_and_a_channel_that_holds_every_match() {
    with_raw(|host| async move {
        for id in ["e1", "e2", "e3"] {
            raw(&host, "PUT", &format!("/{id}"), Some("application/json"), r#"{"type":"issue","body":{}}"#).await;
        }
        let ids = |page: &Value| -> Vec<String> {
            page["items"].as_array().unwrap().iter().map(|i| i["id"]["id"].as_str().unwrap().to_string()).collect()
        };

        // Everything fits: no channel, no cursor.
        let all = raw(&host, "GET", "/-/enumerate", None, "").await.json();
        assert_eq!(ids(&all), ["e1", "e2", "e3"], "{all}");
        assert!(all.get("channel").is_none() && all.get("cursor").is_none(), "{all}");

        // More remain: a channel, and a cursor just after `items`.
        let first = raw(&host, "GET", "/-/enumerate?limit=1", None, "").await.json();
        assert_eq!(ids(&first), ["e1"], "{first}");
        let channel = first["channel"]["id"].as_str().expect("a channel").to_string();
        let cursor = first["cursor"].as_str().expect("a cursor").to_string();

        let rest = raw(&host, "GET", &format!("/{channel}/-/pull?after={cursor}"), None, "").await.json();
        assert_eq!(ids(&rest), ["e2", "e3"], "{rest}");
        assert!(rest.get("cursor").is_none() && rest.get("channel").is_none(), "the channel ended: {rest}");

        // The channel holds the WHOLE sequence: a pull with no `after` starts at the first value.
        let bare = raw(&host, "GET", &format!("/{channel}/-/pull"), None, "").await.json();
        assert_eq!(ids(&bare), ["e1", "e2", "e3"], "{bare}");

        // `limit=0`: no items, always a channel, no cursor.
        let zero = raw(&host, "GET", "/-/enumerate?limit=0", None, "").await.json();
        assert!(ids(&zero).is_empty(), "{zero}");
        assert!(zero.get("channel").is_some() && zero.get("cursor").is_none(), "{zero}");

        // A cursor is bound to its channel, and these channels take no ordinal.
        let other = zero["channel"]["id"].as_str().unwrap();
        for target in [
            format!("/{other}/-/pull?after={cursor}"),
            format!("/{channel}/-/pull?from=1"),
            "/-/enumerate?limit=-1".to_string(),
            format!("/-/enumerate?after={cursor}"),
            "/-/enumerate?sort=x".to_string(),
        ] {
            let r = raw(&host, "GET", &target, None, "").await;
            assert_eq!((r.status, r.code().as_str()), (400, "invalid-parameter"), "{target}");
        }
    })
    .await;
}

/// A cut export is a prefix with a cursor, never a short stream that ends like a whole one
/// (core.lumen#export).
#[tokio::test]
async fn a_limited_export_is_cut_and_the_parts_make_the_whole() {
    with_raw(|host| async move {
        for id in ["c1", "c2", "c3", "c4", "c5"] {
            let r = create_proposing(&host, id, r#"{"type":"issue","body":{}}"#).await;
            assert_eq!(r.status, 201);
        }
        let lines = |r: &Raw| -> Vec<String> {
            String::from_utf8(r.body.clone()).unwrap().lines().map(str::to_string).collect()
        };
        let cursor = |r: &Raw| r.headers.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("bdp-cursor"))
            .map(|(_, v)| v.clone());

        let whole = raw(&host, "GET", "/-/export", None, "").await;
        assert_eq!(lines(&whole).len(), 7, "begin, five resources, end");
        assert!(cursor(&whole).is_none());

        let first = raw(&host, "GET", "/-/export?limit=2", None, "").await;
        assert_eq!(lines(&first).len(), 3, "begin and two resources, no end");
        let c1 = cursor(&first).expect("a cut part carries a cursor");

        // A write between parts does not move the cut.
        assert_eq!(create_proposing(&host, "c0", r#"{"type":"issue","body":{}}"#).await.status, 201);

        let second = raw(&host, "GET", &format!("/-/export?limit=2&after={c1}"), None, "").await;
        assert_eq!(lines(&second).len(), 2, "two resources, no begin, no end");
        let c2 = cursor(&second).expect("still cut");

        let last = raw(&host, "GET", &format!("/-/export?limit=2&after={c2}"), None, "").await;
        assert_eq!(lines(&last).len(), 2, "one resource and the end");
        assert!(cursor(&last).is_none(), "the final part has no cursor");

        let joined: Vec<String> = [&first, &second, &last].iter().flat_map(|r| lines(r)).collect();
        assert_eq!(joined, lines(&whole), "the parts are the whole export, end count included");

        // A limit that covers everything is not a cut.
        let all = raw(&host, "GET", "/-/export?limit=6", None, "").await;
        assert!(cursor(&all).is_none());
        assert!(lines(&all).last().unwrap().contains("export-end"));

        for target in [
            "/-/export?after=bm90LW91cnM".to_string(),
            format!("/-/export?revisions=true&after={c1}"),
        ] {
            let r = raw(&host, "GET", &target, None, "").await;
            assert_eq!((r.status, r.code().as_str()), (400, "invalid-parameter"), "{target}");
        }
    })
    .await;
}

/// A revive is reported as `created`; `inception: revive` tells it from a first create.
#[tokio::test]
async fn a_revive_is_reported_on_the_changefeed_as_created() {
    with_raw(|host| async move {
        assert_eq!(create_proposing(&host, "r1", r#"{"type":"issue","body":{}}"#).await.status, 201);
        assert_eq!(raw(&host, "DELETE", "/r1", None, "").await.status, 200);
        let rep = r#"{"type":"issue","body":{}}"#;
        let r = raw(&host, "PUT", "/r1?revive=true", Some("application/json"), rep).await;
        assert_eq!(r.status, 200, "{:?}", r.json());

        let feed = raw(&host, "GET", "/sys/changes/-/pull", None, "").await.json();
        let events = feed["items"].as_array().unwrap();
        let ops: Vec<&str> = events.iter().map(|e| e["op"].as_str().unwrap()).collect();
        assert_eq!(ops, ["created", "deleted", "created"]);
        let revived = &events[2]["content"]["representation"];
        assert_eq!(revived["provenance"]["inception"], "revive", "{feed}");
    })
    .await;
}

/// A revive's `precondition` is tested against the tombstone: its body is `null`, so `missing`
/// matches a body field and nothing that reads one does.
#[tokio::test]
async fn a_revives_precondition_is_tested_against_the_tombstone() {
    with_raw(|host| async move {
        let rep = r#"{"type":"issue","body":{"n":1}}"#;
        assert_eq!(create_proposing(&host, "r1", rep).await.status, 201);
        assert_eq!(raw(&host, "DELETE", "/r1", None, "").await.status, 200);
        let revive = |condition: &str| {
            let target = format!("/r1?revive=true&precondition={}", bdp_protocol::http::pct_encode(condition));
            let host = host.clone();
            async move { raw(&host, "PUT", &target, Some("application/json"), rep).await }
        };
        for refused in [
            r#"[{"kind":"compare","field":["body","n"],"op":"eq","value":1}]"#,
            r#"[{"kind":"compare","field":["body","n"],"op":"ne","value":1}]"#,
            r#"[{"kind":"has","field":["body","n"]}]"#,
        ] {
            let r = revive(refused).await;
            assert_eq!((r.status, r.code().as_str()), (412, "precondition-failed"), "{refused}");
        }
        let r = revive(r#"[{"kind":"missing","field":["body","n"]}]"#).await;
        assert_eq!(r.status, 200, "{:?}", r.json());
    })
    .await;
}

/// #794: a condition on `authority` compares what a read serves, however it was written.
#[tokio::test]
async fn an_authority_filter_compares_the_served_form() {
    with_raw(|host| async move {
        let base = format!("http://{host}");
        for (id, authority) in [
            ("local", r#"{"id":"defs/issue"}"#),
            ("foreign", r#"{"scope":"https://types.example/scope","id":"defs/issue"}"#),
            ("urn", r#"{"scope":"uri","id":"urn:example:issue"}"#),
        ] {
            let rep = format!(r#"{{"type":"issue","authority":{authority},"body":{{}}}}"#);
            assert_eq!(create_proposing(&host, id, &rep).await.status, 201);
        }
        assert_eq!(create_proposing(&host, "adhoc", r#"{"type":"issue","body":{}}"#).await.status, 201);

        let compare = |field: &str, op: &str, value: Value| {
            serde_json::json!([{"kind":"compare","field":field.split('.').collect::<Vec<_>>(),"op":op,"value":value}])
                .to_string()
        };
        let ours = serde_json::json!({"scope": base, "id": "defs/issue"});
        let cases = [
            (compare("authority.scope", "eq", base.clone().into()), vec!["local"]),
            (compare("authority.scope", "eq", "a-bare-scope-id".into()), vec!["local"]),
            (compare("authority.scope", "eq", "uri".into()), vec!["urn"]),
            (compare("authority.scope", "eq", "https://types.example/scope".into()), vec!["foreign"]),
            (compare("authority.scope", "ne", base.clone().into()), vec!["foreign", "urn"]),
            (compare("authority", "eq", ours.clone()), vec!["local"]),
            // No scope in the value means this scope.
            (compare("authority", "eq", serde_json::json!({"id": "defs/issue"})), vec!["local"]),
            (compare("authority", "in", serde_json::json!([{"id": "defs/issue"}])), vec!["local"]),
            // An absolute value is compared as written, never resolved as a relative URL.
            (compare("authority", "eq", serde_json::json!({"scope":"uri","id":"urn:example:issue"})), vec!["urn"]),
            (r#"[{"kind":"missing","field":["authority","scope"]}]"#.to_string(), vec!["adhoc"]),
        ];
        for (filter, want) in cases {
            let target = format!("/-/enumerate?where={}", bdp_protocol::http::pct_encode(&filter));
            let r = raw(&host, "GET", &target, None, "").await;
            assert_eq!(r.status, 200, "{filter}: {:?}", r.json());
            let page = r.json();
            let mut got: Vec<&str> =
                page["items"].as_array().unwrap().iter().map(|i| i["id"]["id"].as_str().unwrap()).collect();
            got.sort();
            assert_eq!(got, want, "{filter}");
        }

        // The same comparison guards a write.
        let rep = r#"{"type":"issue","authority":{"id":"defs/issue"},"body":{"n":2}}"#;
        let guard = compare("authority.scope", "eq", base.clone().into());
        let target = format!("/local?precondition={}", bdp_protocol::http::pct_encode(&guard));
        let r = raw(&host, "PUT", &target, Some("application/json"), rep).await;
        assert_eq!(r.status, 200, "{:?}", r.json());
    })
    .await;
}

