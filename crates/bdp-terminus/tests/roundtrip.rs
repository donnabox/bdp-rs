//! Verified get/put round-trip for the terminus-store-backed `BdpScope` spike.

use std::sync::Arc;

use bdp_primitives::{
    BdpScope, ChangeContent, ChangeOp, CreateBody, Id, Kind, Page, RawJson, Representation,
    ResourceId, Scope,
};
use bdp_terminus::TerminusScope;

fn cb(kind: &str, type_id: &str, props: &str, meta: &str) -> CreateBody {
    CreateBody {
        kind: Kind(Arc::from(kind)),
        r#type: ResourceId::head(Scope::This, Id(Arc::from(type_id))),
        properties: RawJson(props.as_bytes().to_vec().into()),
        metadata: RawJson(meta.as_bytes().to_vec().into()),
    }
}

fn rid(id: &str) -> ResourceId {
    ResourceId::head(Scope::This, Id(Arc::from(id)))
}

#[tokio::test]
async fn put_then_get_roundtrips() {
    let dir = tempfile::tempdir().unwrap();
    let scope = TerminusScope::open(dir.path());

    let body = cb(
        "issue",
        "BeadType:issue",
        // `owner` is a ref: a BARE ResourceId `{scope?, id, rev?}` (BDP §80 — no `$ref` wrapper).
        r#"{"status":"open","prio":3,"owner":{"id":"person:ada"}}"#,
        r#"{"author":"ada"}"#,
    );
    // Write return is now the pinned ref (rev = minted revision); create-vs-update
    // moved to ChangeEvent.op on the changefeed.
    let wref = scope.put(rid("issue:1"), body.clone()).await.unwrap().value.unwrap();
    assert_eq!(&*wref.id.0, "issue:1");
    assert!(wref.rev.is_some(), "put returns the pinned ref with a minted rev");

    let got = scope.get(&rid("issue:1"), None).await.unwrap();
    match got.value.unwrap() {
        Representation::Bead {
            kind,
            r#type,
            properties,
            metadata,
            id,
            ..
        } => {
            assert_eq!(kind, Kind(Arc::from("issue")));
            assert_eq!(&*r#type.id.0, "BeadType:issue");
            assert_eq!(properties.0, body.properties.0, "properties round-trip lossless");
            assert_eq!(metadata.0, body.metadata.0, "metadata round-trip lossless");
            assert!(id.rev.is_some(), "get reports the rev it read at");
        }
        other => panic!("expected a bead, got {other:?}"),
    }
}

#[tokio::test]
async fn put_is_full_state_upsert_and_bumps_rev() {
    let dir = tempfile::tempdir().unwrap();
    let scope = TerminusScope::open(dir.path());

    let r1 = scope
        .put(rid("issue:2"), cb("issue", "BeadType:issue", r#"{"status":"open"}"#, "{}"))
        .await
        .unwrap()
        .value
        .unwrap();
    let rev1 = r1.rev.clone().unwrap();

    let r2 = scope
        .put(rid("issue:2"), cb("issue", "BeadType:issue", r#"{"status":"closed"}"#, "{}"))
        .await
        .unwrap()
        .value
        .unwrap();
    let rev2 = r2.rev.clone().unwrap();
    assert_ne!(rev1, rev2, "each put commits a new layer => new rev");

    // Head reflects the latest state.
    let head = scope.get(&rid("issue:2"), None).await.unwrap().value.unwrap();
    if let Representation::Bead { properties, .. } = head {
        assert_eq!(properties.0, Bytes_of(r#"{"status":"closed"}"#));
    } else {
        panic!("expected bead");
    }

    // Stale prop edges from the first revision must not survive the full-state put.
    // (Nothing to assert at the surface yet — traversal isn't exposed — but the
    // upsert removed the old triples; covered by the properties check above.)

    // NATIVE TIME-TRAVEL: pinning rev1 reads the *old* state from that layer.
    let old = ResourceId::pinned(Scope::This, Id(Arc::from("issue:2")), rev1);
    let past = scope.get(&old, None).await.unwrap().value.unwrap();
    if let Representation::Bead { properties, .. } = past {
        assert_eq!(
            properties.0,
            Bytes_of(r#"{"status":"open"}"#),
            "pinned-rev get time-travels to the first revision"
        );
    } else {
        panic!("expected bead");
    }
}

#[tokio::test]
async fn get_missing_is_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let scope = TerminusScope::open(dir.path());
    // empty graph
    let err = scope.get(&rid("nope"), None).await.unwrap_err();
    assert!(matches!(err, bdp_primitives::BdpError::NotFound(_)));

    // graph exists but subject absent
    scope
        .put(rid("exists"), cb("note", "BeadType:note", "{}", "{}"))
        .await
        .unwrap();
    let err = scope.get(&rid("absent"), None).await.unwrap_err();
    assert!(matches!(err, bdp_primitives::BdpError::NotFound(_)));
}

#[tokio::test]
async fn persists_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    {
        let scope = TerminusScope::open(dir.path());
        scope
            .put(rid("persist:1"), cb("note", "BeadType:note", r#"{"n":1}"#, "{}"))
            .await
            .unwrap();
    }
    // Reopen a fresh handle on the same directory.
    let scope = TerminusScope::open(dir.path());
    let got = scope.get(&rid("persist:1"), None).await.unwrap().value.unwrap();
    if let Representation::Bead { properties, .. } = got {
        assert_eq!(properties.0, Bytes_of(r#"{"n":1}"#));
    } else {
        panic!("expected bead");
    }
}

#[tokio::test]
async fn changefeed_replays_the_layer_chain_in_commit_order() {
    let dir = tempfile::tempdir().unwrap();
    let scope = TerminusScope::open(dir.path());

    // Three puts = three layers in the chain.
    scope.put(rid("x"), cb("task", "BeadType:task", r#"{"n":1}"#, "{}")).await.unwrap(); // create x
    scope.put(rid("x"), cb("task", "BeadType:task", r#"{"n":2}"#, "{}")).await.unwrap(); // update x
    scope.put(rid("y"), cb("task", "BeadType:task", "{}", "{}")).await.unwrap(); // create y

    let res = scope.changes(Page::default(), None, None).await.unwrap();
    let events = res.value.unwrap();

    // The layer chain replays in commit order, one event per layer.
    assert_eq!(events.len(), 3);
    let ops: Vec<ChangeOp> = events.iter().map(|e| e.op).collect();
    assert_eq!(ops, vec![ChangeOp::Create, ChangeOp::Update, ChangeOp::Create]);
    let subjects: Vec<&str> = events.iter().map(|e| &*e.subject.id.0).collect();
    assert_eq!(subjects, vec!["x", "x", "y"]);
    assert!(
        events[0].ordinal.0 < events[1].ordinal.0 && events[1].ordinal.0 < events[2].ordinal.0,
        "ordinals strictly increasing"
    );

    // create/update carry the post-image AT that revision; the event's subject.rev is the
    // layer that committed it, and a pinned get at that rev returns the same state.
    match &events[1].content {
        Some(ChangeContent::Full {
            representation: Representation::Bead { properties, .. },
        }) => assert_eq!(properties.0, Bytes_of(r#"{"n":2}"#), "update carries its post-image"),
        _ => panic!("expected Full post-image on the update event"),
    }
    let rev = events[1].subject.rev.clone().unwrap();
    let at_rev = scope
        .get(&ResourceId::pinned(Scope::This, Id(Arc::from("x")), rev), None)
        .await
        .unwrap()
        .value
        .unwrap();
    if let Representation::Bead { properties, .. } = at_rev {
        assert_eq!(properties.0, Bytes_of(r#"{"n":2}"#));
    } else {
        panic!("expected bead");
    }

    // Cursor + head at the live edge; resuming past it yields nothing new.
    assert!(res.protocol.cursor.is_some());
    assert_eq!(res.protocol.head, Some(true));
    let resumed = scope
        .changes(Page { after: res.protocol.cursor.clone(), ..Default::default() }, None, None)
        .await
        .unwrap();
    assert!(resumed.value.unwrap().is_empty(), "resume after head is empty");
    assert_eq!(resumed.protocol.head, Some(true));

    // `limit` windows the feed; resuming after the window returns the remainder.
    let win = scope
        .changes(Page { limit: Some(2), ..Default::default() }, None, None)
        .await
        .unwrap();
    assert_eq!(win.value.unwrap().len(), 2);
    assert_eq!(win.protocol.head, Some(false), "a truncated window hasn't reached head");
    let rest = scope
        .changes(Page { after: win.protocol.cursor.clone(), ..Default::default() }, None, None)
        .await
        .unwrap();
    let rest = rest.value.unwrap();
    assert_eq!(rest.len(), 1);
    assert_eq!(&*rest[0].subject.id.0, "y");
}

#[tokio::test]
async fn opens_at_a_nonexistent_path() {
    // Regression (surfaced via the bdp CLI opening a terminus store at a fresh path): opening
    // a store at a path whose parent dirs don't yet exist must work out of the box, not
    // fail on the first write with a "No such file or directory" backend error.
    let dir = tempfile::tempdir().unwrap();
    let fresh = dir.path().join("does/not/exist/yet");
    assert!(!fresh.exists());

    let scope = TerminusScope::open(&fresh);
    scope
        .put(rid("a"), cb("note", "BeadType:note", r#"{"ok":true}"#, "{}"))
        .await
        .expect("put at a fresh path should succeed");
    let got = scope.get(&rid("a"), None).await.unwrap().value.unwrap();
    if let Representation::Bead { properties, .. } = got {
        assert_eq!(properties.0, Bytes_of(r#"{"ok":true}"#));
    } else {
        panic!("expected bead");
    }
}

#[allow(non_snake_case)]
fn Bytes_of(s: &str) -> bytes::Bytes {
    bytes::Bytes::from(s.as_bytes().to_vec())
}
