//! Verified get/put round-trip for the terminus-store-backed `BdpScope` spike.

use std::sync::Arc;

use bdp_primitives::{
    BdpScope, ChangeOp, CreateBody, Id, Kind, RawJson, Representation, ResourceId, Scope,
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
        r#"{"status":"open","prio":3,"owner":{"$ref":{"id":"person:ada"}}}"#,
        r#"{"author":"ada"}"#,
    );
    let w = scope.put(rid("issue:1"), body.clone()).await.unwrap();
    let wr = w.value.unwrap();
    assert!(wr.created, "first put mints the bead");
    assert_eq!(wr.op, ChangeOp::Create);
    assert!(wr.reference.rev.is_some(), "put returns a minted rev");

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
    let rev1 = r1.reference.rev.clone().unwrap();

    let r2 = scope
        .put(rid("issue:2"), cb("issue", "BeadType:issue", r#"{"status":"closed"}"#, "{}"))
        .await
        .unwrap()
        .value
        .unwrap();
    assert!(!r2.created, "second put is an update, not a create");
    assert_eq!(r2.op, ChangeOp::Update);
    let rev2 = r2.reference.rev.clone().unwrap();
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

#[allow(non_snake_case)]
fn Bytes_of(s: &str) -> bytes::Bytes {
    bytes::Bytes::from(s.as_bytes().to_vec())
}
