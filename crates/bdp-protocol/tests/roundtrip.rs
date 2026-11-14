//! Spike acceptance: stand a `Server` over an in-memory stub `BdpScope` and round-trip
//! `put` → `get` (plus `create`, a pinned `get`, a missing `get`, and `delete`) through
//! `RemoteScope` over REAL HTTP on localhost. If a remote scope is drop-in for a local one,
//! these calls read exactly like local trait calls.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use bytes::Bytes;
use tokio::sync::Mutex;

use bdp_primitives as p;
use bdp_primitives::BdpScope;
use bdp_protocol::{RemoteScope, Server};

// ---- an in-memory stub scope: get / create / put / delete -----------------------

#[derive(Default)]
struct StubScope {
    store: Mutex<HashMap<String, p::Representation>>,
    seq: AtomicU64,
}

impl StubScope {
    fn next_rev(&self) -> p::Rev {
        let n = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        p::Rev(Arc::from(format!("rev-{n}").as_str()))
    }

    fn make_bead(&self, id: &p::Id, body: &p::CreateBody, rev: p::Rev) -> p::Representation {
        p::Representation::Bead {
            id: p::ResourceId { scope: p::Scope::This, id: id.clone(), rev: Some(rev) },
            kind: body.kind.clone(),
            r#type: body.r#type.clone(),
            created_at: p::Timestamp(Arc::from("2026-11-13T00:00:00Z")),
            properties: body.properties.clone(),
            metadata: body.metadata.clone(),
            provenance: p::Provenance {
                principals: vec![],
                inception: p::Inception::Create,
                committed_at: p::Timestamp(Arc::from("2026-11-13T00:00:00Z")),
                message: None,
                previous_revision: None,
            },
        }
    }

    async fn write(&self, id: p::Id, body: p::CreateBody) -> p::BdpResult<p::ResourceId> {
        let rev = self.next_rev();
        let rep = self.make_bead(&id, &body, rev.clone());
        self.store.lock().await.insert(id.0.to_string(), rep);
        // Write return IS the pinned ref — rev = the minted revision.
        let reference = p::ResourceId { scope: p::Scope::This, id, rev: Some(rev.clone()) };
        let mut res = p::BdpResult::ok(reference);
        res.protocol.rev = Some(rev);
        res
    }
}

impl BdpScope for StubScope {
    fn capabilities(&self) -> Vec<p::PrimitiveCapabilities> {
        use p::*;
        // What the stub actually implements below: get/create/put/delete/apply + list. NOT patch —
        // so a faithful client must not advertise patch (the old hardcoded RemoteScope wrongly did).
        vec![
            PrimitiveCapabilities::Get(GetCaps { selector: false }),
            PrimitiveCapabilities::Create(CreateCaps { server_allocates_id: true, client_proposed_id: true }),
            PrimitiveCapabilities::Put(PutCaps {}),
            PrimitiveCapabilities::Delete(DeleteCaps { if_match: false }),
            PrimitiveCapabilities::Apply(ApplyCaps { max_writes: None, acyclicity: false }),
            // list is now forwarded over the wire, so RemoteScope re-advertises it.
            PrimitiveCapabilities::List(ListCaps::default()),
            // An op the SERVER implements but RemoteScope does NOT forward — must be dropped by the
            // client's intersection (proving RemoteScope advertises only what it can serve).
            PrimitiveCapabilities::Changes(ChangesCaps::default()),
        ]
    }

    async fn get(
        &self,
        r: &p::ResourceId,
        _selector: Option<&p::Selector>,
    ) -> Result<p::BdpResult<p::Representation>, p::BdpError> {
        let store = self.store.lock().await;
        match store.get(&r.id.0.to_string()) {
            Some(rep) => Ok(p::BdpResult::ok(rep.clone())),
            None => Err(p::BdpError::NotFound(r.clone())),
        }
    }

    async fn create(
        &self,
        id: Option<p::Id>,
        body: p::CreateBody,
    ) -> Result<p::BdpResult<p::ResourceId>, p::BdpError> {
        let id = id.unwrap_or_else(|| p::Id(Arc::from(format!("auto-{}", self.next_rev().0).as_str())));
        if self.store.lock().await.contains_key(&id.0.to_string()) {
            // create-fail-if-exists is an EXISTENCE conflict (Lydia §71), NOT a declared Types
            // constraint — so AlreadyExists, not Conflict/constraint-violation.
            return Err(p::BdpError::AlreadyExists(p::ResourceId::head(p::Scope::This, id)));
        }
        Ok(self.write(id, body).await)
    }

    async fn put(
        &self,
        target: p::ResourceId,
        body: p::CreateBody,
    ) -> Result<p::BdpResult<p::ResourceId>, p::BdpError> {
        Ok(self.write(target.id, body).await)
    }

    async fn delete(
        &self,
        target: p::ResourceId,
        _if_rev: Option<p::Rev>,
    ) -> Result<p::BdpResult<p::ResourceId>, p::BdpError> {
        self.store.lock().await.remove(&target.id.0.to_string());
        let rev = self.next_rev();
        let reference = p::ResourceId { scope: p::Scope::This, id: target.id, rev: Some(rev.clone()) };
        let mut res = p::BdpResult::ok(reference);
        res.protocol.rev = Some(rev);
        Ok(res)
    }

    async fn list(
        &self,
        _filter: &p::ListFilter,
        _page: p::Page,
    ) -> Result<p::BdpResult<Vec<p::ResourceId>>, p::BdpError> {
        let store = self.store.lock().await;
        let refs = store.values().map(|r| r.id().clone()).collect();
        Ok(p::BdpResult::ok(refs))
    }

    // Implemented (an empty feed is a valid changefeed) so advertising Changes stays honest — it is
    // the op RemoteScope does NOT forward, used to prove the client drops non-forwarded caps.
    async fn changes(
        &self,
        _page: p::Page,
        _filter: Option<&p::ListFilter>,
        _selector: Option<&p::Selector>,
    ) -> Result<p::BdpResult<Vec<p::ChangeEvent>>, p::BdpError> {
        Ok(p::BdpResult::ok(vec![]))
    }

    async fn apply(
        &self,
        writes: &[p::Write],
    ) -> Result<p::BdpResult<Vec<p::ResourceId>>, p::BdpError> {
        let mut refs = Vec::new();
        for w in writes {
            let r = match w {
                p::Write::Create { id, body } => {
                    let id = id.clone().unwrap_or_else(|| {
                        p::Id(Arc::from(format!("auto-{}", self.next_rev().0).as_str()))
                    });
                    self.write(id, body.clone()).await.value.unwrap()
                }
                p::Write::Put { target, body } => {
                    self.write(target.id.clone(), body.clone()).await.value.unwrap()
                }
                p::Write::Patch { target, .. } => p::ResourceId {
                    scope: p::Scope::This,
                    id: target.id.clone(),
                    rev: Some(self.next_rev()),
                },
                p::Write::Delete { target, .. } => {
                    self.store.lock().await.remove(&target.id.0.to_string());
                    p::ResourceId { scope: p::Scope::This, id: target.id.clone(), rev: Some(self.next_rev()) }
                }
            };
            refs.push(r);
        }
        let mut res = p::BdpResult::ok(refs);
        // Envelope fields to prove the BDP-* header round-trip carries more than rev.
        res.protocol.transaction = Some(p::Transaction(Arc::from("txn-apply")));
        res.protocol.head = Some(true);
        Ok(res)
    }
}

// ---- helpers --------------------------------------------------------------------

fn body(kind: &str, props: &str) -> p::CreateBody {
    p::CreateBody {
        kind: p::Kind(Arc::from(kind)),
        r#type: p::ResourceId::head(p::Scope::This, p::Id(Arc::from("BeadType/task"))),
        properties: p::RawJson(Bytes::copy_from_slice(props.as_bytes())),
        metadata: p::RawJson(Bytes::new()),
    }
}

fn rid(id: &str) -> p::ResourceId {
    p::ResourceId::head(p::Scope::This, p::Id(Arc::from(id)))
}

// ---- the acceptance test --------------------------------------------------------

#[tokio::test]
async fn put_then_get_roundtrips_over_http() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = Server::new(StubScope::default()).with_public_base(format!("http://{addr}"));

    // Run the server loop and the client scenario concurrently on one task (no spawn → the
    // trait's non-Send async futures are fine); the scenario completes and drops the server.
    let scenario = async {
        // 0) CONNECT: RemoteScope fetches + proxies the backing scope's capabilities.
        let remote = RemoteScope::connect(addr.to_string()).await.expect("connect + proxy caps");

        // 1) PUT a bead, then GET it back — the core round-trip.
        let w = remote
            .put(rid("note-1"), body("task", r#"{"title":"hello","done":false}"#))
            .await
            .expect("put ok");
        let put_rev = w.protocol.rev.clone().expect("put returns a rev");
        // The write return IS the pinned ref: its id + minted rev, nothing more.
        let put_ref = w.value.as_ref().unwrap();
        assert_eq!(put_ref.id.0.as_ref(), "note-1");
        assert_eq!(put_ref.rev.as_ref().unwrap().0.as_ref(), put_rev.0.as_ref());

        let got = remote.get(&rid("note-1"), None).await.expect("get ok");
        let rep = got.value.expect("get has a value");
        match &rep {
            p::Representation::Bead { id, kind, properties, .. } => {
                assert_eq!(id.id.0.as_ref(), "note-1");
                assert_eq!(id.rev.as_ref().unwrap().0.as_ref(), put_rev.0.as_ref());
                assert_eq!(kind.0.as_ref(), "task");
                let v: serde_json::Value = serde_json::from_slice(&properties.0).unwrap();
                assert_eq!(v["title"], "hello");
                assert_eq!(v["done"], false);
            }
            other => panic!("expected a Bead, got {other:?}"),
        }

        // 2) Pinned GET at that exact revision still resolves.
        let pinned = p::ResourceId::pinned(p::Scope::This, p::Id(Arc::from("note-1")), put_rev.clone());
        let got2 = remote.get(&pinned, None).await.expect("pinned get ok");
        assert!(got2.value.is_some());

        // 3) CREATE a fresh bead (server allocates nothing here; client proposes the id).
        let c = remote
            .create(Some(p::Id(Arc::from("note-2"))), body("task", r#"{"title":"second"}"#))
            .await
            .expect("create ok");
        let c_ref = c.value.as_ref().unwrap();
        assert_eq!(c_ref.id.0.as_ref(), "note-2");
        assert!(c_ref.rev.is_some(), "create returns a pinned ref (minted rev)");

        // 3b) CREATE the SAME id again → AlreadyExists (Lydia §71): an existence conflict with its
        //     own code, NOT constraint-violation (which is for declared Types constraints only).
        let dup = remote.create(Some(p::Id(Arc::from("note-2"))), body("task", "{}")).await;
        assert!(matches!(dup, Err(p::BdpError::AlreadyExists(_))), "create-exists → AlreadyExists, got {dup:?}");

        // 4) GET a missing resource → NotFound maps back across the wire.
        let missing = remote.get(&rid("does-not-exist"), None).await;
        assert!(matches!(missing, Err(p::BdpError::NotFound(_))), "got {missing:?}");

        // 5) DELETE then GET → gone.
        remote.delete(rid("note-1"), None).await.expect("delete ok");
        let after = remote.get(&rid("note-1"), None).await;
        assert!(matches!(after, Err(p::BdpError::NotFound(_))), "got {after:?}");

        // 6) APPLY a write-set over the `:verb` custom-method route, and assert the BDP-*
        //    envelope round-trips (transaction + head come back, not just rev).
        let writes = vec![
            p::Write::Create {
                id: Some(p::Id(Arc::from("note-3"))),
                body: body("task", r#"{"title":"third"}"#),
            },
            p::Write::Put { target: rid("note-4"), body: body("task", r#"{"title":"fourth"}"#) },
        ];
        let applied = remote.apply(&writes).await.expect("apply ok");
        let refs = applied.value.as_ref().expect("apply returns refs");
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].id.0.as_ref(), "note-3");
        assert!(refs[0].rev.is_some(), "apply returns pinned refs");
        // Envelope via BDP-Transaction / BDP-Head headers:
        assert_eq!(applied.protocol.transaction.as_ref().unwrap().0.as_ref(), "txn-apply");
        assert_eq!(applied.protocol.head, Some(true));
        // The applied bead is really there.
        let g3 = remote.get(&rid("note-3"), None).await.expect("get note-3");
        assert!(g3.value.is_some());

        // 7) Ratified binding details on a raw create: ETag carries the rev (no BDP-Rev), and
        //    Location is ABSOLUTE (the server was given its public base URL).
        let host = addr.to_string();
        let raw = bdp_protocol::http::send(bdp_protocol::http::Outgoing {
            method: "POST",
            host: &host,
            target: "/",
            headers: vec![("content-type".into(), "application/json".into())],
            body: br#"{"kind":"task","type":{"id":"BeadType/task"}}"#.to_vec(),
        })
        .await
        .expect("raw create");
        assert_eq!(raw.status, 201);
        let loc = raw.header_value("location").expect("Location header");
        assert!(loc.starts_with("http://"), "absolute Location, got {loc}");
        assert!(raw.header_value("etag").is_some(), "ETag carries rev");
        assert!(raw.header_value("bdp-rev").is_none(), "BDP-Rev dropped (redundant with ETag)");

        // 8) CAPABILITY PROXYING (Donna's advertised⟹implemented ruling). RemoteScope advertises
        //    the backing scope's REAL caps, not a hardcoded guess.
        let caps = remote.capabilities();
        let has = |pred: fn(&p::PrimitiveCapabilities) -> bool| caps.iter().any(pred);
        // forwarded ops the stub advertises come through:
        assert!(has(|c| matches!(c, p::PrimitiveCapabilities::Get(_))), "caps: {caps:?}");
        assert!(has(|c| matches!(c, p::PrimitiveCapabilities::Create(_))));
        assert!(has(|c| matches!(c, p::PrimitiveCapabilities::Put(_))));
        assert!(has(|c| matches!(c, p::PrimitiveCapabilities::Delete(_))));
        assert!(has(|c| matches!(c, p::PrimitiveCapabilities::Apply(_))));
        // list is now forwarded over the wire, so it IS re-advertised.
        assert!(has(|c| matches!(c, p::PrimitiveCapabilities::List(_))), "list is forwarded, so advertised");
        // Finding #2: the stub does NOT implement patch, so RemoteScope must NOT advertise it
        // (the old hardcoded cap set wrongly claimed patch → 501 on an advertised op).
        assert!(!has(|c| matches!(c, p::PrimitiveCapabilities::Patch(_))), "must not advertise unimplemented patch");
        // The server advertises `changes`, but RemoteScope does not forward it, so it must not
        // re-advertise it — advertised⟹implemented applied to the client.
        assert!(!has(|c| matches!(c, p::PrimitiveCapabilities::Changes(_))), "must not advertise an op it can't forward");

        // 9) LIST over the wire — the transport-coverage gap Connie flagged. The stub returns its
        //    stored resources; the refs round-trip through RemoteScope::list.
        let listed = remote.list(&p::ListFilter::default(), p::Page::default()).await.expect("list ok");
        let ids: std::collections::HashSet<String> =
            listed.value.unwrap_or_default().iter().map(|r| r.id.0.to_string()).collect();
        // note-3/note-4 were created via apply earlier and not deleted; note-1 was deleted.
        assert!(ids.contains("note-3") && ids.contains("note-4"), "list returned {ids:?}");
        assert!(!ids.contains("note-1"), "deleted note-1 absent from list: {ids:?}");
    };

    tokio::select! {
        r = server.serve(listener) => { r.unwrap(); }
        _ = scenario => {}
    }
}

// ---- Finding #1: an UNVERSIONED scope's flag must survive to the client -----------

#[derive(Default)]
struct UnversionedStub {
    store: Mutex<HashMap<String, p::Representation>>,
}

impl BdpScope for UnversionedStub {
    fn capabilities(&self) -> Vec<p::PrimitiveCapabilities> {
        use p::*;
        // No revision identity: rev is None everywhere. The Unversioned flag is the only signal
        // the client has that unpinned refs are EXPECTED (not a bug).
        vec![
            PrimitiveCapabilities::Get(GetCaps { selector: false }),
            PrimitiveCapabilities::Put(PutCaps {}),
            PrimitiveCapabilities::Unversioned(UnversionedCaps {}),
        ]
    }

    async fn get(
        &self,
        r: &p::ResourceId,
        _selector: Option<&p::Selector>,
    ) -> Result<p::BdpResult<p::Representation>, p::BdpError> {
        let store = self.store.lock().await;
        match store.get(&r.id.0.to_string()) {
            Some(rep) => Ok(p::BdpResult::ok(rep.clone())),
            None => Err(p::BdpError::NotFound(r.clone())),
        }
    }

    async fn put(
        &self,
        target: p::ResourceId,
        body: p::CreateBody,
    ) -> Result<p::BdpResult<p::ResourceId>, p::BdpError> {
        // Unpinned (rev = None) everywhere — the defining property of an unversioned scope.
        let rep = p::Representation::Bead {
            id: p::ResourceId { scope: p::Scope::This, id: target.id.clone(), rev: None },
            kind: body.kind.clone(),
            r#type: body.r#type.clone(),
            created_at: p::Timestamp(Arc::from("2026-11-13T00:00:00Z")),
            properties: body.properties.clone(),
            metadata: body.metadata.clone(),
            provenance: p::Provenance {
                principals: vec![],
                inception: p::Inception::Create,
                committed_at: p::Timestamp(Arc::from("2026-11-13T00:00:00Z")),
                message: None,
                previous_revision: None,
            },
        };
        self.store.lock().await.insert(target.id.0.to_string(), rep);
        Ok(p::BdpResult::ok(p::ResourceId { scope: p::Scope::This, id: target.id, rev: None }))
    }
}

#[tokio::test]
async fn unversioned_capability_proxies_over_http() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = Server::new(UnversionedStub::default());

    let scenario = async {
        let remote = RemoteScope::connect(addr.to_string()).await.expect("connect + proxy caps");

        // Finding #1: the Unversioned flag survives server → wire → client.
        let caps = remote.capabilities();
        assert!(
            caps.iter().any(|c| matches!(c, p::PrimitiveCapabilities::Unversioned(_))),
            "Unversioned flag lost over the wire: {caps:?}"
        );
        assert!(caps.iter().any(|c| matches!(c, p::PrimitiveCapabilities::Get(_))));
        assert!(caps.iter().any(|c| matches!(c, p::PrimitiveCapabilities::Put(_))));
        // The stub has no create/patch/delete/apply → the client must not advertise them.
        assert!(!caps.iter().any(|c| matches!(c, p::PrimitiveCapabilities::Create(_))));
        assert!(!caps.iter().any(|c| matches!(c, p::PrimitiveCapabilities::Delete(_))));

        // And the unpinned ref really comes back unpinned (rev = None), consistent with the flag.
        let w = remote.put(rid("u-1"), body("task", r#"{"x":1}"#)).await.expect("put ok");
        assert!(w.value.as_ref().unwrap().rev.is_none(), "unversioned write ref must be unpinned");
        let got = remote.get(&rid("u-1"), None).await.expect("get ok");
        match got.value.expect("value") {
            p::Representation::Bead { id, .. } => assert!(id.rev.is_none(), "unversioned get ref must be unpinned"),
            other => panic!("expected Bead, got {other:?}"),
        }

        // Finding 4/3: an op the backing scope does NOT support (this stub is get/put-only) returns
        // the not_implemented SIGNAL over the wire — Ok(not_implemented), not Err(Backend). RemoteScope
        // IS a BdpScope, so it mirrors the trait default rather than leaking a 501 as a transport error.
        let c = remote.create(Some(p::Id(Arc::from("nope"))), body("task", "{}")).await;
        assert!(matches!(c, Ok(ref r) if r.not_implemented), "unsupported create must decode to not_implemented, got {c:?}");
        let ap = remote.apply(&[]).await;
        assert!(matches!(ap, Ok(ref r) if r.not_implemented), "unsupported apply must decode to not_implemented, got {ap:?}");
        let d = remote.delete(rid("u-1"), None).await;
        assert!(matches!(d, Ok(ref r) if r.not_implemented), "unsupported delete must decode to not_implemented, got {d:?}");
    };

    tokio::select! {
        r = server.serve(listener) => { r.unwrap(); }
        _ = scenario => {}
    }
}

// ---- Over-limit: an ADVERTISED op refusing an over-limit request → LimitExceeded ------

#[derive(Default)]
struct LimitStub;

impl BdpScope for LimitStub {
    fn capabilities(&self) -> Vec<p::PrimitiveCapabilities> {
        use p::*;
        // apply + list are advertised, each bounded (maxWrites=1 / maxLimit=1).
        vec![
            PrimitiveCapabilities::Get(GetCaps { selector: false }),
            PrimitiveCapabilities::Apply(ApplyCaps { max_writes: Some(1), acyclicity: false }),
            PrimitiveCapabilities::List(ListCaps { max_limit: Some(1), ..Default::default() }),
        ]
    }

    async fn get(
        &self,
        r: &p::ResourceId,
        _selector: Option<&p::Selector>,
    ) -> Result<p::BdpResult<p::Representation>, p::BdpError> {
        Err(p::BdpError::NotFound(r.clone()))
    }

    async fn list(
        &self,
        _filter: &p::ListFilter,
        page: p::Page,
    ) -> Result<p::BdpResult<Vec<p::ResourceId>>, p::BdpError> {
        if page.limit.unwrap_or(0) > 1 {
            // Advertised op, request past advertised maxLimit → over-limit (Connie's list case).
            return Err(p::BdpError::LimitExceeded {
                capability: "list".into(),
                limit: "maxLimit".into(),
                detail: format!("limit {} > advertised maxLimit 1", page.limit.unwrap()),
            });
        }
        Ok(p::BdpResult::ok(vec![]))
    }

    async fn apply(
        &self,
        writes: &[p::Write],
    ) -> Result<p::BdpResult<Vec<p::ResourceId>>, p::BdpError> {
        if writes.len() > 1 {
            // Advertised op, request past advertised maxWrites → over-limit, NOT not_implemented.
            return Err(p::BdpError::LimitExceeded {
                capability: "apply".into(),
                limit: "maxWrites".into(),
                detail: format!("{} writes > advertised maxWrites 1", writes.len()),
            });
        }
        Ok(p::BdpResult::ok(vec![]))
    }
}

#[tokio::test]
async fn over_limit_maps_to_limit_exceeded_over_http() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = Server::new(LimitStub::default());

    let scenario = async {
        let remote = RemoteScope::connect(addr.to_string()).await.expect("connect");

        // apply is advertised (so NOT absent), but two writes exceed the advertised maxWrites=1 →
        // server answers 422 limit-exceeded; the client decodes it to LimitExceeded with the
        // structured bound, NOT to not_implemented (501) or a generic Backend error.
        let writes = vec![
            p::Write::Put { target: rid("a"), body: body("task", "{}") },
            p::Write::Put { target: rid("b"), body: body("task", "{}") },
        ];
        match remote.apply(&writes).await {
            Err(p::BdpError::LimitExceeded { capability, limit, detail }) => {
                assert_eq!(capability, "apply");
                assert_eq!(limit, "maxWrites");
                assert!(detail.contains("maxWrites"), "structured detail carried through: {detail}");
            }
            other => panic!("expected LimitExceeded, got {other:?}"),
        }

        // A within-limit request (one write) is NOT refused — the op exists and the request fits.
        let ok = remote.apply(&[p::Write::Put { target: rid("a"), body: body("task", "{}") }]).await;
        assert!(ok.is_ok() && !ok.as_ref().unwrap().not_implemented, "within-limit apply must succeed: {ok:?}");

        // LIST over-limit over the wire (Connie's case): a limit past the advertised maxLimit on an
        // advertised op → limit-exceeded, now exercisable on the Protocol column, not just Direct.
        let over = remote.list(&p::ListFilter::default(), p::Page { limit: Some(2), ..Default::default() }).await;
        match over {
            Err(p::BdpError::LimitExceeded { capability, limit, .. }) => {
                assert_eq!(capability, "list");
                assert_eq!(limit, "maxLimit");
            }
            other => panic!("expected list LimitExceeded, got {other:?}"),
        }
        // Within maxLimit succeeds.
        let okl = remote.list(&p::ListFilter::default(), p::Page { limit: Some(1), ..Default::default() }).await;
        assert!(okl.is_ok() && !okl.as_ref().unwrap().not_implemented, "within-limit list must succeed: {okl:?}");
    };

    tokio::select! {
        r = server.serve(listener) => { r.unwrap(); }
        _ = scenario => {}
    }
}

// ---- aliases capability: resolve a name → the stored target ref (resource-model.md §65) --------

struct AliasStub {
    aliases: HashMap<String, p::ResourceId>,
}

impl AliasStub {
    fn new() -> Self {
        let mut aliases = HashMap::new();
        // A stored target that is PINNED (its own pinning must be honored → target@rev) ...
        aliases.insert(
            "current".to_string(),
            p::ResourceId::pinned(p::Scope::This, p::Id(Arc::from("doc-1")), p::Rev(Arc::from("rev-7"))),
        );
        // ... and one that is UNPINNED (→ latest, rev None).
        aliases.insert("head".to_string(), p::ResourceId::head(p::Scope::This, p::Id(Arc::from("doc-1"))));
        Self { aliases }
    }
}

impl BdpScope for AliasStub {
    fn capabilities(&self) -> Vec<p::PrimitiveCapabilities> {
        use p::*;
        vec![
            PrimitiveCapabilities::Get(GetCaps { selector: false }),
            PrimitiveCapabilities::Aliases(AliasesCaps { indexed: true }),
        ]
    }

    async fn get(
        &self,
        r: &p::ResourceId,
        _selector: Option<&p::Selector>,
    ) -> Result<p::BdpResult<p::Representation>, p::BdpError> {
        Err(p::BdpError::NotFound(r.clone())) // get is not the focus here
    }

    async fn resolve_alias(&self, name: &str) -> Result<p::BdpResult<p::ResourceId>, p::BdpError> {
        match self.aliases.get(name) {
            Some(target) => Ok(p::BdpResult::ok(target.clone())), // stored ref, pinning intact
            None => Err(p::BdpError::NotFound(p::ResourceId::head(p::Scope::This, p::Id(Arc::from(name))))),
        }
    }
}

#[tokio::test]
async fn resolve_alias_over_http() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = Server::new(AliasStub::new());

    let scenario = async {
        let remote = RemoteScope::connect(addr.to_string()).await.expect("connect");

        // The aliases capability is proxied (with its indexed hint).
        let caps = remote.capabilities();
        let aliases = caps.iter().find_map(|c| match c {
            p::PrimitiveCapabilities::Aliases(a) => Some(a),
            _ => None,
        });
        assert!(matches!(aliases, Some(a) if a.indexed), "aliases cap must proxy: {caps:?}");

        // A PINNED stored target resolves to target@rev — the stored ref's own pinning is honored.
        let r = remote.resolve_alias("current").await.expect("resolve ok");
        let t = r.value.expect("a target ref");
        assert_eq!(t.id.0.as_ref(), "doc-1");
        assert_eq!(t.rev.as_ref().expect("pinned target keeps its rev").0.as_ref(), "rev-7");

        // An UNPINNED stored target resolves to latest (rev None).
        let h = remote.resolve_alias("head").await.expect("resolve ok");
        assert!(h.value.unwrap().rev.is_none(), "unpinned target stays unpinned");

        // A missing name → NotFound maps back across the wire (the op IS advertised, name absent).
        let m = remote.resolve_alias("nope").await;
        assert!(matches!(m, Err(p::BdpError::NotFound(_))), "got {m:?}");
    };

    tokio::select! {
        r = server.serve(listener) => { r.unwrap(); }
        _ = scenario => {}
    }
}
