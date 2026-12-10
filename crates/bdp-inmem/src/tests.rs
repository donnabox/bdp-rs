//! In-crate tests for the in-memory backend. No external deps — every test builds a fresh
//! `InMemScope` and runs instantly. Mirrors the pg suite (same behaviors), plus in-mem-specific
//! cases: full-history time-travel, per-scope volatility, and the Ephemeral storage class.

use super::*;

/// A v0.2.3 write envelope: `type` is the type PATH, `authority` names who defines it, and the
/// payload goes in `body` (pre-0.2.3 these were `kind` / a type-ref `type` / `properties`).
fn body(kind: &str, props: &str) -> CreateBody {
    CreateBody {
        authority: Some(ResourceId::head(Scope::Named(ScopeName("types".into())), Id(kind.into()))),
        r#type: Kind(kind.into()),
        body: RawJson(Bytes::from(props.to_string())),
        metadata: None,
    }
}

fn scope() -> InMemScope {
    InMemScope::new(format!("test-{}", Uuid::new_v4()))
}

fn ids(v: Vec<ResourceId>) -> Vec<String> {
    v.iter().map(|r| r.id.0.to_string()).collect()
}

/// The same projection for a page of REPRESENTATIONS, which is what `list` returns as of bdp#487.
/// `ids` stays for `walk`, which really does yield refs — one helper taking both would have to be
/// generic over "has an id somewhere inside", and the two shapes are worth telling apart at a
/// glance in an assertion.
fn rep_ids(v: Vec<Resource>) -> Vec<String> {
    v.iter().map(|r| r.id.id.0.to_string()).collect()
}

#[tokio::test]
async fn put_get_roundtrip() {
    let s = scope();
    let id = Id("t1".into());
    let w = s.put(ResourceId::head(Scope::This, id.clone()), body("Task", r#"{"status":"open"}"#), Guards::default()).await.unwrap();
    assert!(w.value.is_some() && !w.not_implemented);
    assert!(w.value.unwrap().rev.is_some(), "write returns a pinned ref (minted rev)");
    let got = s.get(&ResourceId::head(Scope::This, id.clone()), None).await.unwrap();
    match got.value.unwrap() {
        Resource { r#type: kind, body: properties, .. } => {
            assert_eq!(kind.0.as_ref(), "Task");
            assert!(String::from_utf8_lossy(&properties.0).contains("open"));
        }
    }
}

#[tokio::test]
async fn create_allocates_id_then_resolves() {
    let s = scope();
    let w = s.create(None, body("Task", "{}")).await.unwrap();
    let reference = w.value.unwrap();
    assert!(!reference.id.0.is_empty(), "server allocated a non-empty id");
    let got = s.get(&ResourceId::head(Scope::This, reference.id.clone()), None).await.unwrap();
    assert!(matches!(got.value, Some(Resource { .. })));
}

#[tokio::test]
async fn create_existing_id_is_already_exists() {
    let s = scope();
    let id = Id("dup".into());
    s.create(Some(RequestedId::Exact(id.clone())), body("Task", "{}")).await.unwrap();
    let again = s.create(Some(RequestedId::Exact(id.clone())), body("Task", "{}")).await;
    assert!(matches!(again, Err(BdpError::IdentityTaken(_))), "re-create same id -> AlreadyExists; got {again:?}");
}

#[tokio::test]
async fn delete_then_erased() {
    let s = scope();
    let id = Id("d1".into());
    s.put(ResourceId::head(Scope::This, id.clone()), body("Task", "{}"), Guards::default()).await.unwrap();
    s.delete(ResourceId::head(Scope::This, id.clone()), Guards::default()).await.unwrap();
    let got = s.get(&ResourceId::head(Scope::This, id.clone()), None).await;
    assert!(matches!(got, Err(BdpError::Erased { .. })), "got {got:?}");
}

/// 0.2.3: DELETION IS TERMINAL, and the 409/410 SPLIT on `put` turns on the GUARD, not the
/// operation. Every `put` is id-rooted, so rooting cannot discriminate: a BARE put TARGETS the
/// resource, so a retired target is `Erased` (410) — the same answer `get` gives; a put under
/// `ifAbsent` CLAIMS the name, so a spent id is `IdentityTaken` (409), as a `create` collision is.
/// Either way the identity is never revived, which is what this backend did wrong pre-0.2.3.
#[tokio::test]
async fn put_after_delete_splits_410_from_409_on_the_guard() {
    let s = scope();
    let id = Id("rev1".into());
    s.put(ResourceId::head(Scope::This, id.clone()), body("Task", r#"{"n":1}"#), Guards::default()).await.unwrap();
    s.delete(ResourceId::head(Scope::This, id.clone()), Guards::default()).await.unwrap();
    // BARE put over the tombstone: the resource is gone, so 410.
    let bare = s.put(ResourceId::head(Scope::This, id.clone()), body("Task", r#"{"n":2}"#), Guards::default()).await;
    assert!(matches!(bare, Err(BdpError::Erased { .. })), "bare put over a tombstone is Erased; got {bare:?}");
    // The SAME write under `ifAbsent` claims the name instead, so it is id-taken, not gone.
    let claiming = s.put(ResourceId::head(Scope::This, id.clone()), body("Task", r#"{"n":2}"#), Guards::if_absent()).await;
    assert!(
        matches!(claiming, Err(BdpError::IdentityTaken(_))),
        "put under ifAbsent over a spent id is IdentityTaken; got {claiming:?}"
    );
    // still retired, and distinguishable from a never-used id (410 vs 404).
    let read = s.get(&ResourceId::head(Scope::This, id.clone()), None).await;
    assert!(matches!(read, Err(BdpError::Erased { .. })), "stays a tombstone; got {read:?}");
    let missing = s.get(&ResourceId::head(Scope::This, Id("never-used".into())), None).await;
    assert!(matches!(missing, Err(BdpError::NotFound(_))), "unused id is 404; got {missing:?}");
}

/// 0.2.3: `create` over a RETIRED id is the same fault as a create collision — one id-taken handler.
#[tokio::test]
async fn create_over_retired_id_is_identity_taken() {
    let s = scope();
    let id = Id("gone".into());
    s.put(ResourceId::head(Scope::This, id.clone()), body("Task", "{}"), Guards::default()).await.unwrap();
    s.delete(ResourceId::head(Scope::This, id.clone()), Guards::default()).await.unwrap();
    let got = s.create(Some(RequestedId::Exact(id.clone())), body("Task", "{}")).await;
    assert!(matches!(got, Err(BdpError::IdentityTaken(_))), "got {got:?}");
}

/// 0.2.3 guard: `ifAbsent` (`If-None-Match: *`) is create-if-absent, and a live resource faults with
/// the SAME code as a create collision. It is put-only — patch/delete refuse it.
#[tokio::test]
async fn if_absent_guard_is_create_if_absent_and_put_only() {
    let s = scope();
    let id = Id("ia".into());
    let t = || ResourceId::head(Scope::This, id.clone());
    // nothing there → the guarded put applies
    s.put(t(), body("Task", r#"{"n":1}"#), Guards::if_absent()).await.unwrap();
    // now occupied → same fault as a create collision
    let got = s.put(t(), body("Task", r#"{"n":2}"#), Guards::if_absent()).await;
    assert!(matches!(got, Err(BdpError::IdentityTaken(_))), "got {got:?}");
    // put-only
    let p = JsonPatch(RawJson(Bytes::from(r#"[]"#.as_bytes().to_vec())));
    assert!(s.patch(t(), p, Guards::if_absent()).await.is_err(), "ifAbsent is refused on patch");
    assert!(s.delete(t(), Guards::if_absent()).await.is_err(), "ifAbsent is refused on delete");
}

/// 0.2.3 guard: `precondition` is a STATE guard in the same flat-AND `Filter` grammar `list` uses —
/// the write applies only if the current resource satisfies it, else `PreconditionFailed` (412) and
/// NO change is made.
#[tokio::test]
async fn precondition_state_guard_gates_the_write() {
    let s = scope();
    let id = Id("pc".into());
    let t = || ResourceId::head(Scope::This, id.clone());
    s.put(t(), body("Task", r#"{"status":"open"}"#), Guards::default()).await.unwrap();
    let guard = |want: &str| Guards {
        precondition: Some(Filter(vec![ListCondition::Compare {
            // ROOTED, as core.lumen:1281 requires. This read `["status"]` and passed only
            // because the old fall-through reinterpreted a non-root first segment as
            // body-relative — so this test was exercising the non-conformant path, and the
            // new validation caught it. It is the only unrooted path in the tree.
            field: FieldPath(vec!["body".into(), "status".into()]),
            op: CompareOp::Eq,
            value: RawJson(Bytes::from(format!("\"{want}\""))),
        }])),
        ..Default::default()
    };
    // guard holds → applies
    s.put(t(), body("Task", r#"{"status":"closed"}"#), guard("open")).await.unwrap();
    // guard no longer holds → 412, and the resource is untouched
    let got = s.put(t(), body("Task", r#"{"status":"reopened"}"#), guard("open")).await;
    assert!(matches!(got, Err(BdpError::PreconditionFailed { .. })), "got {got:?}");
    let now = s.get(&t(), None).await.unwrap().value.unwrap();
    assert!(String::from_utf8_lossy(&now.body.0).contains("closed"), "no change on a failed guard");
}

/// A relationship RESOURCE: its body carries the structural source/target pair, which is the only
/// thing that distinguishes a relationship (core.lumen §rel).
fn rel(kind: &str, source: &str, target: &str) -> CreateBody {
    CreateBody {
        authority: Some(ResourceId::head(Scope::Named(ScopeName("types".into())), Id(kind.into()))),
        r#type: Kind(kind.into()),
        body: RawJson(Bytes::from(format!(
            r#"{{"source":{{"id":"{source}"}},"target":{{"id":"{target}"}}}}"#
        ))),
        metadata: None,
    }
}

/// 0.2.3 REL-AS-RESOURCE. A relationship resource contributes ONE adjacency row whose tail is its
/// `source` and whose head is its `target`, so a single-hop pivot is the relationship step. Kept
/// identical to the pg case on purpose: these two backends must not diverge on graph semantics.
#[tokio::test]
async fn relationship_resource_yields_source_to_target_adjacency() {
    let s = scope();
    for (eid, kind, src, tgt) in [
        ("e1", "issue/blocks", "A", "B"),
        ("e2", "issue/blocks", "B", "C"),
        ("e3", "issue/relates", "A", "Z"),
    ] {
        s.put(ResourceId::head(Scope::This, Id(eid.into())), rel(kind, src, tgt), Guards::default())
            .await
            .unwrap();
    }
    // the adjacency's tail is the SOURCE, not the relationship resource
    let from_a = s.edges_from("A");
    assert!(
        from_a.iter().any(|(fp, to, fam)| fp == REL_FROMPROP && to == "B" && fam == "issue/blocks"),
        "A should have a source->target row to B; got {from_a:?}"
    );
    assert!(s.edges_from("e1").is_empty(), "the edge resource itself is not a tail");

    let a = ResourceId::head(Scope::This, Id("A".into()));
    assert_eq!(ids(s.walk(&a, None, Some("issue/blocks"), Direction::Forward, Some(1)).unwrap()), vec!["B"]);
    assert_eq!(ids(s.walk(&a, None, Some("issue/blocks"), Direction::Forward, None).unwrap()), vec!["B", "C"]);
    // the family scopes the walk — `relates` does not leak in
    assert_eq!(ids(s.walk(&a, None, Some("issue/relates"), Direction::Forward, None).unwrap()), vec!["Z"]);
    // reverse pivots target->source
    let c = ResourceId::head(Scope::This, Id("C".into()));
    let mut back = ids(s.walk(&c, None, Some("issue/blocks"), Direction::Reverse, None).unwrap());
    back.sort();
    assert_eq!(back, vec!["A", "B"], "reverse closure");
}

/// Retiring a STRUCTURAL endpoint cascades to the relationship bound to it — core.lumen §rel: "a
/// relationship never outlives a structural endpoint".
#[tokio::test]
async fn retiring_a_structural_endpoint_cascades_to_the_relationship() {
    let s = scope();
    // The endpoints must EXIST to be retired. This test used to delete a `B` that had never been
    // created, and passed only because a delete of a never-created id wrongly minted a tombstone and
    // ran the cascade — so it was asserting the cascade via a path a real store never takes. You
    // cannot retire what was never admitted.
    for e in ["A", "B"] {
        s.put(ResourceId::head(Scope::This, Id(e.into())), body("issue", "{}"), Guards::default())
            .await
            .unwrap();
    }
    s.put(ResourceId::head(Scope::This, Id("e1".into())), rel("issue/blocks", "A", "B"), Guards::default())
        .await
        .unwrap();
    assert_eq!(s.edges_from("A").len(), 1);
    // retire the TARGET endpoint: the relationship cannot outlive it
    s.delete(ResourceId::head(Scope::This, Id("B".into())), Guards::default()).await.unwrap();
    assert!(s.edges_from("A").is_empty(), "endpoint retirement cascaded");

    // retiring the relationship resource itself drops just its own row
    let s2 = scope();
    for e in ["P", "Q"] {
        s2.put(ResourceId::head(Scope::This, Id(e.into())), body("issue", "{}"), Guards::default())
            .await
            .unwrap();
    }
    s2.put(ResourceId::head(Scope::This, Id("e9".into())), rel("issue/blocks", "P", "Q"), Guards::default())
        .await
        .unwrap();
    assert_eq!(s2.edges_from("P").len(), 1);
    s2.delete(ResourceId::head(Scope::This, Id("e9".into())), Guards::default()).await.unwrap();
    assert!(s2.edges_from("P").is_empty(), "the relationship's own row is gone");
}

/// 0.2.3: patch is ROOT-ADDRESSED, so `/type` is mutable through it — and that is the only way it
/// moves (there is no distinct argument for it any more).
#[tokio::test]
async fn patch_can_retype_through_root_addressing() {
    let s = scope();
    let id = Id("rt".into());
    s.put(ResourceId::head(Scope::This, id.clone()), body("Task", "{}"), Guards::default()).await.unwrap();
    let patch = JsonPatch(RawJson(Bytes::from(
        r#"[{"op":"replace","path":"/type","value":"issue/bug"}]"#.as_bytes().to_vec(),
    )));
    s.patch(ResourceId::head(Scope::This, id.clone()), patch, Guards::default()).await.unwrap();
    let got = s.get(&ResourceId::head(Scope::This, id.clone()), None).await.unwrap().value.unwrap();
    assert_eq!(got.r#type.0.as_ref(), "issue/bug", "/type is patchable");
}

#[tokio::test]
async fn resolve_batch_present_absent_erased() {
    let s = scope();
    let present = Id("r-present".into());
    let erased = Id("r-erased".into());
    s.put(ResourceId::head(Scope::This, present.clone()), body("Task", r#"{"status":"open"}"#), Guards::default()).await.unwrap();
    s.put(ResourceId::head(Scope::This, erased.clone()), body("Task", "{}"), Guards::default()).await.unwrap();
    s.delete(ResourceId::head(Scope::This, erased.clone()), Guards::default()).await.unwrap();
    let refs = vec![
        ResourceId::head(Scope::This, present.clone()),
        ResourceId::head(Scope::This, Id("r-missing".into())),
        ResourceId::head(Scope::This, erased.clone()),
    ];
    let v = s.resolve(&refs, None).await.unwrap().value.unwrap();
    assert_eq!(v.len(), 3);
    assert!(matches!(v[0], ResolvedResource::Present(Resource { .. })), "present; got {:?}", v[0]);
    assert!(matches!(v[1], ResolvedResource::Absent), "absent; got {:?}", v[1]);
    assert!(matches!(v[2], ResolvedResource::Erased(_)), "erased; got {:?}", v[2]);
}

#[tokio::test]
async fn apply_is_atomic_and_rolls_back() {
    let s = scope();
    let good = Id("a-good".into());
    let dup = Id("a-dup".into());
    s.put(ResourceId::head(Scope::This, dup.clone()), body("Task", "{}"), Guards::default()).await.unwrap();
    // a write-set whose SECOND write fails (create of an existing id) must leave the first unwritten
    let writes = vec![
        Write::Put { target: ResourceId::head(Scope::This, good.clone()), body: body("Task", "{}"), guards: Guards::default() },
        Write::Create { requested: Some(RequestedId::Exact(dup.clone())), body: body("Task", "{}") },
    ];
    let r = s.apply(&writes).await;
    assert!(r.is_err(), "apply should fail on the duplicate create");
    let got = s.get(&ResourceId::head(Scope::This, good.clone()), None).await;
    assert!(matches!(got, Err(BdpError::NotFound(_))), "rolled back; got {got:?}");
    // the changefeed must not carry the rolled-back write either
    let ch = s.changes(Page::default(), None, None).await.unwrap().value.unwrap();
    assert_eq!(ch.len(), 1, "only the pre-existing dup put is in the log; the failed apply left nothing");
}

#[tokio::test]
async fn apply_multi_write_commits_together() {
    let s = scope();
    let writes = vec![
        Write::Create { requested: Some(RequestedId::Exact(Id("m1".into()))), body: body("Task", r#"{"n":1}"#) },
        Write::Create { requested: Some(RequestedId::Exact(Id("m2".into()))), body: body("Note", r#"{"n":2}"#) },
    ];
    let refs = s.apply(&writes).await.unwrap().value.unwrap();
    assert_eq!(refs.len(), 2);
    assert!(refs.iter().all(|r| r.rev.is_some()));
    assert_eq!(s.list(&Filter::default(), None, Page::default()).await.unwrap().value.unwrap().len(), 2);
}

#[tokio::test]
async fn patch_applies_delta_bumps_rev_keeps_kind() {
    let s = scope();
    let id = Id("p1".into());
    let r0 = s.put(ResourceId::head(Scope::This, id.clone()), body("Task", r#"{"status":"open","n":1}"#), Guards::default()).await.unwrap().value.unwrap();
    let rev0 = r0.rev.clone().unwrap();
    let patch = JsonPatch(RawJson(Bytes::from(
        r#"[{"op":"replace","path":"/body/status","value":"closed"},{"op":"add","path":"/body/assignee","value":"ada"}]"#.as_bytes().to_vec(),
    )));
    let r1 = s.patch(ResourceId::head(Scope::This, id.clone()), patch, Guards::default()).await.unwrap().value.unwrap();
    assert_ne!(r1.rev.unwrap().0.as_ref(), rev0.0.as_ref(), "patch mints a new rev");
    match s.get(&ResourceId::head(Scope::This, id.clone()), None).await.unwrap().value.unwrap() {
        Resource { r#type: kind, body: properties, .. } => {
            assert_eq!(kind.0.as_ref(), "Task", "kind carries over");
            let p = String::from_utf8_lossy(&properties.0);
            assert!(p.contains("closed") && p.contains("ada") && p.contains(r#""n""#), "delta applied, untouched field kept: {p}");
        }
    }
}

#[tokio::test]
async fn patch_if_rev_guards() {
    let s = scope();
    let id = Id("p2".into());
    s.put(ResourceId::head(Scope::This, id.clone()), body("Task", r#"{"n":1}"#), Guards::default()).await.unwrap();
    let patch = JsonPatch(RawJson(Bytes::from(r#"[{"op":"replace","path":"/body/n","value":2}]"#.as_bytes().to_vec())));
    let r = s.patch(ResourceId::head(Scope::This, id.clone()), patch, Guards::if_revision(Rev("stale-rev".into()))).await;
    assert!(matches!(r, Err(BdpError::RevisionMismatch { .. })), "stale if_rev must be rejected; got {r:?}");
}

#[tokio::test]
async fn patch_missing_is_not_found() {
    let s = scope();
    let patch = JsonPatch(RawJson(Bytes::from(r#"[{"op":"add","path":"/body/x","value":1}]"#.as_bytes().to_vec())));
    let r = s.patch(ResourceId::head(Scope::This, Id("ghost".into())), patch, Guards::default()).await;
    assert!(matches!(r, Err(BdpError::NotFound(_))), "patch of a never-created id -> NotFound; got {r:?}");
}

#[tokio::test]
async fn delete_if_rev_guards() {
    let s = scope();
    let id = Id("d2".into());
    s.put(ResourceId::head(Scope::This, id.clone()), body("Task", "{}"), Guards::default()).await.unwrap();
    let r = s.delete(ResourceId::head(Scope::This, id.clone()), Guards::if_revision(Rev("stale".into()))).await;
    assert!(matches!(r, Err(BdpError::RevisionMismatch { .. })), "stale if_rev on delete rejected; got {r:?}");
}

// --- in-mem showcase: full history in RAM => pinned-rev get is time-travel ---

#[tokio::test]
async fn pinned_rev_get_is_time_travel() {
    let s = scope();
    let id = Id("tt".into());
    let r0 = s.put(ResourceId::head(Scope::This, id.clone()), body("Task", r#"{"n":1}"#), Guards::default()).await.unwrap().value.unwrap();
    let rev0 = r0.rev.clone().unwrap();
    s.put(ResourceId::head(Scope::This, id.clone()), body("Task", r#"{"n":2}"#), Guards::default()).await.unwrap();
    // head reads the latest
    let head = s.get(&ResourceId::head(Scope::This, id.clone()), None).await.unwrap().value.unwrap();
    match head { Resource { body: properties, .. } => assert!(String::from_utf8_lossy(&properties.0).contains("2")) }
    // pinned to rev0 reads the OLD state
    let old = s.get(&ResourceId::pinned(Scope::This, id.clone(), rev0), None).await.unwrap().value.unwrap();
    match old { Resource { body: properties, .. } => assert!(String::from_utf8_lossy(&properties.0).contains('1') && !String::from_utf8_lossy(&properties.0).contains('2')) }
}

#[tokio::test]
async fn volatility_fresh_scope_is_empty_and_scopes_isolate() {
    let s1 = InMemScope::new("alpha");
    s1.put(ResourceId::head(Scope::This, Id("x".into())), body("Task", "{}"), Guards::default()).await.unwrap();
    assert_eq!(s1.list(&Filter::default(), None, Page::default()).await.unwrap().value.unwrap().len(), 1);
    // a separate scope (= a separate RAM store) sees nothing — ephemeral, local, isolated
    let s2 = InMemScope::new("beta");
    assert!(s2.list(&Filter::default(), None, Page::default()).await.unwrap().value.unwrap().is_empty());
    assert!(matches!(s2.get(&ResourceId::head(Scope::This, Id("x".into())), None).await, Err(BdpError::NotFound(_))));
}

#[tokio::test]
async fn storage_class_is_ephemeral() {
    let s = scope();
    assert_eq!(s.storage_class(), StorageClass::Ephemeral, "the in-memory scope advertises EPHEMERAL to discovery (§78)");
}

// --- list: flat-filter discovery over current state ---

#[tokio::test]
async fn list_empty_and_compare() {
    let s = scope();
    s.put(ResourceId::head(Scope::This, Id("a".into())), body("Task", r#"{"status":"open"}"#), Guards::default()).await.unwrap();
    s.put(ResourceId::head(Scope::This, Id("b".into())), body("Task", r#"{"status":"closed"}"#), Guards::default()).await.unwrap();
    s.put(ResourceId::head(Scope::This, Id("c".into())), body("Task", r#"{"status":"open"}"#), Guards::default()).await.unwrap();
    let all = s.list(&Filter::default(), None, Page::default()).await.unwrap().value.unwrap();
    assert_eq!(all.len(), 3);
    // `r.id.rev`, NOT `r.rev`: the item is a `Resource` now and its identity is nested. The
    // assertion is the same one and still worth making — a versioned scope pins what it lists, so
    // a caller can re-read exactly the revision it saw.
    assert!(
        all.iter().all(|r| r.id.rev.is_some()),
        "list returns pinned representations"
    );
    let f = Filter(vec![ListCondition::Compare {
        field: FieldPath(vec!["body".into(), "status".into()]),
        op: CompareOp::Eq,
        value: RawJson(Bytes::from(r#""open""#.to_string())),
    }]);
    assert_eq!(rep_ids(s.list(&f, None, Page::default()).await.unwrap().value.unwrap()), vec!["a".to_string(), "c".to_string()]);
}

#[tokio::test]
async fn list_excludes_deleted_and_shows_latest() {
    let s = scope();
    s.put(ResourceId::head(Scope::This, Id("a".into())), body("Task", r#"{"status":"open"}"#), Guards::default()).await.unwrap();
    s.put(ResourceId::head(Scope::This, Id("a".into())), body("Task", r#"{"status":"closed"}"#), Guards::default()).await.unwrap(); // update
    s.put(ResourceId::head(Scope::This, Id("b".into())), body("Task", "{}"), Guards::default()).await.unwrap();
    s.delete(ResourceId::head(Scope::This, Id("b".into())), Guards::default()).await.unwrap(); // tombstoned
    let open = Filter(vec![ListCondition::Compare {
        field: FieldPath(vec!["body".into(), "status".into()]),
        op: CompareOp::Eq,
        value: RawJson(Bytes::from(r#""closed""#.to_string())),
    }]);
    // a's latest is closed (matches); b is deleted (excluded)
    assert_eq!(rep_ids(s.list(&open, None, Page::default()).await.unwrap().value.unwrap()), vec!["a".to_string()]);
    assert_eq!(rep_ids(s.list(&Filter::default(), None, Page::default()).await.unwrap().value.unwrap()), vec!["a".to_string()]);
}

#[tokio::test]
async fn list_has_missing_matches_type_limit() {
    let s = scope();
    s.put(ResourceId::head(Scope::This, Id("x".into())), body("Task", r#"{"assignee":"kai","title":"Fix the Login"}"#), Guards::default()).await.unwrap();
    s.put(ResourceId::head(Scope::This, Id("y".into())), body("Bug", "{}"), Guards::default()).await.unwrap();
    let has = Filter(vec![ListCondition::Has { field: FieldPath(vec!["body".into(), "assignee".into()]) }]);
    assert_eq!(rep_ids(s.list(&has, None, Page::default()).await.unwrap().value.unwrap()), vec!["x".to_string()]);
    let missing = Filter(vec![ListCondition::Missing { field: FieldPath(vec!["body".into(), "assignee".into()]) }]);
    assert_eq!(rep_ids(s.list(&missing, None, Page::default()).await.unwrap().value.unwrap()), vec!["y".to_string()]);
    let is_bug = Filter(vec![ListCondition::IsType { r#type: RelativeId("Bug".into()), exact: false }]);
    assert_eq!(rep_ids(s.list(&is_bug, None, Page::default()).await.unwrap().value.unwrap()), vec!["y".to_string()]);
    // case-insensitive substring match
    let m = Filter(vec![ListCondition::Matches {
        field: FieldPath(vec!["body".into(), "title".into()]),
        pattern: "login".into(),
        using: MatchKind::Substring,
    }]);
    assert_eq!(rep_ids(s.list(&m, None, Page::default()).await.unwrap().value.unwrap()), vec!["x".to_string()]);
    let limited = s.list(&Filter::default(), None, Page { limit: Some(1), ..Default::default() }).await.unwrap().value.unwrap();
    assert_eq!(limited.len(), 1);
}

#[tokio::test]
async fn istype_subtype_prefix() {
    let s = scope();
    let n = 600usize;
    let mut writes = Vec::with_capacity(n);
    for i in 0..n {
        let kind = if i % 2 == 0 { "bead/issue/bug" } else { "bead/task" };
        writes.push(Write::Put { target: ResourceId::head(Scope::This, Id(format!("k{i}").into())), body: body(kind, "{}"), guards: Guards::default() });
    }
    s.apply(&writes).await.unwrap();
    let sub = Filter(vec![ListCondition::IsType { r#type: RelativeId("bead/issue".into()), exact: false }]);
    assert_eq!(s.list(&sub, None, Page::default()).await.unwrap().value.unwrap().len(), n / 2, "subtype prefix matched every bead/issue/*");
    let leaf = Filter(vec![ListCondition::IsType { r#type: RelativeId("bead/issue/bug".into()), exact: true }]);
    assert_eq!(s.list(&leaf, None, Page::default()).await.unwrap().value.unwrap().len(), n / 2, "exact leaf");
    let interior = Filter(vec![ListCondition::IsType { r#type: RelativeId("bead/issue".into()), exact: true }]);
    assert_eq!(s.list(&interior, None, Page::default()).await.unwrap().value.unwrap().len(), 0, "exact interior matches no stored bead");
}

#[tokio::test]
async fn list_unadvertised_condition_is_limit_exceeded() {
    let s = scope();
    s.put(ResourceId::head(Scope::This, Id("a".into())), body("Task", r#"{"tags":["x"]}"#), Guards::default()).await.unwrap();
    // in-mem advertises Compare/Matches/Has/Missing/IsType — NOT Contains. A Contains condition is
    // within the advertised `list` op but exceeds its advertised condition set → over-limit.
    let filter = Filter(vec![ListCondition::Contains {
        field: FieldPath(vec!["body".into(), "tags".into()]),
        value: RawJson(Bytes::from(b"\"x\"".to_vec())),
    }]);
    let r = s.list(&filter, None, Page::default()).await;
    // Asserts the PARAM, not just the variant: a refusal that arrives for some other reason
    // would have satisfied the old variant-only check. 400 `invalid-parameter` per ea2495c6 + ae703386.
    match &r {
        Err(BdpError::InvalidParameter { param, .. }) => assert_eq!(param, "where"),
        other => panic!("unadvertised condition kind -> InvalidParameter; got {other:?}"),
    }
}

// --- changes: the changefeed (the append-log tailed by a cursor) ---

/// `ExportCaps.selector: false` IS LOAD-BEARING, because NOTHING IN THIS WORKSPACE PROJECTS.
///
/// There is no projection function anywhere (`git grep` for one finds nothing), and every `get`
/// takes `_selector` underscore-bound and never reads it. So the honoured path does not exist —
/// only the refusal does, and the refusal is correct precisely because the advertisement is
/// `false`.
///
/// WHAT BREAKS IF SOMEONE FLIPS THE FLAG, and it is worse than a silent drop:
///   1. `reject_unsupported_selector` returns Ok, so the selector is accepted;
///   2. `export_projection` computes `projected` from `selector.is_some()` (primitives:705) —
///      PRESENCE, not projection — so the stream is labelled `partial: true`;
///   3. nothing projects, so the records are complete representations;
///   4. `reject_partial_restore` then refuses that stream as a restore source.
/// The result is an export that LIES about being projected and is rejected as a backup for it.
/// `export`'s own comment says an ignored `select` "would make the `partial` label assert a
/// projection that never happened" — the guard prevents that only while this value stays false.
///
/// So this asserts a CONFIGURATION, deliberately, and it is meant to fail the day someone
/// implements projection: read this note, then flip the flag. The question came up of whether this
/// `export` projects when the flag is true, after another backend was found forwarding a selector
/// into a `get` that discarded it. This one never takes that branch; this is what keeps it that way.
#[tokio::test]
async fn export_selector_stays_unadvertised_while_nothing_projects() {
    let caps = scope().capabilities();
    let ex = caps
        .iter()
        .find_map(|c| match c {
            PrimitiveCapabilities::Export(x) => Some(x),
            _ => None,
        })
        .expect("inmem advertises Export");
    assert!(
        !ex.selector,
        "ExportCaps.selector is advertised TRUE but nothing in this workspace projects: a \
         selector would be accepted, the stream labelled `partial: true` by presence alone, and \
         the unprojected result then refused as a restore source. Implement projection (and make \
         `get` read its selector) before advertising it."
    );
}

/// BOTH advertised-false options on the changefeed are REFUSED, not dropped.
///
/// `ChangesCaps` advertises `filter: false` AND `selector: false`. Only the selector was guarded;
/// `_filter` was underscore-bound and never read while the binding parsed `?where=` and passed it
/// (server.rs:392), so a caller's filter vanished and the answer was 200 with the whole feed —
/// rc2's named silent-failure class.
///
/// NOTHING IN THE SUITE CAUGHT IT. 230 tests and 513 grid cases were green across the drop, which
/// is why this test exists at the TRAIT: `Subject` is a blanket impl over `BdpScope`, so an
/// in-process caller is a supported path and a guard in the binding alone would leave the
/// guarantee transport-dependent.
#[tokio::test]
async fn changes_refuses_both_advertised_false_options() {
    let s = scope();
    s.put(ResourceId::head(Scope::This, Id("c1".into())), body("Task", r#"{"n":1}"#), Guards::default())
        .await
        .unwrap();

    // The advertisement this asserts against, read rather than assumed — if a scope ever
    // advertises either option true, this test must be revisited rather than silently inverted.
    let caps = s.capabilities();
    let ch = caps
        .iter()
        .find_map(|c| match c {
            PrimitiveCapabilities::Changes(x) => Some(x),
            _ => None,
        })
        .expect("inmem advertises Changes");
    assert!(!ch.filter, "this test is written for `filter: false`");
    assert!(!ch.selector, "this test is written for `selector: false`");

    let filter = Filter(vec![ListCondition::Has { field: FieldPath(vec!["body".into(), "n".into()]) }]);
    match s.changes(Page::default(), Some(&filter), None).await {
        Err(BdpError::InvalidParameter { param, .. }) => assert_eq!(param, "where"),
        other => panic!("a filter on an advertised `filter: false` changefeed must be refused, not dropped; got {other:?}"),
    }

    let sel = Selector(RawJson(Bytes::from_static(b"[\"/body\"]")));
    match s.changes(Page::default(), None, Some(&sel)).await {
        Err(BdpError::InvalidParameter { param, .. }) => assert_eq!(param, "select"),
        other => panic!("a selector must be refused; got {other:?}"),
    }

    // AND THE FEED STILL WORKS WITHOUT EITHER — a guard that refused everything would satisfy
    // both arms above while breaking the primitive.
    let ok = s.changes(Page::default(), None, None).await.expect("plain changes must work");
    assert!(!ok.value.unwrap_or_default().is_empty(), "the feed must still serve its events");
}

#[tokio::test]
async fn changes_reads_the_append_log() {
    let s = scope();
    s.put(ResourceId::head(Scope::This, Id("x".into())), body("Task", r#"{"n":1}"#), Guards::default()).await.unwrap(); // create
    s.put(ResourceId::head(Scope::This, Id("x".into())), body("Task", r#"{"n":2}"#), Guards::default()).await.unwrap(); // update
    s.put(ResourceId::head(Scope::This, Id("y".into())), body("Task", "{}"), Guards::default()).await.unwrap(); // create
    s.delete(ResourceId::head(Scope::This, Id("y".into())), Guards::default()).await.unwrap(); // delete

    let res = s.changes(Page::default(), None, None).await.unwrap();
    let events = res.value.unwrap();
    assert_eq!(events.len(), 4);
    let ops: Vec<ChangeOp> = events.iter().map(|e| e.op).collect();
    assert_eq!(ops, vec![ChangeOp::Create, ChangeOp::Update, ChangeOp::Create, ChangeOp::Delete]);
    assert!(matches!(events[0].content, Some(ChangeContent::Full { .. })), "create carries a full post-image");
    let del = events.last().unwrap();
    assert!(del.content.is_none() && del.provenance.is_some(), "delete carries top-level provenance, no body");
    assert!(res.protocol.cursor.is_some() && res.protocol.head == Some(true));
    // resuming after the cursor yields nothing new
    let resumed = s.changes(Page { after: res.protocol.cursor.clone(), ..Default::default() }, None, None).await.unwrap();
    assert!(resumed.value.unwrap().is_empty());
    assert_eq!(resumed.protocol.head, Some(true));
}

#[tokio::test]
async fn changes_paging_cursor_and_head() {
    let s = scope();
    for i in 0..5 {
        s.put(ResourceId::head(Scope::This, Id(format!("n{i}").into())), body("Task", "{}"), Guards::default()).await.unwrap();
    }
    // first page of 2: not caught up (head=false)
    let p1 = s.changes(Page { limit: Some(2), ..Default::default() }, None, None).await.unwrap();
    assert_eq!(p1.value.unwrap().len(), 2);
    assert_eq!(p1.protocol.head, Some(false), "more pending -> not at head");
    // resume
    let p2 = s.changes(Page { after: p1.protocol.cursor.clone(), limit: Some(10), ..Default::default() }, None, None).await.unwrap();
    assert_eq!(p2.value.unwrap().len(), 3);
    assert_eq!(p2.protocol.head, Some(true), "drained -> at head");
    // `from` an ordinal (inclusive)
    let fromq = s.changes(Page { from: Some(Ordinal(4)), ..Default::default() }, None, None).await.unwrap();
    assert_eq!(fromq.value.unwrap().len(), 2, "ordinals 4 and 5");
}

// --- export / import ---

#[tokio::test]
async fn export_import_roundtrip_set_current() {
    let a = scope();
    a.put(ResourceId::head(Scope::This, Id("x".into())), body("Task", r#"{"status":"open"}"#), Guards::default()).await.unwrap();
    a.put(ResourceId::head(Scope::This, Id("y".into())), body("Note", r#"{"text":"hi"}"#), Guards::default()).await.unwrap();

    let exp = a.export(&Filter::default(), None, false, Page::default()).await.unwrap().value.unwrap();
    assert!(matches!(exp.first(), Some(ExportRecord::Begin(_))), "starts with Begin");
    assert!(matches!(exp.last(), Some(ExportRecord::End(ExportEnd { count })) if *count == 2), "ends with End(2)");
    assert_eq!(exp.iter().filter(|r| matches!(r, ExportRecord::Record(_))).count(), 2);

    let b = scope();
    let rep = b.import(&exp, ImportStrategy::default()).await.unwrap();
    assert!(!rep.not_implemented, "import is offered");
    let ack = rep.value.expect("an ack");
    // THE ACK IS ASSERTED, not just its presence. `accepted_through` is the last PROCESSED record
    // and `complete` says the terminator was consumed, which together are what a resuming importer
    // reads; `rep.value.is_some()` was true of the old opaque report too and distinguished nothing.
    assert!(ack.complete, "a one-shot import returns an already-complete ack");
    assert_eq!(ack.accepted_through, Ordinal(2), "two records processed");
    assert_eq!(ack.tallies.imported, 2);
    assert_eq!(ack.tallies.skipped, 0);
    assert!(ack.tallies.conflicts.is_empty());
    assert_eq!(
        ack.results,
        vec![
            ImportResult::Accepted { ordinal: Ordinal(1) },
            ImportResult::Accepted { ordinal: Ordinal(2) },
        ],
        "one fate per offered record, in stream order"
    );

    assert_eq!(b.list(&Filter::default(), None, Page::default()).await.unwrap().value.unwrap().len(), 2, "both beads imported");
    match b.get(&ResourceId::head(Scope::This, Id("x".into())), None).await.unwrap().value.unwrap() {
        Resource { r#type: kind, body: properties, .. } => {
            assert_eq!(kind.0.as_ref(), "Task", "kind survived the round-trip");
            assert!(String::from_utf8_lossy(&properties.0).contains("open"), "properties survived");
        }
    }
}

#[tokio::test]
async fn export_revisions_includes_history() {
    let s = scope();
    let id = ResourceId::head(Scope::This, Id("h".into()));
    s.put(id.clone(), body("Task", r#"{"n":1}"#), Guards::default()).await.unwrap();
    s.put(id.clone(), body("Task", r#"{"n":2}"#), Guards::default()).await.unwrap();
    let cur = s.export(&Filter::default(), None, false, Page::default()).await.unwrap().value.unwrap();
    assert_eq!(cur.iter().filter(|r| matches!(r, ExportRecord::Record(_))).count(), 1, "current-state: one record");
    let hist = s.export(&Filter::default(), None, true, Page::default()).await.unwrap().value.unwrap();
    let recs: Vec<String> = hist.iter().filter_map(|r| if let ExportRecord::Record(Resource { body: properties, .. }) = r {
        Some(String::from_utf8_lossy(&properties.0).into_owned())
    } else { None }).collect();
    assert_eq!(recs.len(), 2, "both revisions exported");
    assert!(recs[0].contains("\"n\":1") || recs[0].contains("\"n\": 1"), "oldest first: {recs:?}");
}

// --- graph: edge derivation + acyclicity on write + walk (§80 bare refs) ---

/// A bead with a single `dependsOn` bare ref property.
fn dep(to: &str) -> CreateBody {
    body("Task", &format!(r#"{{"dependsOn":{{"id":"{to}"}}}}"#))
}

#[tokio::test]
async fn edges_derived_from_bare_ref_property() {
    let s = scope();
    s.put(ResourceId::head(Scope::This, Id("A".into())), dep("B"), Guards::default()).await.unwrap();
    assert_eq!(s.edges_from("A"), vec![("dependsOn".to_string(), "B".to_string(), "dependsOn".to_string())]);
    // an array of refs → one edge per element, deduped on (fromprop,to_id)
    s.put(ResourceId::head(Scope::This, Id("M".into())),
        body("Task", r#"{"blockedBy":[{"id":"B"},{"id":"C"},{"id":"B"}]}"#), Guards::default()).await.unwrap();
    let e = s.edges_from("M");
    assert_eq!(e, vec![("blockedBy".to_string(), "B".to_string(), "blockedBy".to_string()),
                       ("blockedBy".to_string(), "C".to_string(), "blockedBy".to_string())]);
}

#[tokio::test]
async fn self_loop_rejected_and_rolled_back() {
    let s = scope();
    let r = s.put(ResourceId::head(Scope::This, Id("X".into())), dep("X"), Guards::default()).await;
    assert!(matches!(r, Err(BdpError::Conflict(ConstraintViolation::Cycle { .. }))), "got {r:?}");
    // the write rolled back: X was never committed, and no edges / log row linger
    assert!(matches!(s.get(&ResourceId::head(Scope::This, Id("X".into())), None).await, Err(BdpError::NotFound(_))));
    assert!(s.edges_from("X").is_empty());
    assert!(s.changes(Page::default(), None, None).await.unwrap().value.unwrap().is_empty(), "nothing in the changefeed");
}

#[tokio::test]
async fn cycle_rejected_and_rolled_back() {
    let s = scope();
    s.put(ResourceId::head(Scope::This, Id("A".into())), dep("B"), Guards::default()).await.unwrap();
    s.put(ResourceId::head(Scope::This, Id("B".into())), dep("C"), Guards::default()).await.unwrap();
    s.put(ResourceId::head(Scope::This, Id("C".into())), body("Task", "{}"), Guards::default()).await.unwrap();
    // C -> A would close A -> B -> C -> A
    let r = s.put(ResourceId::head(Scope::This, Id("C".into())), dep("A"), Guards::default()).await;
    assert!(matches!(r, Err(BdpError::Conflict(ConstraintViolation::Cycle { .. }))), "got {r:?}");
    // C's failed write rolled back: no edge from C, and C's head is still the empty-props version
    assert!(s.edges_from("C").is_empty());
    match s.get(&ResourceId::head(Scope::This, Id("C".into())), None).await.unwrap().value.unwrap() {
        Resource { body: properties, .. } => assert!(!String::from_utf8_lossy(&properties.0).contains("dependsOn")),
    }
}

#[tokio::test]
async fn apply_rollback_restores_edges_and_allocated_ids() {
    let s = scope();
    // pre-existing holder A -> B with an edge
    s.put(ResourceId::head(Scope::This, Id("A".into())), dep("B"), Guards::default()).await.unwrap();
    // a write-set: a server-allocated create (fresh uuid), then a self-loop that must fail.
    let writes = vec![
        Write::Create { requested: None, body: body("Task", "{}") },
        Write::Put { target: ResourceId::head(Scope::This, Id("A".into())), body: dep("A"), guards: Guards::default() }, // self-loop -> Cycle
    ];
    let r = s.apply(&writes).await;
    assert!(matches!(r, Err(BdpError::Conflict(ConstraintViolation::Cycle { .. }))), "got {r:?}");
    // FULL rollback: the allocated-id create is gone (no dangling index), A's edge is still A->B,
    // and the changefeed holds only the original put.
    assert_eq!(s.list(&Filter::default(), None, Page::default()).await.unwrap().value.unwrap().len(), 1, "only A survives");
    assert_eq!(s.edges_from("A"), vec![("dependsOn".to_string(), "B".to_string(), "dependsOn".to_string())], "A's edge restored to A->B");
    assert_eq!(s.changes(Page::default(), None, None).await.unwrap().value.unwrap().len(), 1, "only the original put in the log");
}

#[tokio::test]
async fn delete_drops_edges() {
    let s = scope();
    s.put(ResourceId::head(Scope::This, Id("A".into())), dep("B"), Guards::default()).await.unwrap();
    assert!(!s.edges_from("A").is_empty());
    s.delete(ResourceId::head(Scope::This, Id("A".into())), Guards::default()).await.unwrap();
    assert!(s.edges_from("A").is_empty(), "tombstone drops the holder's edges");
}

#[tokio::test]
async fn patch_updates_edges() {
    let s = scope();
    s.put(ResourceId::head(Scope::This, Id("A".into())), dep("B"), Guards::default()).await.unwrap();
    // repoint A's dependsOn from B to C via patch → edge re-derived
    let patch = JsonPatch(RawJson(Bytes::from(
        r#"[{"op":"replace","path":"/body/dependsOn","value":{"id":"C"}}]"#.as_bytes().to_vec())));
    s.patch(ResourceId::head(Scope::This, Id("A".into())), patch, Guards::default()).await.unwrap();
    assert_eq!(s.edges_from("A"), vec![("dependsOn".to_string(), "C".to_string(), "dependsOn".to_string())]);
}

#[tokio::test]
async fn walk_forward_reverse_and_depth() {
    let s = scope();
    for (id, to) in [("a", "b"), ("b", "c"), ("c", "d")] {
        s.put(ResourceId::head(Scope::This, Id(id.into())), dep(to), Guards::default()).await.unwrap();
    }
    s.put(ResourceId::head(Scope::This, Id("d".into())), body("Task", "{}"), Guards::default()).await.unwrap();
    let a = ResourceId::head(Scope::This, Id("a".into()));
    let d = ResourceId::head(Scope::This, Id("d".into()));
    let names = |mut v: Vec<ResourceId>| { v.sort_by(|x, y| x.id.0.cmp(&y.id.0)); v.iter().map(|r| r.id.0.to_string()).collect::<Vec<_>>() };
    // forward transitive closure from a -> b, c, d
    assert_eq!(names(s.walk(&a, Some("dependsOn"), None, Direction::Forward, None).unwrap()), vec!["b", "c", "d"]);
    // forward depth 1 from a -> b only
    assert_eq!(names(s.walk(&a, Some("dependsOn"), None, Direction::Forward, Some(1)).unwrap()), vec!["b"]);
    // forward depth 2 from a -> b, c
    assert_eq!(names(s.walk(&a, Some("dependsOn"), None, Direction::Forward, Some(2)).unwrap()), vec!["b", "c"]);
    // reverse from d (what leads to d) -> a, b, c
    assert_eq!(names(s.walk(&d, Some("dependsOn"), None, Direction::Reverse, None).unwrap()), vec!["a", "b", "c"]);
    // family filter works the same as prop here (family == prop name)
    assert_eq!(names(s.walk(&a, None, Some("dependsOn"), Direction::Forward, None).unwrap()), vec!["b", "c", "d"]);
    // neither prop nor family -> Unprocessable
    assert!(matches!(s.walk(&a, None, None, Direction::Forward, None), Err(BdpError::Unprocessable(_))));
}

#[tokio::test]
async fn acyclicity_advertised() {
    let s = scope();
    let has_acyclicity = s.capabilities().iter().any(|c| matches!(c, PrimitiveCapabilities::Apply(ApplyCaps { acyclicity: true, .. })));
    assert!(has_acyclicity, "Apply advertises acyclicity:true now that the graph layer is wired");
}

#[tokio::test]
async fn honest_unadvertised_ops_are_not_implemented() {
    let s = scope();
    // ops this backend doesn't implement answer not_implemented (advertised ⟹ implemented).
    assert!(s.evaluate(Expr::BdpText("anything")).await.unwrap().not_implemented);
    assert!(s.pull(&ResourceId::head(Scope::This, Id("ch".into())), Page::default(), None, None).await.unwrap().not_implemented);
    // history-restore import is advertised false and answers not_implemented
    // A HISTORY STREAM is declined — and the mode is inferred, not requested, so this offers two
    // records for ONE id rather than naming a strategy. rc1 removed the caller's mode field.
    let hist = {
        let r = |n: u8| ExportRecord::Record(Resource {
            id: ResourceId::head(Scope::This, Id("dup".into())),
            authority: None,
            r#type: Kind("Task".into()),
            body: RawJson(Bytes::from(format!("{{\"n\":{n}}}").into_bytes())),
            metadata: None,
            provenance: None,
            created_at: None,
            storage_class: None,
            // rc2's field; this fixture arrived on the import-ack branch and the two crossed.
            retired: None,
        });
        vec![r(1), r(2), ExportRecord::End(ExportEnd { count: 2 })]
    };
    // 400 `invalid-parameter`, NOT 405/501. `import` is an offered primitive; what is unoffered
    // is a MODE of it. This asserted `not_implemented` until it was caught that it conflated an
    // absent OP with an unadvertised MODE of a present one, then asserted 422 on the
    // advertise/enforce dual. ae703386 (PR #460, 2026-11-27) kept the first correction and
    // overturned the second: 422 is for a NUMERIC bound that shrinking fixes, and no smaller
    // history stream is accepted here. The obligation never moved; only the register did, twice.
    match s.import(&hist, ImportStrategy::default()).await {
        Err(BdpError::InvalidParameter { param, .. }) => assert_eq!(param, "historyRestore"),
        other => panic!(
            "a history stream must be refused 400 invalid-parameter, not 405/501; got {other:?}"
        ),
    }
    // `push` and `cancel` exist on the trait and nowhere else yet. Asserting them HERE keeps their
    // arrival honest: each must answer not_implemented until this backend advertises it, so a
    // half-done implementation cannot pass by being silently absent.
    assert!(s.push(&ResourceId::head(Scope::This, Id("ch".into())), &[]).await.unwrap().not_implemented);
    assert!(s.cancel(&ResourceId::head(Scope::This, Id("async-1".into()))).await.unwrap().not_implemented);

    // `revisions` LEFT THIS LIST by being implemented, and it left by FAILING — which is the point
    // worth keeping. The line here asserted `not_implemented`; implementing revisions made it
    // answer `NotFound` for a never-existing id, so this test broke on the very commit that made
    // it obsolete.
    //
    // That is exactly the breakage predicted for a conformance probe if a `CapKind`
    // existed with no capability family behind it: an assertion that is CORRECT today and goes
    // false the moment the op lands. That would have surfaced as a conformance failure, with no way
    // to tell it from a real one. This surfaced as the test below, two lines from the change — which is the
    // argument for landing the advertisement in the same commit as the implementation, and for
    // keeping honesty assertions beside the backend rather than in the suite.
    assert!(
        s.capabilities().iter().any(|c| matches!(c, PrimitiveCapabilities::Revisions(_))),
        "revisions is implemented now, so it must be ADVERTISED — the pairing this test used to \
         guard from the other side"
    );
}

#[tokio::test]
async fn current_state_accessors_feed_the_evaluator() {
    // The sync current-state seam for bdp-eval's EvalSource: scan() sees live heads only, and
    // resource() hands back the /-split kind-path + parsed properties — latest-rev, tombstone-aware.
    let s = scope();
    s.put(ResourceId::head(Scope::This, Id("a".into())), body("bead/issue", r#"{"status":"open"}"#), Guards::default()).await.unwrap();
    s.put(ResourceId::head(Scope::This, Id("a".into())), body("bead/issue", r#"{"status":"closed","p":3}"#), Guards::default()).await.unwrap(); // update → latest wins
    s.put(ResourceId::head(Scope::This, Id("b".into())), body("bead/task", "{}"), Guards::default()).await.unwrap();
    s.put(ResourceId::head(Scope::This, Id("c".into())), body("bead/issue", "{}"), Guards::default()).await.unwrap();
    s.delete(ResourceId::head(Scope::This, Id("c".into())), Guards::default()).await.unwrap(); // tombstoned → excluded

    assert_eq!(s.current_ids(), vec!["a".to_string(), "b".to_string()], "live heads only, sorted; deleted excluded");

    let (kind_path, props) = s.current_resource("a").unwrap();
    assert_eq!(kind_path, vec!["bead".to_string(), "issue".to_string()], "kind splits to a path for prefix predicates");
    assert_eq!(props["status"], serde_json::json!("closed"), "latest revision's properties");
    assert_eq!(props["p"], serde_json::json!(3));
    assert!(s.current_resource("c").is_none(), "tombstone → None");
    assert!(s.current_resource("missing").is_none(), "absent → None");
}

/// A patch addressing the read-only envelope FAULTS and mints NOTHING.
///
/// Before the guard in `apply_representation_patch`, `add /id` applied cleanly to the scratch
/// document, was dropped by the writeback (which reads only body/metadata/type/authority), and
/// STILL minted a revision reporting success. `replace /id` faulted, but only because RFC 6902
/// `replace` requires an existing target — so whether the envelope held depended on the op a
/// client picked. The revision check is the half that matters: a silent no-op that advances the
/// revision is indistinguishable over the wire from a write that was honored.
#[tokio::test]
async fn patch_cannot_touch_the_immutable_envelope() {
    let s = scope();
    for (label, ops) in [
        ("add /id", r#"[{"op":"add","path":"/id","value":"evil"}]"#),
        ("replace /id", r#"[{"op":"replace","path":"/id","value":"evil"}]"#),
        ("add /createdAt", r#"[{"op":"add","path":"/createdAt","value":"2020-01-01T00:00:00Z"}]"#),
        ("add /provenance", r#"[{"op":"add","path":"/provenance","value":{"by":"evil"}}]"#),
        ("add /rev", r#"[{"op":"add","path":"/rev","value":"evil"}]"#),
        ("whole-document add", r#"[{"op":"add","path":"","value":{"id":"evil"}}]"#),
        ("legal op riding along", r#"[{"op":"add","path":"/body/ok","value":1},{"op":"add","path":"/id","value":"evil"}]"#),
    ] {
        let id = Id(format!("env-{}", label.replace([' ', '/'], "_")).into());
        let rid = ResourceId::head(Scope::This, id.clone());
        let r0 = s.put(rid.clone(), body("Task", r#"{"n":1}"#), Guards::default()).await.unwrap().value.unwrap();
        let p = JsonPatch(RawJson(Bytes::from(ops.as_bytes().to_vec())));
        let got = s.patch(rid.clone(), p, Guards::default()).await;
        assert!(matches!(got, Err(BdpError::Unprocessable(_))), "{label} must fault, got {got:?}");
        let after = s.get(&rid, None).await.unwrap().value.unwrap();
        assert_eq!(after.id.rev, r0.rev, "{label} must mint no revision");
        assert_eq!(after.id.id, r0.id, "{label} must not move the id");
        assert!(after.created_at.is_some(), "{label}: createdAt must survive");
        let props: serde_json::Value = serde_json::from_slice(after.body.0.as_ref()).unwrap();
        assert_eq!(props, serde_json::json!({"n": 1}), "{label} must leave the body alone");
    }
}

/// The positive control for the test above: the four patchable roots still move. Without this, a
/// `patch` that refused everything would pass the envelope test.
#[tokio::test]
async fn patch_still_reaches_every_patchable_root() {
    let s = scope();
    for (label, ops) in [
        ("/body", r#"[{"op":"replace","path":"/body/n","value":2}]"#),
        ("/metadata", r#"[{"op":"add","path":"/metadata/tag","value":"x"}]"#),
        ("/type", r#"[{"op":"replace","path":"/type","value":"issue/bug"}]"#),
        ("/authority", r#"[{"op":"replace","path":"/authority","value":{"scope":"types","id":"Other"}}]"#),
    ] {
        let id = Id(format!("root-{}", label.replace('/', "_")).into());
        let rid = ResourceId::head(Scope::This, id.clone());
        let r0 = s.put(rid.clone(), body("Task", r#"{"n":1}"#), Guards::default()).await.unwrap().value.unwrap();
        let p = JsonPatch(RawJson(Bytes::from(ops.as_bytes().to_vec())));
        s.patch(rid.clone(), p, Guards::default()).await.unwrap_or_else(|e| panic!("{label} must be patchable: {e:?}"));
        let after = s.get(&rid, None).await.unwrap().value.unwrap();
        assert_ne!(after.id.rev, r0.rev, "{label} must mint a revision");
    }
}

/// #453 asks whether `patch` can produce a 409 at all, on the grounds that `ifAbsent` is the only
/// 409 guard and `ifAbsent` is `put`-only. It can: the GRAPH capability enforces family-scoped
/// acyclicity on every write that rederives edges, and `Write::Patch` rederives them exactly as
/// `create` and `put` do. That fault is `Conflict(Cycle)`, which crosses as 409
/// `validation-failed` at 400 — a different code AND a different status from `identity-taken`
/// (409) since Decision 2 (PR #466, merged at `bf3b6b67`). This line read "a different CODE
/// from `identity-taken` under the same status", which was the whole point of the assertion and
/// stopped being true of this pair when the status moved.
///
/// Two arms on purpose. The cycle arm alone would also pass if the patch were simply malformed,
/// since that too returns an `Err`; the second arm patches the SAME path with the SAME shape at a
/// target that closes no cycle and requires it to SUCCEED. So the fault is attributable to the
/// cycle rather than to the patch document.
#[tokio::test]
async fn a_patch_that_closes_a_cycle_faults_409_and_a_well_formed_one_does_not() {
    let s = scope();
    s.put(ResourceId::head(Scope::This, Id("A".into())), dep("B"), Guards::default()).await.unwrap();
    s.put(ResourceId::head(Scope::This, Id("B".into())), dep("C"), Guards::default()).await.unwrap();
    s.put(ResourceId::head(Scope::This, Id("C".into())), body("Task", "{}"), Guards::default()).await.unwrap();
    s.put(ResourceId::head(Scope::This, Id("Z".into())), body("Task", "{}"), Guards::default()).await.unwrap();

    // C -> A closes A -> B -> C -> A, reached through `patch`, not `put`.
    let closing = JsonPatch(RawJson(Bytes::from(
        r#"[{"op":"add","path":"/body/dependsOn","value":{"id":"A"}}]"#.as_bytes().to_vec())));
    let r = s.patch(ResourceId::head(Scope::This, Id("C".into())), closing.clone(), Guards::default()).await;
    assert!(matches!(r, Err(BdpError::Conflict(ConstraintViolation::Cycle { .. }))),
        "a patch that closes a cycle must fault Conflict(Cycle); got {r:?}");

    // rolled back: no edge from C, and C's head still carries no dependsOn
    assert!(s.edges_from("C").is_empty(), "the failed patch must leave no edge behind");

    // THE DISCRIMINATING ARM: the identical patch shape on Z closes nothing and must succeed.
    s.patch(ResourceId::head(Scope::This, Id("Z".into())), closing, Guards::default()).await
        .expect("the same patch document must apply where it closes no cycle");
    assert_eq!(s.edges_from("Z"), vec![("dependsOn".to_string(), "A".to_string(), "dependsOn".to_string())]);
}

/// THE EXPORT-PROJECTION RULING (option B), all three behaviours with the arms
/// that stop the test passing for the wrong reason.
///
/// A history export refuses `where`/`select`; a projected current-state export self-labels
/// `partial`; and import refuses a labelled stream as a restore source. Each is paired with its
/// negative: an unprojected history export must SUCCEED (so the refusal is not blanket), an
/// unprojected current-state export must be UNLABELLED (so the label is not always on), and an
/// unlabelled stream must IMPORT (so the guard is not refusing everything).
#[tokio::test]
async fn export_projection_option_b_refuses_history_labels_current_and_blocks_restore() {
    let s = scope();
    s.put(ResourceId::head(Scope::This, Id("a".into())), body("Task", r#"{"status":"open"}"#), Guards::default()).await.unwrap();
    s.put(ResourceId::head(Scope::This, Id("b".into())), body("Task", r#"{"status":"done"}"#), Guards::default()).await.unwrap();

    let projection = Filter(vec![ListCondition::Compare {
        field: FieldPath(vec!["body".into(), "status".into()]),
        op: CompareOp::Eq,
        value: RawJson(Bytes::from_static(br#""open""#)),
    }]);
    let select = Selector(RawJson(Bytes::from_static(br#"["body/status"]"#)));

    let begin_of = |recs: &[ExportRecord]| match recs.first() {
        Some(ExportRecord::Begin(b)) => b.clone(),
        other => panic!("a stream must open with Begin; got {other:?}"),
    };

    // 1. HISTORY + where → refused. And with select → refused.
    for (label, sel) in [("where", None), ("select", Some(&select))] {
        let f = if sel.is_some() { Filter::default() } else { projection.clone() };
        let r = s.export(&f, sel, true, Page::default()).await;
        assert!(
            matches!(r, Err(BdpError::Unprocessable(_))),
            "a history export must refuse {label}; got {r:?}"
        );
    }

    // ...and an UNPROJECTED history export still works, so the refusal is not blanket.
    let hist = s.export(&Filter::default(), None, true, Page::default()).await.unwrap().value.unwrap();
    assert!(!begin_of(&hist).partial, "a whole history export is never partial");

    // 2. CURRENT-STATE + projection → self-labelled.
    let proj = s.export(&projection, None, false, Page::default()).await.unwrap().value.unwrap();
    assert!(begin_of(&proj).partial, "a projected current-state export must self-label partial");
    // `select` ALONE: on THIS scope the ruling's label rule is unreachable, because the scope
    // advertises `ExportCaps.selector: false` and therefore refuses a selector rather than
    // ignoring it — at **400 `invalid-parameter`** since #461, not the
    // `limit-exceeded`/422 this first raised. A selector is a read PARAMETER, so an unsupported
    // one is a parameter fault; `capability-not-supported` and its 405 are operation-level, which
    // is the same capability-scope test that settled `/bdp/openapi`. A 400-vs-405
    // confirm is pending, and both candidates differ from 422 in the same direction.
    //
    // This assertion used to require `partial` here, and it was WRONG — found by measurement after
    // a measurement that was itself wrong. The backend silently dropped the selector, so the
    // stream came back with every body member intact and marked `partial`: the label asserted a
    // projection that had not happened. Two separate things were conflated, and this arm now keeps
    // them apart:
    //   * the LABEL rule is the spec's — a projected current-state export self-labels;
    //   * whether this scope CAN project is its own advertisement, and it says no.
    // A scope advertising `selector: true` would label; one advertising false must refuse.
    let refused = s.export(&Filter::default(), Some(&select), false, Page::default()).await;
    assert!(
        matches!(refused, Err(BdpError::InvalidParameter { ref param, .. }) if param == "select"),
        "a scope advertising no selector must REFUSE one, not return unprojected bodies as if \
         `select` were absent; got {refused:?}"
    );

    // ...and an unprojected one is NOT labelled, so the label is not always on.
    let whole = s.export(&Filter::default(), None, false, Page::default()).await.unwrap().value.unwrap();
    assert!(!begin_of(&whole).partial, "an unprojected export must not be labelled");

    // 3. IMPORT refuses the labelled stream, and accepts the unlabelled one.
    let fresh = scope();
    let refused = fresh.import(&proj, ImportStrategy::default()).await;
    assert!(
        matches!(refused, Err(BdpError::Unprocessable(_))),
        "import must refuse a labelled stream as a restore source; got {refused:?}"
    );
    fresh
        .import(&whole, ImportStrategy::default())
        .await
        .expect("an unlabelled export must still import");
}

/// A FIELD PATH'S FIRST SEGMENT MUST NAME AN ADDRESSABLE ROOT, and the pair of arms is the point.
///
/// RATIFIED (gastownhall/bdp#468) on both halves: the roots are EXACTLY the nine
/// closed `rep<T>` envelope fields, and a first segment outside them faults `invalid-parameter`
/// (400) — *"a malformed filter, not an unsatisfied one"* — rather than resolving against the body.
///
/// THE SUBTLETY IS THE EASY THING TO GET WRONG, so both halves are asserted here: a **bad root**
/// faults, while a **valid root with an absent sub-member** stays an ordinary no-match. A naive
/// implementation that faults on "path doesn't resolve" would break the second, and one that
/// no-matches on "root unknown" would break the first.
///
/// THE ANTI-SHADOWING ARM IS THE ONE THIS TEST EXISTS TO HOLD. The fixture's body carries its own
/// `id` member, `"SHADOW"`. Before the widening this backend fell through to body-relative, so a
/// filter on `["id"]` read that body member and a caller filtering on identity got payload content
/// instead — a wrong answer with no symptom. #468 states the rule directly: *"a filter on `["id"]`
/// names the resource's identity, never a body member called `id`"*. So `["id"]` is now a VALID
/// root that must not fault, and must not match `"SHADOW"` either. Those are two different
/// assertions and the fixture is built to tell them apart: an implementation that merely added `id`
/// to the accepted list while leaving the body fall-through in place would pass the first and fail
/// the second.
#[tokio::test]
async fn a_field_paths_first_segment_must_be_an_addressable_root() {
    let s = scope();
    s.put(ResourceId::head(Scope::This, Id("fp-a".into())),
          body("Task", r#"{"id":"SHADOW","status":"open"}"#), Guards::default()).await.unwrap();

    let cmp = |segs: &[&str], want: &str| {
        Filter(vec![ListCondition::Compare {
            field: FieldPath(segs.iter().map(|s| s.to_string()).collect()),
            op: CompareOp::Eq,
            value: RawJson(Bytes::from(format!("\"{want}\"").into_bytes())),
        }])
    };

    // 1. BAD ROOT → fault. `status` is the interesting one: it is a real member OF THE BODY, so the
    //    old fall-through resolved it happily. A client that forgot the `body` prefix now learns
    //    so instead of silently filtering on nothing.
    for bad in [vec!["nonsense"], vec!["status"], vec!["rev"], vec!["updatedAt"]] {
        let r = s.list(&cmp(&bad, "SHADOW"), None, Page::default()).await;
        assert!(
            matches!(r, Err(BdpError::InvalidParameter { ref param, .. }) if param == "where"),
            "{bad:?} is not an addressable root and must fault; got {r:?}"
        );
    }

    // 2. ALL NINE ENVELOPE FIELDS ARE ACCEPTED — no fault, whatever they match. Walked by name
    //    rather than trusting the constant, so a root that is in `ADDRESSABLE_ROOTS` but has no arm
    //    in the evaluator still shows up here.
    for root in ["id", "authority", "type", "body", "metadata", "provenance", "createdAt",
                 "storageClass", "retired"] {
        let r = s.list(&cmp(&[root], "no-such-value"), None, Page::default()).await;
        assert!(r.is_ok(), "`{root}` is an envelope field and must not fault; got {r:?}");
    }

    // 3. THE ANTI-SHADOWING ARM. `["id"]` must not match the body's `id` member...
    let shadow = s.list(&cmp(&["id"], "SHADOW"), None, Page::default()).await
        .expect("`id` is a valid root and must not fault").value.unwrap();
    assert!(
        shadow.is_empty(),
        "`[\"id\"]` must name the resource's identity, never the body member called `id`; \
         matching \"SHADOW\" means the body fall-through is still live: {shadow:?}"
    );
    // ...and must name the identity, which is the object `{id, rev}` on the wire.
    let ident = s.list(&cmp(&["id", "id"], "fp-a"), None, Page::default()).await.unwrap().value.unwrap();
    assert_eq!(ident.len(), 1, "`[\"id\",\"id\"]` names the resource's own id");

    // 4. VALID ROOT, ABSENT SUB-MEMBER → ordinary no-match, NOT a fault. Asserted on a root that
    //    EXISTS (`body`) and on one this resource simply has nothing under, so the no-match arm is
    //    not accidentally relying on the root being populated.
    for absent in [vec!["body", "nonexistent"], vec!["metadata", "nope"], vec!["id", "scope"]] {
        let none = s.list(&cmp(&absent, "x"), None, Page::default()).await
            .expect("a valid root with an absent member must not fault").value.unwrap();
        assert!(none.is_empty(), "{absent:?} simply matches nothing: {none:?}");
    }

    // 5. ...and a valid rooted path still works, so the validation is not refusing everything.
    let hit = s.list(&cmp(&["body", "status"], "open"), None, Page::default()).await.unwrap().value.unwrap();
    assert_eq!(hit.len(), 1, "a rooted path still matches");

    // 6. ONE GRAMMAR, ONE VALIDATION — #468 names the three sites in one breath (*"The same grammar
    //    and roots govern `list`'s `where`, `export`'s `where`, and a write's `precondition`"*).
    //    These are separate entry points and each had to be wired.
    let exp = s.export(&cmp(&["nonsense"], "SHADOW"), None, false, Page::default()).await;
    assert!(matches!(exp, Err(BdpError::InvalidParameter { .. })), "export validates too; got {exp:?}");

    let guarded = s.put(
        ResourceId::head(Scope::This, Id("fp-a".into())),
        body("Task", r#"{"status":"x"}"#),
        Guards { precondition: Some(cmp(&["nonsense"], "SHADOW")), ..Default::default() },
    ).await;
    assert!(
        matches!(guarded, Err(BdpError::InvalidParameter { .. })),
        "the write guard's precondition validates too; got {guarded:?}"
    );
}

/// THE FILTER'S VIEW OF A MEMBER AND THE READ'S VIEW MUST BE ONE DOCUMENT.
///
/// #468 made all nine envelope fields filterable, which creates a failure mode the four-root era
/// could not have: a client reads a representation, takes a value out of it, and filters on that
/// value. If the filter renders the member even slightly differently from the read — a bare `id`
/// string where the read returned `{id, rev}`, a timestamp with a space where the read put a `T` —
/// the filter silently matches nothing. Same instant, different text, and v0 `compare` is LEXICAL.
///
/// So this walks the members a client can realistically round-trip and asserts the filter finds the
/// resource using THE READ'S OWN OUTPUT as the value. It is deliberately not a comparison against
/// a literal I typed: a literal would pin my idea of the shape, and my idea of the shape is exactly
/// what was wrong on fs (right name, wrong shape).
#[tokio::test]
async fn a_filter_matches_the_value_the_read_returned() {
    let s = scope();
    let rid = ResourceId::head(Scope::This, Id("rt-1".into()));
    s.put(rid.clone(), body("Task", r#"{"status":"open"}"#), Guards::default()).await.unwrap();

    let rep = s.get(&rid, None).await.unwrap().value.unwrap();

    let eq = |segs: &[&str], v: &str| {
        Filter(vec![ListCondition::Compare {
            field: FieldPath(segs.iter().map(|x| x.to_string()).collect()),
            op: CompareOp::Eq,
            value: RawJson(Bytes::from(format!("\"{v}\"").into_bytes())),
        }])
    };

    let created = rep.created_at.as_ref().expect("the read returns createdAt").0.to_string();
    let committed = rep.provenance.as_ref().expect("the read returns provenance")
        .committed_at.0.to_string();
    let cases: Vec<(&str, Vec<&str>, String)> = vec![
        ("id.id", vec!["id", "id"], rep.id.id.0.to_string()),
        ("id.rev", vec!["id", "rev"], rep.id.rev.as_ref().unwrap().0.to_string()),
        ("type", vec!["type"], rep.r#type.0.to_string()),
        ("createdAt", vec!["createdAt"], created),
        ("provenance.committedAt", vec!["provenance", "committedAt"], committed),
        // Read off the representation, not typed in: my first pass hard-coded `"unknown"` here and
        // the test caught it, because a creating `put` records `create`. A literal pins MY idea of
        // the value, which is the mistake this test exists to find.
        ("provenance.inception", vec!["provenance", "inception"], match rep.provenance.as_ref().unwrap().inception {
            bdp_primitives::Inception::Create => "create",
            bdp_primitives::Inception::Import => "import",
            bdp_primitives::Inception::Unknown => "unknown",
        }.to_string()),
        ("storageClass", vec!["storageClass"], "durable".to_string()),
    ];
    for (name, path, value) in cases {
        let got = s.list(&eq(&path, &value), None, Page::default()).await
            .unwrap_or_else(|e| panic!("{name} must not fault: {e:?}"))
            .value.unwrap();
        assert_eq!(
            got.len(), 1,
            "filtering on `{name}` = {value:?} — the value the READ returned — found {} resources; \
             the filter renders this member differently from the read, so a client that \
             round-trips its own read silently matches nothing",
            got.len()
        );
    }

    // `retired` is absent on a live revision, not `false` — so `missing` selects the live ones and
    // `has` selects the tombstones. This is the member most easily implemented as a plain `false`,
    // which would make `missing ["retired"]` select nothing at all.
    let live = s.list(
        &Filter(vec![ListCondition::Missing { field: FieldPath(vec!["retired".into()]) }]),
        None,
        Page::default(),
    ).await.unwrap().value.unwrap();
    assert_eq!(live.len(), 1, "a live revision carries no `retired` key: {live:?}");
}

/// `isType` IS ROOT-EXEMPT, and the third arm is the one that matters.
///
/// Confirmed after the root ruling: the spec's `listCondition`
/// has eight arms, seven carrying a `field` and `isType` carrying a `type: RelativeId` instead, so
/// it names a type path rather than a `FieldPath` and has no root to validate. The enum/grammar
/// drift check came back clean on all eight.
///
/// Reading confirms it — `validate_roots` skips `isType` with a `continue`, and the evaluator's
/// `isType` arm compares against the kind without touching `field_value`. But "skipped by a
/// `continue`" is a property one refactor can destroy in either direction, so:
///   1. `isType` alone must NOT fault (it has no root, so there is nothing to reject), and must
///      still match.
///   2. mixed with a ROOTED path, still no fault.
///   3. mixed with an UNROOTED path, it MUST fault — which is what fails if the `continue` ever
///      becomes an early return, i.e. if `isType` short-circuits validation for the whole filter.
#[tokio::test]
async fn istype_is_root_exempt_without_exempting_the_rest_of_the_filter() {
    let s = scope();
    s.put(ResourceId::head(Scope::This, Id("t1".into())),
          body("bead/issue/bug", r#"{"status":"open"}"#), Guards::default()).await.unwrap();

    let istype = || ListCondition::IsType { r#type: RelativeId("bead/issue".into()), exact: false };
    let rooted = || ListCondition::Compare {
        field: FieldPath(vec!["body".into(), "status".into()]),
        op: CompareOp::Eq,
        value: RawJson(Bytes::from_static(br#""open""#)),
    };
    let unrooted = || ListCondition::Compare {
        field: FieldPath(vec!["status".into()]),
        op: CompareOp::Eq,
        value: RawJson(Bytes::from_static(br#""open""#)),
    };

    // 1. alone: no fault, and it still matches on the type path
    let hit = s.list(&Filter(vec![istype()]), None, Page::default()).await
        .expect("`isType` has no FieldPath, so it has no root to reject")
        .value.unwrap();
    assert_eq!(hit.len(), 1, "isType still matches by type path");

    // 2. mixed with a rooted path: no fault
    s.list(&Filter(vec![istype(), rooted()]), None, Page::default()).await
        .expect("a rooted path beside `isType` is fine");

    // 3. THE ARM THAT GUARDS THE SKIP: an unrooted path beside `isType` must still fault, in
    //    either order, so `isType` exempts ITSELF and not the filter.
    for conds in [vec![istype(), unrooted()], vec![unrooted(), istype()]] {
        let r = s.list(&Filter(conds), None, Page::default()).await;
        assert!(
            matches!(r, Err(BdpError::InvalidParameter { .. })),
            "`isType` must not short-circuit validation of the other conditions; got {r:?}"
        );
    }
}

// ============================================================================
// EXPERIMENTAL channel substrate (ported from bdp#804 §2.7). These exercise the
// seeded-`source`-channel port directly on `InMemScope` — seed, position, end,
// fixity, retirement — independently of any operation that might one day seed one.
// ============================================================================

/// One pre-serialized channel event (a bare JSON body; the port echoes it verbatim).
fn ev(s: &str) -> RawJson {
    RawJson(Bytes::from(s.to_string()))
}

fn ev_bodies(v: &[RawJson]) -> Vec<String> {
    v.iter().map(|r| String::from_utf8_lossy(&r.0).to_string()).collect()
}

#[tokio::test]
async fn seeded_channel_serves_in_order_to_exhaustion() {
    let s = scope();
    let id = s.seed_source_channel(vec![ev(r#"{"n":1}"#), ev(r#"{"n":2}"#), ev(r#"{"n":3}"#)]);
    let ch = ResourceId::head(Scope::This, Id(id.clone().into()));

    // No position + no limit: the whole channel, in order, head reached, no cursor.
    let page = s.pull(&ch, Page::default(), None, None).await.unwrap();
    assert!(!page.not_implemented);
    assert_eq!(ev_bodies(page.value.as_ref().unwrap()), vec![r#"{"n":1}"#, r#"{"n":2}"#, r#"{"n":3}"#]);
    assert_eq!(page.protocol.head, Some(true));
    assert!(page.protocol.cursor.is_none(), "the page delivering the last event carries no cursor");

    // A pull PAST the end is empty and carries no cursor (not a fault).
    let past = Page { after: Some(Cursor(Bytes::from("3"))), ..Default::default() };
    let tail = s.pull(&ch, past, None, None).await.unwrap();
    assert!(tail.value.as_ref().unwrap().is_empty());
    assert!(tail.protocol.cursor.is_none());
    assert_eq!(tail.protocol.head, Some(true));
}

#[tokio::test]
async fn seeded_channel_pages_and_resumes_by_cursor() {
    let s = scope();
    let id = s.seed_source_channel(vec![ev(r#"{"n":1}"#), ev(r#"{"n":2}"#), ev(r#"{"n":3}"#)]);
    let ch = ResourceId::head(Scope::This, Id(id.into()));

    // First page of 2: both events, a cursor for the rest.
    let p1 = s.pull(&ch, Page { limit: Some(2), ..Default::default() }, None, None).await.unwrap();
    assert_eq!(ev_bodies(p1.value.as_ref().unwrap()), vec![r#"{"n":1}"#, r#"{"n":2}"#]);
    let cursor = p1.protocol.cursor.clone().expect("more remains, so a cursor");
    assert_eq!(p1.protocol.head, Some(false));

    // Resume after it: the last event, no cursor (the page delivering the last event ends it).
    let p2 = s.pull(&ch, Page { after: Some(cursor), limit: Some(2), ..Default::default() }, None, None).await.unwrap();
    assert_eq!(ev_bodies(p2.value.as_ref().unwrap()), vec![r#"{"n":3}"#]);
    assert!(p2.protocol.cursor.is_none());
    assert_eq!(p2.protocol.head, Some(true));
}

#[tokio::test]
async fn seeded_channel_is_fixed_under_a_concurrent_write() {
    let s = scope();
    let id = s.seed_source_channel(vec![ev(r#"{"n":1}"#), ev(r#"{"n":2}"#)]);
    let ch = ResourceId::head(Scope::This, Id(id.into()));

    // A write lands AFTER the channel was seeded. The snapshot is frozen, so it is invisible here.
    s.put(ResourceId::head(Scope::This, Id("late".into())), body("Task", "{}"), Guards::default()).await.unwrap();

    let page = s.pull(&ch, Page::default(), None, None).await.unwrap();
    assert_eq!(ev_bodies(page.value.as_ref().unwrap()), vec![r#"{"n":1}"#, r#"{"n":2}"#],
        "a delivered position is fixed: the concurrent write does not enter the frozen snapshot");
}

#[tokio::test]
async fn retired_channel_is_erased_410() {
    let s = scope();
    let id = s.seed_source_channel(vec![ev(r#"{"n":1}"#)]);
    let ch = ResourceId::head(Scope::This, Id(id.clone().into()));

    assert!(s.retire_source_channel(&id), "a live channel retires");
    assert!(!s.retire_source_channel(&id), "retiring an already-retired id reports nothing to retire");

    let r = s.pull(&ch, Page::default(), None, None).await;
    assert!(matches!(r, Err(BdpError::Erased { .. })), "a pull of a retired channel faults resource-erased (410); got {r:?}");
}

#[tokio::test]
async fn never_seeded_channel_is_not_implemented() {
    let s = scope();
    // An id that was never seeded is not ours: not_implemented cedes it to the binding (→ 404),
    // and the well-known changefeed path is untouched by this override.
    let ch = ResourceId::head(Scope::This, Id("sys/channels/does-not-exist".into()));
    assert!(s.pull(&ch, Page::default(), None, None).await.unwrap().not_implemented);
}

#[tokio::test]
async fn seeded_channel_refuses_select() {
    let s = scope();
    let id = s.seed_source_channel(vec![ev(r#"{"n":1}"#)]);
    let ch = ResourceId::head(Scope::This, Id(id.into()));
    let sel = Selector(RawJson(Bytes::from_static(b"[\"/n\"]")));
    assert!(matches!(
        s.pull(&ch, Page::default(), None, Some(&sel)).await,
        Err(BdpError::InvalidParameter { .. })
    ), "a seeded channel is pre-projected; `select` on the pull is refused");
    // An empty filter is a no-op and is accepted.
    let filt = Filter(vec![]);
    assert!(s.pull(&ch, Page::default(), Some(&filt), None).await.is_ok());
}

/// Core's Rev requirement (main 6344d67d): a write that leaves the state unchanged mints no
/// revision and no changefeed event. The DELETE facet has a conformance case
/// (`no_change_delete_mints_nothing`); the PUT/PATCH facet had NONE, which is how an
/// unconditional-mint-on-identical-PUT defect survived green (the same rule on two carriers, tested
/// on one). This pins the PUT and PATCH facets for inmem.
#[tokio::test]
async fn a_no_change_put_or_patch_mints_no_revision_and_no_event() {
    let s = scope();
    let t = || ResourceId::head(Scope::This, Id("nc1".into()));

    let r0 =
        s.put(t(), body("Task", r#"{"status":"open"}"#), Guards::default()).await.unwrap().value.unwrap().rev.unwrap();
    let events0 = s.changes(Page::default(), None, None).await.unwrap().value.unwrap().len();

    // (1) A re-PUT of the SAME state returns the current rev and adds no event.
    let r1 =
        s.put(t(), body("Task", r#"{"status":"open"}"#), Guards::default()).await.unwrap().value.unwrap().rev.unwrap();
    assert_eq!(r0.0, r1.0, "a no-change PUT must return the current rev, not mint a new one");
    assert_eq!(
        events0,
        s.changes(Page::default(), None, None).await.unwrap().value.unwrap().len(),
        "a no-change PUT must publish no changefeed event"
    );

    // A body re-serialized with different whitespace/key order is still no change (the compare is
    // semantic, not byte-for-byte).
    let r_reorder =
        s.put(t(), body("Task", r#"{  "status" :  "open"  }"#), Guards::default()).await.unwrap().value.unwrap().rev.unwrap();
    assert_eq!(r0.0, r_reorder.0, "a re-serialized identical body is still no change");
    assert_eq!(
        events0,
        s.changes(Page::default(), None, None).await.unwrap().value.unwrap().len(),
        "and still mints no event"
    );

    // (2) Control: a REAL state change mints a new rev and exactly one event.
    let r2 =
        s.put(t(), body("Task", r#"{"status":"closed"}"#), Guards::default()).await.unwrap().value.unwrap().rev.unwrap();
    assert_ne!(r0.0, r2.0, "a real state change mints a new rev");
    assert_eq!(
        events0 + 1,
        s.changes(Page::default(), None, None).await.unwrap().value.unwrap().len(),
        "a real change publishes exactly one event"
    );

    // (3) A PATCH whose result equals the current state mints nothing either (empty patch = identity).
    let noop = JsonPatch(RawJson(Bytes::from(r#"[]"#.as_bytes().to_vec())));
    let events_before_patch = s.changes(Page::default(), None, None).await.unwrap().value.unwrap().len();
    let r3 = s.patch(t(), noop, Guards::default()).await.unwrap().value.unwrap().rev.unwrap();
    assert_eq!(r2.0, r3.0, "a patch whose result equals the current state mints no new rev");
    assert_eq!(
        events_before_patch,
        s.changes(Page::default(), None, None).await.unwrap().value.unwrap().len(),
        "a no-change PATCH publishes no event"
    );
}
