//! bdp-dolt integration tests — against a REAL local Dolt repo (one per test, in a tempdir).
//! Mirrors the bdp-postgres suite so the Dolt backend is held to the same observable BDP semantics.
//! Requires the `dolt` binary on PATH (or `DOLT_BIN` set).

use bdp_dolt::{Direction, DoltScope};
use bdp_primitives::*;
use bytes::Bytes;

async fn scope() -> DoltScope {
    let dir = tempfile::tempdir().unwrap().keep();
    DoltScope::open(dir, "test-dolt").await.unwrap()
}

fn body(kind: &str, props: &str) -> CreateBody {
    CreateBody {
        kind: Kind(kind.into()),
        r#type: ResourceId::head(Scope::Named(ScopeName("types".into())), Id(kind.into())),
        properties: RawJson(Bytes::from(props.to_string())),
        metadata: RawJson::default(),
    }
}

/// A bead with a single `dependsOn` ref property.
fn dep(to: &str) -> CreateBody {
    body("Task", &format!(r#"{{"dependsOn":{{"id":"{to}"}}}}"#))
}

#[tokio::test]
async fn put_get_roundtrip() {
    let s = scope().await;
    let id = Id("t1".into());
    let w = s.put(ResourceId::head(Scope::This, id.clone()), body("Task", r#"{"status":"open"}"#)).await.unwrap();
    assert!(w.value.is_some() && !w.not_implemented);
    assert!(w.value.unwrap().rev.is_some(), "write returns a pinned ref (commit-hash rev)");
    match s.get(&ResourceId::head(Scope::This, id.clone()), None).await.unwrap().value.unwrap() {
        Representation::Bead { kind, properties, .. } => {
            assert_eq!(kind.0.as_ref(), "Task");
            assert!(String::from_utf8_lossy(&properties.0).contains("open"));
        }
        _ => panic!("expected a bead"),
    }
}

#[tokio::test]
async fn create_allocates_id_then_resolves() {
    let s = scope().await;
    let reference = s.create(None, body("Task", "{}")).await.unwrap().value.unwrap();
    assert!(!reference.id.0.is_empty());
    let got = s.get(&ResourceId::head(Scope::This, reference.id.clone()), None).await.unwrap();
    assert!(matches!(got.value, Some(Representation::Bead { .. })));
}

#[tokio::test]
async fn create_dup_id_rejected() {
    let s = scope().await;
    s.create(Some(Id("c1".into())), body("Task", "{}")).await.unwrap();
    let r = s.create(Some(Id("c1".into())), body("Task", "{}")).await;
    // Existence conflict (Lydia §72): a distinct 409 `already-exists`, not Unprocessable.
    assert!(matches!(r, Err(BdpError::AlreadyExists(_))), "got {r:?}");
}

#[tokio::test]
async fn delete_then_erased() {
    let s = scope().await;
    let id = Id("d1".into());
    s.put(ResourceId::head(Scope::This, id.clone()), body("Task", "{}")).await.unwrap();
    s.delete(ResourceId::head(Scope::This, id.clone()), None).await.unwrap();
    // Dolt's current table drops the row; Erased is recovered from native history.
    let got = s.get(&ResourceId::head(Scope::This, id.clone()), None).await;
    assert!(matches!(got, Err(BdpError::Erased { .. })), "got {got:?}");
}

#[tokio::test]
async fn get_never_existed_is_notfound() {
    let s = scope().await;
    let got = s.get(&ResourceId::head(Scope::This, Id("ghost".into())), None).await;
    assert!(matches!(got, Err(BdpError::NotFound(_))), "got {got:?}");
}

#[tokio::test]
async fn resolve_batch_present_absent_erased() {
    let s = scope().await;
    let present = Id("r-present".into());
    let erased = Id("r-erased".into());
    s.put(ResourceId::head(Scope::This, present.clone()), body("Task", r#"{"status":"open"}"#)).await.unwrap();
    s.put(ResourceId::head(Scope::This, erased.clone()), body("Task", "{}")).await.unwrap();
    s.delete(ResourceId::head(Scope::This, erased.clone()), None).await.unwrap();
    let refs = vec![
        ResourceId::head(Scope::This, present.clone()),
        ResourceId::head(Scope::This, Id("r-missing".into())),
        ResourceId::head(Scope::This, erased.clone()),
    ];
    let v = s.resolve(&refs, None).await.unwrap().value.unwrap();
    assert_eq!(v.len(), 3);
    assert!(matches!(v[0], ResolvedRepresentation::Present(Representation::Bead { .. })), "got {:?}", v[0]);
    assert!(matches!(v[1], ResolvedRepresentation::Absent), "got {:?}", v[1]);
    assert!(matches!(v[2], ResolvedRepresentation::Erased(_)), "got {:?}", v[2]);
}

#[tokio::test]
async fn apply_is_atomic() {
    let s = scope().await;
    let good = Id("a-good".into());
    let dup = Id("a-dup".into());
    s.put(ResourceId::head(Scope::This, dup.clone()), body("Task", "{}")).await.unwrap();
    let writes = vec![
        Write::Put { target: ResourceId::head(Scope::This, good.clone()), body: body("Task", "{}") },
        Write::Create { id: Some(dup.clone()), body: body("Task", "{}") },
    ];
    let r = s.apply(&writes).await;
    assert!(r.is_err(), "apply should fail on the duplicate create");
    let got = s.get(&ResourceId::head(Scope::This, good.clone()), None).await;
    assert!(matches!(got, Err(BdpError::NotFound(_))), "rolled back; got {got:?}");
}

#[tokio::test]
async fn apply_create_then_patch_in_one_set() {
    let s = scope().await;
    let id = Id("combo".into());
    let patch = JsonPatch(RawJson(Bytes::from(
        r#"[{"op":"replace","path":"/properties/status","value":"closed"}]"#.as_bytes().to_vec(),
    )));
    let writes = vec![
        Write::Create { id: Some(id.clone()), body: body("Task", r#"{"status":"open"}"#) },
        Write::Patch { target: ResourceId::head(Scope::This, id.clone()), patch, if_rev: None },
    ];
    let rs = s.apply(&writes).await.unwrap().value.unwrap();
    assert_eq!(rs.len(), 2);
    match s.get(&ResourceId::head(Scope::This, id.clone()), None).await.unwrap().value.unwrap() {
        Representation::Bead { properties, .. } => {
            assert!(String::from_utf8_lossy(&properties.0).contains("closed"), "in-set overlay applied");
        }
        _ => panic!("expected a bead"),
    }
}

#[tokio::test]
async fn patch_applies_delta_bumps_rev_keeps_kind() {
    let s = scope().await;
    let id = Id("p1".into());
    let r0 = s.put(ResourceId::head(Scope::This, id.clone()), body("Task", r#"{"status":"open","n":1}"#)).await.unwrap().value.unwrap();
    let rev0 = r0.rev.clone().unwrap();
    let patch = JsonPatch(RawJson(Bytes::from(
        r#"[{"op":"replace","path":"/properties/status","value":"closed"},{"op":"add","path":"/properties/assignee","value":"ada"}]"#.as_bytes().to_vec(),
    )));
    let r1 = s.patch(ResourceId::head(Scope::This, id.clone()), patch, None).await.unwrap().value.unwrap();
    assert_ne!(r1.rev.unwrap().0.as_ref(), rev0.0.as_ref(), "patch mints a new rev");
    match s.get(&ResourceId::head(Scope::This, id.clone()), None).await.unwrap().value.unwrap() {
        Representation::Bead { kind, properties, .. } => {
            assert_eq!(kind.0.as_ref(), "Task", "kind carries over");
            let p = String::from_utf8_lossy(&properties.0);
            assert!(p.contains("closed") && p.contains("ada") && p.contains(r#""n""#), "delta applied: {p}");
        }
        _ => panic!("expected a bead"),
    }
}

#[tokio::test]
async fn patch_if_rev_guards() {
    let s = scope().await;
    let id = Id("p2".into());
    s.put(ResourceId::head(Scope::This, id.clone()), body("Task", r#"{"n":1}"#)).await.unwrap();
    let patch = JsonPatch(RawJson(Bytes::from(r#"[{"op":"replace","path":"/properties/n","value":2}]"#.as_bytes().to_vec())));
    let r = s.patch(ResourceId::head(Scope::This, id.clone()), patch, Some(Rev("stale-rev".into()))).await;
    assert!(matches!(r, Err(BdpError::RevisionMismatch { .. })), "got {r:?}");
}

#[tokio::test]
async fn delete_if_rev_guards() {
    let s = scope().await;
    let id = Id("d2".into());
    s.put(ResourceId::head(Scope::This, id.clone()), body("Task", "{}")).await.unwrap();
    let r = s.delete(ResourceId::head(Scope::This, id.clone()), Some(Rev("stale".into()))).await;
    assert!(matches!(r, Err(BdpError::RevisionMismatch { .. })), "got {r:?}");
}

#[tokio::test]
async fn patch_if_rev_matches_current() {
    let s = scope().await;
    let id = Id("p3".into());
    let r0 = s.put(ResourceId::head(Scope::This, id.clone()), body("Task", r#"{"n":1}"#)).await.unwrap().value.unwrap();
    let cur = r0.rev.clone().unwrap();
    let patch = JsonPatch(RawJson(Bytes::from(r#"[{"op":"replace","path":"/properties/n","value":2}]"#.as_bytes().to_vec())));
    let r = s.patch(ResourceId::head(Scope::This, id.clone()), patch, Some(cur)).await;
    assert!(r.is_ok(), "matching if_rev should pass; got {r:?}");
}

// ---- revision / time-travel (native) ----

#[tokio::test]
async fn pinned_get_time_travels() {
    let s = scope().await;
    let id = Id("tt".into());
    let r0 = s.put(ResourceId::head(Scope::This, id.clone()), body("Task", r#"{"status":"open"}"#)).await.unwrap().value.unwrap();
    let rev0 = r0.rev.clone().unwrap();
    s.put(ResourceId::head(Scope::This, id.clone()), body("Task", r#"{"status":"closed"}"#)).await.unwrap();
    // current head = closed
    match s.get(&ResourceId::head(Scope::This, id.clone()), None).await.unwrap().value.unwrap() {
        Representation::Bead { properties, .. } => assert!(String::from_utf8_lossy(&properties.0).contains("closed")),
        _ => panic!(),
    }
    // pinned at rev0 = open (native AS OF)
    match s.get(&ResourceId::pinned(Scope::This, id.clone(), rev0), None).await.unwrap().value.unwrap() {
        Representation::Bead { properties, .. } => assert!(String::from_utf8_lossy(&properties.0).contains("open"), "time-travel"),
        _ => panic!(),
    }
}

// ---- list ----

#[tokio::test]
async fn list_empty_and_compare() {
    let s = scope().await;
    s.put(ResourceId::head(Scope::This, Id("a".into())), body("Task", r#"{"status":"open"}"#)).await.unwrap();
    s.put(ResourceId::head(Scope::This, Id("b".into())), body("Task", r#"{"status":"closed"}"#)).await.unwrap();
    s.put(ResourceId::head(Scope::This, Id("c".into())), body("Task", r#"{"status":"open"}"#)).await.unwrap();
    let all = s.list(&ListFilter::default(), Page::default()).await.unwrap().value.unwrap();
    assert_eq!(all.len(), 3);
    assert!(all.iter().all(|r| r.rev.is_some()), "list returns pinned refs");
    let f = ListFilter(vec![ListCondition::Compare {
        field: FieldPath(vec!["properties".into(), "status".into()]),
        op: CompareOp::Eq,
        value: RawJson(Bytes::from(r#""open""#.to_string())),
    }]);
    let open: Vec<String> = s.list(&f, Page::default()).await.unwrap().value.unwrap().iter().map(|r| r.id.0.to_string()).collect();
    assert_eq!(open, vec!["a".to_string(), "c".to_string()]);
}

#[tokio::test]
async fn list_has_missing_type_limit() {
    let s = scope().await;
    s.put(ResourceId::head(Scope::This, Id("x".into())), body("Task", r#"{"assignee":"kai"}"#)).await.unwrap();
    s.put(ResourceId::head(Scope::This, Id("y".into())), body("Bug", "{}")).await.unwrap();
    let ids = |v: Vec<ResourceId>| v.iter().map(|r| r.id.0.to_string()).collect::<Vec<_>>();
    let has = ListFilter(vec![ListCondition::Has { field: FieldPath(vec!["properties".into(), "assignee".into()]) }]);
    assert_eq!(ids(s.list(&has, Page::default()).await.unwrap().value.unwrap()), vec!["x".to_string()]);
    let missing = ListFilter(vec![ListCondition::Missing { field: FieldPath(vec!["properties".into(), "assignee".into()]) }]);
    assert_eq!(ids(s.list(&missing, Page::default()).await.unwrap().value.unwrap()), vec!["y".to_string()]);
    let is_bug = ListFilter(vec![ListCondition::IsType { r#type: RelativeId("Bug".into()), exact: false }]);
    assert_eq!(ids(s.list(&is_bug, Page::default()).await.unwrap().value.unwrap()), vec!["y".to_string()]);
    let limited = s.list(&ListFilter::default(), Page { limit: Some(1), ..Default::default() }).await.unwrap().value.unwrap();
    assert_eq!(limited.len(), 1);
}

#[tokio::test]
async fn list_unadvertised_condition_is_limit_exceeded() {
    let s = scope().await;
    s.put(ResourceId::head(Scope::This, Id("a".into())), body("Task", r#"{"tags":["x"]}"#)).await.unwrap();
    // dolt advertises Compare/Matches/Has/Missing/IsType — NOT Contains. A Contains condition is
    // within the advertised `list` op but exceeds its advertised condition set -> over-limit
    // (LimitExceeded), not not_implemented and not a generic Unprocessable. Mirrors pg.
    let filter = ListFilter(vec![ListCondition::Contains {
        field: FieldPath(vec!["properties".into(), "tags".into()]),
        value: RawJson(Bytes::from(b"\"x\"".to_vec())),
    }]);
    let r = s.list(&filter, Page::default()).await;
    // Moved to 400 `invalid-parameter` with the rest of the advertised-false family (ea2495c6 + ae703386).
    // UNVERIFIED BY ANY BUILD: `bdp-dolt` does not compile at this head for reasons predating this
    // change (it implements an older `BdpScope` — missing `scope_capabilities`, three-arg `put`),
    // which is why the workspace test command excludes it. Changed for consistency so the crate
    // does not carry the old register when someone revives it.
    match &r {
        Err(BdpError::InvalidParameter { param, .. }) => assert_eq!(param, "where"),
        other => panic!("unadvertised condition kind -> InvalidParameter; got {other:?}"),
    }
}

// ---- changes: the changefeed, from native history ----

#[tokio::test]
async fn changes_reads_native_history() {
    let s = scope().await;
    s.put(ResourceId::head(Scope::This, Id("x".into())), body("Task", r#"{"n":1}"#)).await.unwrap(); // create
    s.put(ResourceId::head(Scope::This, Id("x".into())), body("Task", r#"{"n":2}"#)).await.unwrap(); // update
    s.put(ResourceId::head(Scope::This, Id("y".into())), body("Task", "{}")).await.unwrap(); // create
    s.delete(ResourceId::head(Scope::This, Id("y".into())), None).await.unwrap(); // delete

    let res = s.changes(Page::default(), None, None).await.unwrap();
    let events = res.value.unwrap();
    assert_eq!(events.len(), 4, "got {:?}", events.iter().map(|e| (e.ordinal.0, e.op)).collect::<Vec<_>>());
    let ops: Vec<ChangeOp> = events.iter().map(|e| e.op).collect();
    assert_eq!(ops, vec![ChangeOp::Create, ChangeOp::Update, ChangeOp::Create, ChangeOp::Delete]);
    // ordinals monotonic
    assert!(events.windows(2).all(|w| w[0].ordinal.0 < w[1].ordinal.0));
    // create carries a full post-image with native provenance; delete carries top-level provenance, no body
    match &events[0].content {
        Some(ChangeContent::Full { .. }) => {}
        other => panic!("expected full post-image, got {other:?}"),
    }
    let del = events.last().unwrap();
    assert!(del.content.is_none() && del.provenance.is_some());
    // native commit metadata populated the changefeed (the terminus gap, closed)
    assert!(!events[0].at.0.is_empty(), "committed_at from dolt_log");
    // cursor + head; resuming after it yields nothing new
    assert!(res.protocol.cursor.is_some() && res.protocol.head == Some(true));
    let resumed = s.changes(Page { after: res.protocol.cursor.clone(), ..Default::default() }, None, None).await.unwrap();
    assert!(resumed.value.unwrap().is_empty());
}

// ---- graph capability: edge derivation + acyclicity on write + walk ----

#[tokio::test]
async fn edges_derived_from_ref_property() {
    let s = scope().await;
    s.put(ResourceId::head(Scope::This, Id("A".into())), dep("B")).await.unwrap();
    let edges = s.edges_from("A").await.unwrap();
    assert_eq!(edges, vec![("dependsOn".to_string(), "B".to_string(), "dependsOn".to_string())]);
}

#[tokio::test]
async fn self_loop_rejected_and_rolled_back() {
    let s = scope().await;
    let r = s.put(ResourceId::head(Scope::This, Id("X".into())), dep("X")).await;
    assert!(matches!(r, Err(BdpError::Conflict(ConstraintViolation::Cycle { .. }))), "got {r:?}");
    // the write rolled back (DOLT_RESET): X was never committed
    let got = s.get(&ResourceId::head(Scope::This, Id("X".into())), None).await;
    assert!(matches!(got, Err(BdpError::NotFound(_))), "got {got:?}");
}

#[tokio::test]
async fn cycle_rejected_and_rolled_back() {
    let s = scope().await;
    s.put(ResourceId::head(Scope::This, Id("A".into())), dep("B")).await.unwrap();
    s.put(ResourceId::head(Scope::This, Id("B".into())), dep("C")).await.unwrap();
    s.put(ResourceId::head(Scope::This, Id("C".into())), body("Task", "{}")).await.unwrap();
    // C -> A would close A -> B -> C -> A
    let r = s.put(ResourceId::head(Scope::This, Id("C".into())), dep("A")).await;
    assert!(matches!(r, Err(BdpError::Conflict(ConstraintViolation::Cycle { .. }))), "got {r:?}");
    // C's failed write rolled back: no edge from C, and C's prior (edge-free) state stands
    assert!(s.edges_from("C").await.unwrap().is_empty());
    assert!(matches!(s.get(&ResourceId::head(Scope::This, Id("C".into())), None).await, Ok(_)));
}

#[tokio::test]
async fn walk_forward_reverse_and_depth() {
    let s = scope().await;
    // chain a -> b -> c -> d (each dependsOn the next)
    for (id, to) in [("a", "b"), ("b", "c"), ("c", "d")] {
        s.put(ResourceId::head(Scope::This, Id(id.into())), dep(to)).await.unwrap();
    }
    s.put(ResourceId::head(Scope::This, Id("d".into())), body("Task", "{}")).await.unwrap();
    let sorted = |mut v: Vec<ResourceId>| {
        v.sort_by(|a, b| a.id.0.cmp(&b.id.0));
        v.iter().map(|r| r.id.0.to_string()).collect::<Vec<_>>()
    };
    let a = ResourceId::head(Scope::This, Id("a".into()));
    let d = ResourceId::head(Scope::This, Id("d".into()));
    // forward transitive closure from a -> b, c, d
    assert_eq!(sorted(s.walk(&a, Some("dependsOn"), None, Direction::Forward, None).await.unwrap()), vec!["b", "c", "d"]);
    // forward depth 1 from a -> b only
    assert_eq!(sorted(s.walk(&a, Some("dependsOn"), None, Direction::Forward, Some(1)).await.unwrap()), vec!["b"]);
    // reverse from d (what leads to d) -> a, b, c
    assert_eq!(sorted(s.walk(&d, Some("dependsOn"), None, Direction::Reverse, None).await.unwrap()), vec!["a", "b", "c"]);
}

#[tokio::test]
async fn delete_drops_edges() {
    let s = scope().await;
    s.put(ResourceId::head(Scope::This, Id("A".into())), dep("B")).await.unwrap();
    assert!(!s.edges_from("A").await.unwrap().is_empty());
    s.delete(ResourceId::head(Scope::This, Id("A".into())), None).await.unwrap();
    assert!(s.edges_from("A").await.unwrap().is_empty(), "tombstone drops the holder's edges");
}

#[tokio::test]
async fn advertises_acyclicity() {
    let s = scope().await;
    let acyclic = s.capabilities().iter().any(|c| matches!(c, PrimitiveCapabilities::Apply(a) if a.acyclicity));
    assert!(acyclic, "Apply{{acyclicity:true}} must be advertised now the check is real");
}

// ---- honesty: unadvertised primitives answer not_implemented ----

#[tokio::test]
async fn unadvertised_ops_are_not_implemented() {
    let s = scope().await;
    // evaluate / call / export / import / pull are not advertised → must answer not_implemented.
    assert!(s.evaluate(Expr::BdpText("x")).await.unwrap().not_implemented);
    assert!(s.export(&ListFilter::default(), None, false, Page::default()).await.unwrap().not_implemented);
    assert!(s.import(&[], ImportStrategy::SetCurrent).await.unwrap().not_implemented);
}

// ---- ref-property with special chars survives SQL escaping ----

#[tokio::test]
async fn escaping_survives_quotes_and_backslashes() {
    let s = scope().await;
    let id = Id("esc".into());
    let props = r#"{"note":"it's a \"quote\" and a \\ backslash"}"#;
    s.put(ResourceId::head(Scope::This, id.clone()), body("Task", props)).await.unwrap();
    match s.get(&ResourceId::head(Scope::This, id.clone()), None).await.unwrap().value.unwrap() {
        Representation::Bead { properties, .. } => {
            let p = String::from_utf8_lossy(&properties.0);
            assert!(p.contains("quote") && p.contains("backslash"), "round-trip through SQL: {p}");
        }
        _ => panic!(),
    }
}
