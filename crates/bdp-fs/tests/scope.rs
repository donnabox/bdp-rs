//! End-to-end tests for `FsScope` over the `BdpScope` trait. Drives the async methods with a tiny
//! dependency-free `block_on` (the methods never actually await — all fs work is synchronous).

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use bdp_fs::{FsOptions, FsScope};
use bdp_primitives::*;
use bytes::Bytes;
use serde_json::{json, Value};

// ---- test harness ------------------------------------------------------------

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    use std::pin::pin;
    use std::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};
    fn vt() -> &'static RawWakerVTable {
        &RawWakerVTable::new(|_| RawWaker::new(std::ptr::null(), vt()), |_| {}, |_| {}, |_| {})
    }
    let waker = unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), vt())) };
    let mut cx = Context::from_waker(&waker);
    let mut f = pin!(f);
    loop {
        match f.as_mut().poll(&mut cx) {
            Poll::Ready(v) => return v,
            Poll::Pending => std::thread::yield_now(),
        }
    }
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TmpDir(PathBuf);
impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
/// A directory no run has used, and `create_dir` rather than `create_dir_all` so that claim is
/// ENFORCED instead of assumed.
///
/// This was `bdp-fs-test-{pid}-{n}` with `create_dir_all`, which is the same defect the pg runners
/// had (see bdp-conformance/tests/common/mod.rs) on a different durable store. PIDs get reused, and
/// `create_dir_all` SUCCEEDS on a directory that already exists -- so a leftover tree would be
/// silently adopted and the test would run against state it did not write.
///
/// The `Drop` below looks like the mitigation and is not one: it does not run when the process is
/// killed, aborts, or is cancelled mid-test, which is exactly the case that leaves a tree behind. A
/// precondition resting on "the cleanup must have run" rests on the thing the failing case removes.
/// This one was found while checking the pg fix against another branch.
///
/// So: a uuid makes a collision need a uuid clash rather than a PID clash, and `create_dir` makes
/// adoption IMPOSSIBLE rather than improbable -- it errors on an existing directory, so the guard
/// is the API call itself and there is no separate check to fall out of date.
fn tmp() -> TmpDir {
    let mut p = std::env::temp_dir();
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    p.push(format!("bdp-fs-test-{}-{n}", uuid::Uuid::new_v4()));
    fs::create_dir(&p).expect("tmp dir must be NEW; an existing one would be adopted silently");
    TmpDir(p)
}

fn scope(dir: &TmpDir) -> FsScope {
    FsScope::open(dir.0.clone(), Scope::This).unwrap()
}

/// The v0.2.3 `CreateBody` IS the rep envelope minus the identity: `type` is the type PATH, the
/// domain payload is `body`, and the type's namer is `authority`.
fn body(type_path: &str, body: Value, metadata: Value) -> CreateBody {
    CreateBody {
        r#type: Kind(type_path.into()),
        authority: Some(ResourceId::head(Scope::This, Id(format!("pkg:{type_path}").into()))),
        body: RawJson(Bytes::from(serde_json::to_vec(&body).unwrap())),
        metadata: Some(RawJson(Bytes::from(serde_json::to_vec(&metadata).unwrap()))),
    }
}

fn rid(id: &str) -> ResourceId {
    ResourceId::head(Scope::This, Id(id.into()))
}

fn props(rep: &Resource) -> Value {
    serde_json::from_slice(rep.body.0.as_ref()).unwrap()
}
fn kind_of(rep: &Resource) -> String {
    rep.r#type.0.to_string()
}

fn sid(r: &ResourceId) -> String {
    r.id.0.to_string()
}

// ---- round-trips -------------------------------------------------------------

#[test]
fn put_then_get() {
    let dir = tmp();
    let s = scope(&dir);
    let b = body("issue", json!({"status": "open", "prio": 3}), json!({"source": "test"}));
    let w = block_on(s.put(rid("issue-1"), b, Guards::default())).unwrap();
    assert_eq!(w.value.unwrap(), rid("issue-1"), "put returns the written ref (unpinned for fs)");

    let got = block_on(s.get(&rid("issue-1"), None)).unwrap();
    let rep = got.value.unwrap();
    assert_eq!(kind_of(&rep), "issue");
    assert_eq!(props(&rep), json!({"status": "open", "prio": 3}));

    // put again = full-state replace. (create-vs-update now lives on the changefeed's ChangeEvent.op,
    // not the write return, so it is verified by the state below, not a flag on the result.)
    let w2 = block_on(s.put(rid("issue-1"), body("issue", json!({"status": "closed"}), json!({})), Guards::default())).unwrap();
    assert_eq!(w2.value.unwrap(), rid("issue-1"), "replace returns the same ref");
    let rep2 = block_on(s.get(&rid("issue-1"), None)).unwrap().value.unwrap();
    assert_eq!(props(&rep2), json!({"status": "closed"}));
}

#[test]
fn advertises_unversioned_capability() {
    let dir = tmp();
    let s = scope(&dir);
    // fs states its scope-wide traits OUTRIGHT rather than by a presence marker: unversioned,
    // because git owns history, and reusable, because a tombstone IS a revision and a scope minting
    // none cannot keep one. Both are required fields now, so a backend cannot forget to say.
    let sc = s.scope_capabilities();
    assert_eq!(sc.revision_model, RevisionModel::Unversioned, "git owns history");
    assert_eq!(sc.id_model, IdModel::Reusable, "no tombstone revision to keep");
    assert!(!sc.retains_retirement_record(), "retains neither record, so its never-existed 404 is unreachable");
}

#[test]
fn changefeed_replays_writes_in_order() {
    let dir = tmp();
    let s = scope(&dir);
    // Four applies -> four git commits -> four change events.
    block_on(s.put(rid("alpha"), body("issue", json!({"n": 1}), json!({})), Guards::default())).unwrap();
    block_on(s.put(rid("beta"), body("note", json!({"n": 2}), json!({})), Guards::default())).unwrap();
    block_on(s.patch(
        rid("alpha"),
        JsonPatch(RawJson(Bytes::from_static(br#"[{"op":"replace","path":"/body/n","value":9}]"#))),
        Guards::default(),
    ))
    .unwrap();
    block_on(s.delete(rid("beta"), Guards::default())).unwrap();

    let feed = block_on(s.changes(Page::default(), None, None)).unwrap();
    let evs = feed.value.unwrap();

    // create alpha, create beta, update alpha, delete beta — in commit order.
    let shape: Vec<(ChangeOp, String)> = evs.iter().map(|e| (e.op, sid(&e.subject))).collect();
    assert_eq!(
        shape,
        vec![
            (ChangeOp::Create, "alpha".into()),
            (ChangeOp::Create, "beta".into()),
            (ChangeOp::Update, "alpha".into()),
            (ChangeOp::Delete, "beta".into()),
        ],
    );

    // Ordinals are strictly increasing, and every subject ref is unpinned (Unversioned store).
    assert!(evs.windows(2).all(|w| w[0].ordinal < w[1].ordinal));
    assert!(evs.iter().all(|e| e.subject.rev.is_none()));

    // create/update carry a Full post-image; the update reflects the patched value.
    match &evs[2].content {
        Some(ChangeContent::Full { representation }) => assert_eq!(props(representation), json!({"n": 9})),
        other => panic!("update should carry a Full post-image, got {other:?}"),
    }
    // delete carries top-level provenance and no body.
    assert!(evs[3].content.is_none(), "delete has no post-image");
    assert!(evs[3].provenance.is_some(), "delete carries provenance");

    // Each event's transaction is its commit; at the live edge head=true and a cursor is returned.
    assert!(feed.protocol.cursor.is_some());
    assert_eq!(feed.protocol.head, Some(true));
}

#[test]
fn changefeed_paging_resumes_after_cursor() {
    let dir = tmp();
    let s = scope(&dir);
    for i in 0..3 {
        block_on(s.put(rid(&format!("r{i}")), body("note", json!({"i": i}), json!({})), Guards::default())).unwrap();
    }

    // Page 1: one commit's worth of events; not yet at the live edge.
    let p1 = block_on(s.changes(Page { after: None, from: None, limit: Some(1) }, None, None)).unwrap();
    let e1 = p1.value.unwrap();
    assert_eq!(e1.iter().map(|e| sid(&e.subject)).collect::<Vec<_>>(), vec!["r0"]);
    assert_eq!(p1.protocol.head, Some(false));

    // Page 2: resume after the event ordinal -> the remaining events, then head=true.
    let cursor = p1.protocol.cursor.clone().expect("cursor");
    assert_eq!(cursor.0.as_ref(), b"1");
    let p2 = block_on(s.changes(Page { after: Some(cursor), from: None, limit: Some(100) }, None, None)).unwrap();
    let e2 = p2.value.unwrap();
    assert_eq!(e2.iter().map(|e| sid(&e.subject)).collect::<Vec<_>>(), vec!["r1", "r2"]);
    assert_eq!(p2.protocol.head, Some(true));
}

#[test]
fn create_allocates_id_and_resolve_batch() {
    let dir = tmp();
    let s = scope(&dir);
    let w = block_on(s.create(None, body("note", json!({"text": "hi"}), json!({})))).unwrap();
    let allocated = w.value.unwrap();
    assert!(allocated.rev.is_none(), "fs returns an unpinned ref");
    assert_eq!(allocated.scope, Scope::This);

    // client-proposed id too
    block_on(s.create(Some(RequestedId::Exact(Id("note-x".into()))), body("note", json!({"text": "x"}), json!({})))).unwrap();

    let resolved = block_on(s.resolve(&[allocated.clone(), rid("note-x"), rid("does-not-exist")], None))
        .unwrap()
        .value
        .unwrap();
    assert_eq!(resolved.len(), 3);
    assert!(matches!(resolved[0], ResolvedResource::Present(_)));
    assert!(matches!(resolved[1], ResolvedResource::Present(_)));
    assert!(matches!(resolved[2], ResolvedResource::Absent));

    // creating the same client id again is an existence conflict → AlreadyExists (§72:
    // 409 already-exists, distinct from a payload error), carrying the conflicting id.
    let dup = block_on(s.create(Some(RequestedId::Exact(Id("note-x".into()))), body("note", json!({}), json!({}))));
    match dup {
        Err(BdpError::IdentityTaken(r)) => assert_eq!(r.id.0.to_string(), "note-x"),
        other => panic!("re-create same id -> IdentityTaken; got {other:?}"),
    }
}

#[test]
fn patch_then_get() {
    let dir = tmp();
    let s = scope(&dir);
    block_on(s.put(rid("issue-7"), body("issue", json!({"status": "open", "tags": ["a"]}), json!({})), Guards::default())).unwrap();

    let patch = JsonPatch(RawJson(Bytes::from(
        serde_json::to_vec(&json!([
            {"op": "replace", "path": "/body/status", "value": "closed"},
            {"op": "add", "path": "/body/tags/-", "value": "b"},
            {"op": "add", "path": "/metadata/closedBy", "value": "ada"}
        ]))
        .unwrap(),
    )));
    block_on(s.patch(rid("issue-7"), patch, Guards::default())).unwrap();

    let rep = block_on(s.get(&rid("issue-7"), None)).unwrap().value.unwrap();
    assert_eq!(props(&rep), json!({"status": "closed", "tags": ["a", "b"]}));

    // patch of a missing target is an error
    let bad = block_on(s.patch(rid("nope"), JsonPatch(RawJson(Bytes::from_static(b"[]"))), Guards::default()));
    assert!(matches!(bad, Err(BdpError::NotFound(_))));
}

#[test]
fn delete_then_get_is_not_found() {
    let dir = tmp();
    let s = scope(&dir);
    block_on(s.put(rid("d1"), body("issue", json!({}), json!({})), Guards::default())).unwrap();
    block_on(s.delete(rid("d1"), Guards::default())).unwrap();
    assert!(matches!(block_on(s.get(&rid("d1"), None)), Err(BdpError::NotFound(_))));
    // idempotent: deleting again is a no-op success
    assert!(block_on(s.delete(rid("d1"), Guards::default())).is_ok());
}

// ---- list filtering ----------------------------------------------------------

#[test]
fn list_filtering_and_paging() {
    let dir = tmp();
    let s = scope(&dir);
    block_on(s.put(rid("i-open-1"), body("issue", json!({"status": "open", "prio": 1}), json!({})), Guards::default())).unwrap();
    block_on(s.put(rid("i-open-2"), body("issue", json!({"status": "open", "prio": 5}), json!({})), Guards::default())).unwrap();
    block_on(s.put(rid("i-closed"), body("issue", json!({"status": "closed", "prio": 9}), json!({})), Guards::default())).unwrap();

    let fp = |p: &[&str]| FieldPath(p.iter().map(|s| s.to_string()).collect());
    let raw = |v: Value| RawJson(Bytes::from(serde_json::to_vec(&v).unwrap()));

    // status == open AND prio >= 2  -> only i-open-2
    let filter = Filter(vec![
        ListCondition::Compare { field: fp(&["body", "status"]), op: CompareOp::Eq, value: raw(json!("open")) },
        ListCondition::Compare { field: fp(&["body", "prio"]), op: CompareOp::Ge, value: raw(json!(2)) },
    ]);
    let ids = block_on(s.list(&filter, None, Page::default())).unwrap().value.unwrap();
    assert_eq!(ids.len(), 1);
    assert_eq!(&*ids[0].id.id.0, "i-open-2");

    // all open, paged by limit
    let open = Filter(vec![ListCondition::Compare {
        field: fp(&["body", "status"]),
        op: CompareOp::Eq,
        value: raw(json!("open")),
    }]);
    let page1 = block_on(s.list(&open, None, Page { after: None, from: None, limit: Some(1) })).unwrap().value.unwrap();
    assert_eq!(page1.len(), 1);
    assert_eq!(&*page1[0].id.id.0, "i-open-1");
}

// ---- apply: atomic write-set -------------------------------------------------

#[test]
fn apply_commits_all_writes() {
    let dir = tmp();
    let s = scope(&dir);
    let writes = vec![
        Write::Put { target: rid("a"), body: body("issue", json!({"n": 1}), json!({})), guards: Guards::default() },
        Write::Put { target: rid("b"), body: body("issue", json!({"n": 2}), json!({})), guards: Guards::default() },
        Write::Create { requested: Some(RequestedId::Exact(Id("c".into()))), body: body("issue", json!({"n": 3}), json!({})) },
    ];
    let res = block_on(s.apply(&writes)).unwrap().value.unwrap();
    assert_eq!(res, vec![rid("a"), rid("b"), rid("c")], "apply returns the written refs, in order");
    for id in ["a", "b", "c"] {
        assert!(block_on(s.get(&rid(id), None)).is_ok(), "{id} should exist");
    }
}

#[test]
fn apply_is_all_or_nothing_on_failure() {
    let dir = tmp();
    let s = scope(&dir);
    block_on(s.put(rid("keep"), body("issue", json!({"v": "orig"}), json!({})), Guards::default())).unwrap();

    // A write-set that mutates `keep`, adds `new`, then fails on a patch of a missing target.
    let writes = vec![
        Write::Put { target: rid("keep"), body: body("issue", json!({"v": "changed"}), json!({})), guards: Guards::default() },
        Write::Put { target: rid("new"), body: body("issue", json!({"v": "x"}), json!({})), guards: Guards::default() },
        Write::Patch { target: rid("ghost"), patch: JsonPatch(RawJson(Bytes::from_static(b"[]"))), guards: Guards::default() },
    ];
    let err = block_on(s.apply(&writes));
    assert!(matches!(err, Err(BdpError::NotFound(_))), "write-set should fail");

    // Nothing from the failed set landed.
    assert!(matches!(block_on(s.get(&rid("new"), None)), Err(BdpError::NotFound(_))), "new must not exist");
    let keep = block_on(s.get(&rid("keep"), None)).unwrap().value.unwrap();
    assert_eq!(props(&keep), json!({"v": "orig"}), "keep must be unchanged");
}

// ---- durability: reopen reloads from disk ------------------------------------

#[test]
fn reopen_reloads_state_from_disk() {
    let dir = tmp();
    {
        let s = scope(&dir);
        block_on(s.apply(&[
            Write::Put { target: rid("p1"), body: body("issue", json!({"status": "open"}), json!({})), guards: Guards::default() },
            Write::Put { target: rid("p2"), body: body("issue", json!({"status": "done"}), json!({})), guards: Guards::default() },
        ]))
        .unwrap();
        block_on(s.delete(rid("p2"), Guards::default())).unwrap();
    }
    // Fresh handle on the same root: p1 present, p2 gone.
    let s2 = scope(&dir);
    let rep = block_on(s2.get(&rid("p1"), None)).unwrap().value.unwrap();
    assert_eq!(props(&rep), json!({"status": "open"}));
    assert!(matches!(block_on(s2.get(&rid("p2"), None)), Err(BdpError::NotFound(_))));
}

// ---- markdown projection -----------------------------------------------------

/// Write a markdown file directly into the scope's resources dir (as if hand-authored / dropped in).
fn write_md(dir: &TmpDir, id: &str, content: &str) {
    let res = dir.0.join("_this").join("resources");
    fs::create_dir_all(&res).unwrap();
    fs::write(res.join(format!("{id}.md")), content).unwrap();
}

#[test]
fn markdown_file_projected_as_bead() {
    let dir = tmp();
    write_md(
        &dir,
        "note-1",
        "---\nstatus: open\nprio: 2\ntags: [x, y]\n---\n# Title\n\nHello world.",
    );
    let s = scope(&dir); // markdown projection ON by default

    let rep = block_on(s.get(&rid("note-1"), None)).unwrap().value.unwrap();
    assert_eq!(kind_of(&rep), "note"); // default kind for projected markdown
    assert_eq!(
        props(&rep),
        json!({"status": "open", "prio": 2, "tags": ["x", "y"], "body": "# Title\n\nHello world."})
    );

    // it also shows up in list
    let ids = block_on(s.list(&Filter::default(), None, Page::default())).unwrap().value.unwrap();
    assert_eq!(ids.len(), 1);
    assert_eq!(&*ids[0].id.id.0, "note-1");
}

#[test]
fn markdown_projection_can_be_disabled() {
    let dir = tmp();
    write_md(&dir, "note-off", "---\nk: v\n---\nbody");
    let s = FsScope::open_with(dir.0.clone(), Scope::This, FsOptions { markdown: false, markdown_type: "note".into() }).unwrap();
    assert!(matches!(block_on(s.get(&rid("note-off"), None)), Err(BdpError::NotFound(_))));
}

#[test]
fn mutating_markdown_bead_stays_markdown() {
    let dir = tmp();
    write_md(&dir, "m1", "---\nstatus: open\n---\noriginal body");
    let res = dir.0.join("_this").join("resources");
    {
        let s = scope(&dir);
        // md writes are lossless now, so a mutation stays markdown (no promotion to json)
        block_on(s.put(rid("m1"), body("task", json!({"status": "done", "body": "new body"}), json!({})), Guards::default())).unwrap();
    }
    assert!(res.join("m1.md").exists(), "md should remain after mutation");
    assert!(!res.join("m1.json").exists(), "no json shadow");

    // reopen: served from md, full fidelity (kind survived via the bdp: block)
    let s2 = scope(&dir);
    let rep = block_on(s2.get(&rid("m1"), None)).unwrap().value.unwrap();
    assert_eq!(kind_of(&rep), "task");
    assert_eq!(props(&rep), json!({"status": "done", "body": "new body"}));
}

#[test]
fn created_bead_is_written_as_markdown_by_default() {
    let dir = tmp();
    let res = dir.0.join("_this").join("resources");
    let s = scope(&dir); // markdown on by default
    block_on(s.create(Some(RequestedId::Exact(Id("c1".into()))), body("issue", json!({"status": "open"}), json!({})))).unwrap();
    assert!(res.join("c1.md").exists(), "new bead should be written as .md");
    assert!(!res.join("c1.json").exists());
}

#[test]
fn write_roundtrips_through_markdown() {
    let dir = tmp();
    {
        let s = scope(&dir);
        block_on(s.put(
            rid("rt"),
            body("issue", json!({"status": "open", "tags": ["a", "b"], "body": "# Notes\n\ndetail"}), json!({"src": "api"})),
            Guards::default(),
        ))
        .unwrap();
    }
    // Reopen and confirm the whole envelope — type path, authority, body (incl. the prose) and
    // metadata — survived the markdown write.
    let s2 = scope(&dir);
    let rep = block_on(s2.get(&rid("rt"), None)).unwrap().value.unwrap();
    assert_eq!(kind_of(&rep), "issue");
    assert_eq!(props(&rep), json!({"status": "open", "tags": ["a", "b"], "body": "# Notes\n\ndetail"}));
    assert_eq!(&*rep.authority.as_ref().expect("authority").id.0, "pkg:issue");
    let m: serde_json::Value =
        serde_json::from_slice(rep.metadata.as_ref().expect("metadata").0.as_ref()).unwrap();
    assert_eq!(m, json!({"src": "api"}));
}

#[test]
fn json_wins_over_markdown_for_same_id() {
    let dir = tmp();
    // force a json-backed bead (markdown off), then drop a competing .md with the same id
    {
        let s = FsScope::open_with(dir.0.clone(), Scope::This, FsOptions { markdown: false, markdown_type: "note".into() }).unwrap();
        block_on(s.put(rid("dup"), body("issue", json!({"src": "json"}), json!({})), Guards::default())).unwrap();
    }
    write_md(&dir, "dup", "---\nsrc: markdown\n---\nbody");
    let s2 = scope(&dir); // markdown on
    let rep = block_on(s2.get(&rid("dup"), None)).unwrap().value.unwrap();
    assert_eq!(props(&rep), json!({"src": "json"}), "json authoritative over md");
}

// ---- derived edge index (refs are bare ResourceIds, §80) --------------------

#[test]
fn edges_are_derived_on_write() {
    let dir = tmp();
    let s = scope(&dir);
    block_on(s.put(
        rid("task-1"),
        body("task", json!({"blocks": {"id": "task-2"}, "owner": {"id": "alice"}}), json!({})),
        Guards::default(),
    ))
    .unwrap();
    let mut edges = s.edges_for("task-1");
    edges.sort_by(|a, b| a.fromprop.cmp(&b.fromprop));
    assert_eq!(edges.len(), 2);
    assert_eq!(edges[0].fromprop, "blocks");
    assert_eq!(edges[0].to_id, "task-2");
    assert_eq!(edges[1].fromprop, "owner");
    assert_eq!(edges[1].to_id, "alice");
}

#[test]
fn list_over_limit_condition_is_limit_exceeded() {
    let dir = tmp();
    let s = scope(&dir);
    // A resource that WOULD match, to prove the verdict is up front and not data-dependent.
    block_on(s.put(rid("n1"), body("note", json!({"text": "hello"}), json!({})), Guards::default())).unwrap();

    // fs advertises `Matches` = Substring + Glob, NOT Regex. A Regex matcher is OUTSIDE THE
    // ADVERTISED VOCABULARY rather than past a bound — no smaller request succeeds — so
    // `InvalidParameter` (400 `invalid-parameter`, ea2495c6 + ae703386), not Unprocessable and not
    // not_implemented. `list` declares [400] and never 422, so the status this once expected was
    // one the operation does not declare. Mirrors pg.
    let f = Filter(vec![ListCondition::Matches {
        field: FieldPath(vec!["body".into(), "text".into()]),
        pattern: "hel.o".into(),
        using: MatchKind::Regex,
    }]);
    let r = block_on(s.list(&f, None, Page::default()));
    match r {
        Err(BdpError::InvalidParameter { param, .. }) => {
            // The unsupported dimension is fs's matcher set (Substring+Glob, not Regex), not
            // the condition-kind set it advertises in full. Outside a vocabulary, not past a
            // bound, so 400 `invalid-parameter` (ea2495c6 + ae703386); `param` names the Filter sent.
            assert_eq!(param, "where");
        }
        other => panic!("regex matcher -> InvalidParameter; got {other:?}"),
    }
}

// ---- v0.2.3: write guards, root-addressed patch, relationships ----------------

#[test]
fn if_absent_guard_is_create_if_absent_and_put_only() {
    let dir = tmp();
    let s = scope(&dir);
    // Nothing there: the guard passes and the write lands.
    block_on(s.put(rid("g1"), body("issue", json!({"v": 1}), json!({})), Guards::if_absent())).unwrap();
    // Now something is: the same guarded put collides with ONE id-taken code.
    match block_on(s.put(rid("g1"), body("issue", json!({"v": 2}), json!({})), Guards::if_absent())) {
        Err(BdpError::IdentityTaken(r)) => assert_eq!(&*r.id.0, "g1"),
        other => panic!("guarded put over a live id -> IdentityTaken; got {other:?}"),
    }
    // The refused write changed nothing.
    let rep = block_on(s.get(&rid("g1"), None)).unwrap().value.unwrap();
    assert_eq!(props(&rep), json!({"v": 1}));

    // ifAbsent is a `put` guard: patch and delete must refuse it rather than ignore it.
    let patch = JsonPatch(RawJson(Bytes::from_static(b"[]")));
    assert!(matches!(
        block_on(s.patch(rid("g1"), patch, Guards::if_absent())),
        Err(BdpError::Unprocessable(_))
    ));
    assert!(matches!(
        block_on(s.delete(rid("g1"), Guards::if_absent())),
        Err(BdpError::Unprocessable(_))
    ));
}

#[test]
fn precondition_state_guard_gates_the_write() {
    let dir = tmp();
    let s = scope(&dir);
    block_on(s.put(rid("p-1"), body("issue", json!({"status": "open"}), json!({})), Guards::default())).unwrap();

    let fp = |p: &[&str]| FieldPath(p.iter().map(|s| s.to_string()).collect());
    let raw = |v: Value| RawJson(Bytes::from(serde_json::to_vec(&v).unwrap()));
    let want = |status: &str| Guards {
        precondition: Some(Filter(vec![ListCondition::Compare {
            field: fp(&["body", "status"]),
            op: CompareOp::Eq,
            value: raw(json!(status)),
        }])),
        ..Default::default()
    };

    // A guard the current state does not satisfy: 412, and NO change.
    match block_on(s.put(rid("p-1"), body("issue", json!({"status": "done"}), json!({})), want("closed"))) {
        Err(BdpError::PreconditionFailed { id, .. }) => assert_eq!(&*id.id.0, "p-1"),
        other => panic!("missed precondition -> PreconditionFailed; got {other:?}"),
    }
    let rep = block_on(s.get(&rid("p-1"), None)).unwrap().value.unwrap();
    assert_eq!(props(&rep), json!({"status": "open"}), "a refused write leaves the state alone");

    // A guard it does satisfy: the write lands.
    block_on(s.put(rid("p-1"), body("issue", json!({"status": "done"}), json!({})), want("open"))).unwrap();
    let rep = block_on(s.get(&rid("p-1"), None)).unwrap().value.unwrap();
    assert_eq!(props(&rep), json!({"status": "done"}));

    // Delete carries the state guard too.
    assert!(matches!(
        block_on(s.delete(rid("p-1"), want("open"))),
        Err(BdpError::PreconditionFailed { .. })
    ));
    block_on(s.delete(rid("p-1"), want("done"))).unwrap();
    assert!(matches!(block_on(s.get(&rid("p-1"), None)), Err(BdpError::NotFound(_))));
}

#[test]
fn if_revision_guard_is_refused_as_over_limit() {
    // fs advertises `if_match: false` on every write guard — it mints no revisions, so there is no
    // revision to match. A request carrying one is OVER-LIMIT, never a silent pass.
    let dir = tmp();
    let s = scope(&dir);
    block_on(s.put(rid("r-1"), body("issue", json!({"v": 1}), json!({})), Guards::default())).unwrap();
    match block_on(s.put(
        rid("r-1"),
        body("issue", json!({"v": 2}), json!({})),
        Guards::if_revision(Rev("whatever".into())),
    )) {
        Err(BdpError::InvalidParameter { param, .. }) => assert_eq!(param, "ifMatch"),
        other => panic!("ifRevision on an unversioned scope -> InvalidParameter; got {other:?}"),
    }
    // And the advertised set says so, so a client can tell before asking.
    let caps = s.capabilities();
    let put = caps
        .iter()
        .find_map(|c| match c {
            PrimitiveCapabilities::Put(p) => Some(p),
            _ => None,
        })
        .expect("put advertised");
    assert!(!put.if_match, "fs must advertise if_match:false");
    assert!(put.if_none_match && put.precondition, "ifAbsent + precondition ARE honored");
}

#[test]
fn patch_can_retype_through_root_addressing() {
    // 0.2.3: `/type` and `/authority` are mutated by the root-addressed patch and nothing else —
    // there are no distinct arguments for them.
    let dir = tmp();
    let s = scope(&dir);
    block_on(s.put(rid("t-1"), body("issue", json!({"v": 1}), json!({})), Guards::default())).unwrap();
    let patch = JsonPatch(RawJson(Bytes::from(
        serde_json::to_vec(&json!([
            {"op": "replace", "path": "/type", "value": "issue/bug"},
            {"op": "replace", "path": "/authority", "value": {"id": "pkg:issue/bug"}}
        ]))
        .unwrap(),
    )));
    block_on(s.patch(rid("t-1"), patch, Guards::default())).unwrap();
    let rep = block_on(s.get(&rid("t-1"), None)).unwrap().value.unwrap();
    assert_eq!(kind_of(&rep), "issue/bug");
    assert_eq!(&*rep.authority.as_ref().expect("authority").id.0, "pkg:issue/bug");
    assert_eq!(props(&rep), json!({"v": 1}), "the body is untouched by an envelope patch");
}

#[test]
fn is_type_filter_tests_the_type_path_by_prefix() {
    // The type path IS the meaning: `issue/bug` is a bug, which is an issue. Non-exact is a prefix
    // test, exact is equality — the same lowering pg and inmem use.
    let dir = tmp();
    let s = scope(&dir);
    block_on(s.put(rid("k-bug"), body("issue/bug", json!({}), json!({})), Guards::default())).unwrap();
    block_on(s.put(rid("k-note"), body("note", json!({}), json!({})), Guards::default())).unwrap();

    let ids = |f: Filter| {
        let mut v: Vec<String> = block_on(s.list(&f, None, Page::default()))
            .unwrap()
            .value
            .unwrap()
            .iter()
            .map(|r| r.id.id.0.to_string())
            .collect();
        v.sort();
        v
    };
    let sub = Filter(vec![ListCondition::IsType { r#type: TypeRef::bare("issue"), r#match: TypeMatch::IsA }]);
    assert_eq!(ids(sub), vec!["k-bug"], "a subtype matches its supertype prefix");
    let interior = Filter(vec![ListCondition::IsType { r#type: TypeRef::bare("issue"), r#match: TypeMatch::Exact }]);
    assert!(ids(interior).is_empty(), "exact does not widen to subtypes");
    let leaf = Filter(vec![ListCondition::IsType { r#type: TypeRef::bare("issue/bug"), r#match: TypeMatch::Exact }]);
    assert_eq!(ids(leaf), vec!["k-bug"]);
}

#[test]
fn relationship_resource_yields_source_to_target_adjacency() {
    // A body carrying a structural source/target PAIR is a relationship: ONE row, tail = source,
    // head = target, so a single hop over it IS the relationship step.
    let dir = tmp();
    let s = scope(&dir);
    let rel = body(
        "Dependency",
        json!({"source": {"id": "issue-a"}, "target": {"id": "issue-b"}}),
        json!({}),
    );
    block_on(s.put(rid("dep-1"), rel, Guards::default())).unwrap();

    let rows = s.edges_for("dep-1");
    assert_eq!(rows.len(), 1, "a relationship contributes exactly one row, not two");
    assert_eq!(rows[0].from_id.as_deref(), Some("issue-a"), "tail IS the source");
    assert_eq!(rows[0].to_id, "issue-b", "head IS the target");
    assert_eq!(rows[0].edge_id.as_deref(), Some("dep-1"), "keyed by the relationship's own id");
    assert_eq!(rows[0].family, "Dependency", "the relationship type is the traversal family");
}

#[test]
fn deleting_a_structural_endpoint_cascades_to_the_relationship() {
    let dir = tmp();
    let s = scope(&dir);
    block_on(s.put(rid("issue-a"), body("issue", json!({}), json!({})), Guards::default())).unwrap();
    block_on(s.put(rid("issue-b"), body("issue", json!({}), json!({})), Guards::default())).unwrap();
    block_on(s.put(
        rid("dep-1"),
        body(
            "Dependency",
            json!({"source": {"id": "issue-a"}, "target": {"id": "issue-b"}}),
            json!({}),
        ),
        Guards::default(),
    ))
    .unwrap();
    // A SOFT reference at the same target, for contrast.
    block_on(s.put(
        rid("note-1"),
        body("note", json!({"about": {"id": "issue-b"}}), json!({})),
        Guards::default(),
    ))
    .unwrap();
    assert_eq!(s.edges_for("dep-1").len(), 1);

    block_on(s.delete(rid("issue-b"), Guards::default())).unwrap();
    assert!(s.edges_for("dep-1").is_empty(), "a relationship never outlives a structural endpoint");
    assert_eq!(s.edges_for("note-1").len(), 1, "a soft reference tolerates a dangling target");
}

#[test]
fn reusable_id_model_is_declared_and_frees_the_id() {
    let dir = tmp();
    let s = scope(&dir);
    // This scope declares `idModel: reusable`, and that declaration IS the contract: a delete frees
    // the id, so a later read is NotFound (404, never 410) and a re-create at that id succeeds. The
    // versioned backends declare `permanent` and are terminal instead.
    //
    // READ AGAINST APPENDIX E THIS TEST LOOKS LIKE A CONFORMANCE VIOLATION, and it is not. Guarantee
    // 1 says "a stable identity per resource — never reused"; the re-create at the bottom of this
    // test is precisely a reuse. The guarantee is not unconditional: `IdModel` exists to make it
    // optional, and declaring `reusable` is conformant (the spec says so outright — "Stating
    // `reusable` is conformant; claiming `permanent` and reusing an id is not"). Guarantee 14's
    // tombstone is relaxed the same way. bdp#418 conditions both entries so the list stops
    // asserting them flatly; this test keys on the DECLARED TRAIT, which it asserts on the first
    // line below, so it is correct independently of that wording.
    //
    // The assertion order matters and is not cosmetic: the trait is checked FIRST, so this can never
    // become a test that merely observes whatever the backend happens to do with a retired id.
    assert_eq!(s.scope_capabilities().id_model, IdModel::Reusable, "fs declares reusable");
    // And the id model obliges a guard ON delete, which this scope satisfies with `precondition` —
    // the only one available to it, since `ifRevision` needs revision identity it does not have.
    let del = s
        .capabilities()
        .into_iter()
        .find_map(|c| match c {
            PrimitiveCapabilities::Delete(d) => Some(d),
            _ => None,
        })
        .expect("delete advertised");
    assert!(del.precondition, "a reusable scope offering delete must advertise a guard ON delete");

    block_on(s.put(rid("gone"), body("issue", json!({"v": 1}), json!({})), Guards::default())).unwrap();
    block_on(s.delete(rid("gone"), Guards::default())).unwrap();
    match block_on(s.get(&rid("gone"), None)) {
        Err(BdpError::NotFound(_)) => {}
        other => panic!("under `reusable` a deleted id reads as NotFound, not Erased; got {other:?}"),
    }
    // The id is free again — the cost of the relaxation, and why it is advertised.
    block_on(s.create(Some(RequestedId::Exact(Id("gone".into()))), body("issue", json!({"v": 2}), json!({})))).unwrap();
    let rep = block_on(s.get(&rid("gone"), None)).unwrap().value.unwrap();
    assert_eq!(props(&rep), json!({"v": 2}));
}

#[test]
fn an_unscoped_ref_resolves_to_the_holders_scope() {
    // §80: a reference is a BARE `ResourceId` — `{id, scope?}` — not a `{"$ref": …}` wrapper.
    // §82: an unscoped ref belongs to the HOLDER's scope, not to the empty scope.
    //
    // Both landed in `cleanroom` while the v0.2.3 work was being written, and this
    // branch's wholesale rewrite of `store.rs` had silently reverted them. This pins them so the
    // same rewrite cannot drop them again — a regression that reverts other landed work is
    // worse than a bug, because nothing fails: the tests were green with the wrapper too.
    let dir = tmp();
    let s = scope(&dir);
    block_on(s.put(
        rid("holder"),
        body("task", json!({"blocks": {"id": "target-1"}, "elsewhere": {"id": "target-2", "scope": "other"}}), json!({})),
        Guards::default(),
    ))
    .unwrap();

    let mut rows = s.edges_for("holder");
    rows.sort_by(|a, b| a.fromprop.cmp(&b.fromprop));
    assert_eq!(rows.len(), 2, "both bare refs were recognized: {rows:?}");

    let blocks = rows.iter().find(|r| r.fromprop == "blocks").expect("blocks edge");
    assert_eq!(blocks.to_id, "target-1");
    // The holder is in `Scope::This`, whose on-disk key is the empty string — so the assertion that
    // matters is that an unscoped ref takes the HOLDER's scope rather than being left unresolved.
    assert_eq!(blocks.to_scope, scope_key_of_this(), "unscoped ref takes the holder's scope");

    let elsewhere = rows.iter().find(|r| r.fromprop == "elsewhere").expect("elsewhere edge");
    assert_eq!(elsewhere.to_scope, "other", "an explicit scope is honored, not overridden");
}

/// The on-disk key for `Scope::This`, which is what an unscoped ref in a `This`-scoped store resolves
/// to. Kept as a helper so the test states the rule rather than a magic string.
fn scope_key_of_this() -> String {
    String::new()
}

// ---------------------------------------------------------------------------------------------
// §80/§82, ported VERBATIM IN SUBSTANCE from `cleanroom` during the v0.2.3 merge.
//
// Both of these existed on `cleanroom` and NEITHER had a counterpart on this branch. That is the
// whole reason they are here rather than being dropped as "already covered":
//
//   * `the_old_ref_wrapper_is_not_a_reference` — the NEGATIVE half of §80. Nothing on this branch
//     asserted that the dropped `{"$ref": …}` prototype wrapper is now an ordinary record. The
//     parser happens to get it right (it reads a top-level `id`, which the wrapper has not), but
//     "happens to" is not a test, and a future rewrite has no way to learn the rule.
//   * `an_unscoped_ref_in_a_named_scope_takes_that_scope` — the STRONG form of §82. This branch's
//     own version uses a `This`-scoped store, whose on-disk key is the EMPTY STRING, so its
//     assertion cannot tell "resolved to the holder's scope" from "left unresolved" — which is
//     precisely the bug §82 fixed. A named scope gives the key a value that differs from the
//     failure mode, so the assertion can actually fail.
// ---------------------------------------------------------------------------------------------

#[test]
fn the_old_ref_wrapper_is_not_a_reference() {
    let dir = tmp();
    let s = scope(&dir);
    block_on(s.put(
        rid("holder"),
        body(
            "task",
            json!({
                // §80: a bare `ResourceId` (`scope` optional) IS a reference, so it derives an edge.
                "assignee": {"scope": "people", "id": "ada"},
                // The dropped prototype wrapper is a plain record now, so it derives NOTHING.
                "legacy": {"$ref": {"id": "task-2"}},
            }),
            json!({}),
        ),
        Guards::default(),
    ))
    .unwrap();

    let edges = s.edges_for("holder");
    assert_eq!(edges.len(), 1, "only the bare ref is an edge; the old wrapper is not: {edges:?}");
    assert_eq!(edges[0].fromprop, "assignee");
    assert_eq!(edges[0].to_scope, "people", "an explicit scope on a bare ref is carried");
    assert_eq!(edges[0].to_id, "ada");
}

#[test]
fn an_unscoped_ref_in_a_named_scope_takes_that_scope() {
    let dir = tmp();
    // A NAMED scope, deliberately: its on-disk key is "team", which is distinguishable from the
    // empty string a failure would leave behind.
    let s = FsScope::open(dir.0.clone(), Scope::Named(ScopeName("team".into()))).unwrap();
    block_on(s.put(
        // `rid` is `Scope::This`, which is in-scope for any store.
        rid("mgr"),
        body("person", json!({"reports_to": {"id": "boss"}}), json!({})),
        Guards::default(),
    ))
    .unwrap();

    let edges = s.edges_for("mgr");
    assert_eq!(edges.len(), 1, "the unscoped bare ref derived an edge: {edges:?}");
    assert_eq!(edges[0].to_id, "boss");
    assert_eq!(edges[0].to_scope, "team", "unscoped bare ref takes the HOLDER's scope, not \"\"");
}

// ---- export / import ------------------------------------------------------------

#[test]
fn export_round_trips_current_state_into_a_second_store() {
    let a = tmp();
    let sa = scope(&a);
    block_on(sa.create(Some(RequestedId::Exact(Id("e1".into()))), body("issue/task", json!({"n": 1}), json!({})))).unwrap();
    block_on(sa.create(Some(RequestedId::Exact(Id("e2".into()))), body("issue/task", json!({"n": 2}), json!({})))).unwrap();

    let stream = block_on(sa.export(&Filter::default(), None, false, Page::default()))
        .unwrap()
        .value
        .expect("an export stream");

    // The reader's obligation holds on what this store emits — begin, two records, terminator whose
    // count agrees. A store that emitted a stream its own importer must refuse would be worse than
    // one that exported nothing.
    assert_eq!(ExportRecord::check_terminated(&stream), Ok(2));
    assert!(matches!(stream.first(), Some(ExportRecord::Begin(_))));

    // IMPORT INTO A FRESH STORE, not back into the same one. Re-importing into the source passes
    // even if import writes nothing at all, because the resources are already there — the one
    // shape of this test that proves nothing.
    let b = tmp();
    let sb = scope(&b);
    let ack = block_on(sb.import(&stream, ImportStrategy::default())).unwrap().value.expect("an ack");
    assert!(ack.complete && ack.tallies.imported == 2, "{ack:?}");

    let ids = block_on(sb.list(&Filter::default(), None, Page::default())).unwrap().value.unwrap();
    assert_eq!(ids.len(), 2, "both resources arrived");
    let got = block_on(sb.get(&ResourceId::head(Scope::This, Id("e2".into())), None)).unwrap().value.unwrap();
    let props: Value = serde_json::from_slice(&got.body.0).unwrap();
    assert_eq!(props["n"], json!(2), "and the body survived, not just the id");
    assert_eq!(&*got.r#type.0, "issue/task", "with its type");
}

#[test]
fn a_history_export_is_refused_rather_than_downgraded() {
    let d = tmp();
    let s = scope(&d);
    block_on(s.create(Some(RequestedId::Exact(Id("h".into()))), body("issue/task", json!({"n": 1}), json!({})))).unwrap();

    // THE FAILURE THIS GUARDS is silent success: an unversioned store cannot export history, and
    // serving current state instead would return a well-formed stream that is not the backup the
    // caller asked for — undetectable from the stream itself, and discovered at restore time.
    match block_on(s.export(&Filter::default(), None, true, Page::default())) {
        Err(BdpError::InvalidParameter { param, .. }) => assert_eq!(param, "revisions"),
        Ok(_) => panic!("a history export must be refused by an unversioned store, not downgraded"),
        other => panic!("expected InvalidParameter; got {other:?}"),
    }

    // And the advertisement agrees with the behaviour, which is the pairing that makes the refusal
    // discoverable before it is hit.
    let export_caps = s
        .capabilities()
        .into_iter()
        .find_map(|c| match c {
            PrimitiveCapabilities::Export(x) => Some(x),
            _ => None,
        })
        .expect("export is advertised");
    assert!(!export_caps.revisions, "advertised revisions:false, matching the refusal");
}

#[test]
fn import_refuses_a_truncated_stream_before_writing_anything() {
    let d = tmp();
    let s = scope(&d);
    let rep = {
        let src = tmp();
        let ss = scope(&src);
        block_on(ss.create(Some(RequestedId::Exact(Id("t1".into()))), body("issue/task", json!({"n": 1}), json!({})))).unwrap();
        let stream = block_on(ss.export(&Filter::default(), None, false, Page::default())).unwrap().value.unwrap();
        match &stream[1] {
            ExportRecord::Record(r) => r.clone(),
            other => panic!("expected a record line, got {other:?}"),
        }
    };

    // A stream CUT before its terminator. "MUST NOT treat it as whole" is not satisfied by a
    // refusal that has already written half, so the store must be untouched afterwards — which is
    // the half a status-only assertion would miss.
    let rep2 = rep.clone();
    let truncated = vec![
        ExportRecord::Begin(ExportBegin { change_ordinal: None, cursor: Cursor(Bytes::from_static(b"cut")), filtered: false, projected: false }),
        ExportRecord::Record(rep),
    ];
    match block_on(s.import(&truncated, ImportStrategy::default())) {
        Err(BdpError::Unprocessable(d)) => assert!(d.contains("import"), "{d}"),
        other => panic!("expected Unprocessable for a truncated stream; got {other:?}"),
    }
    let ids = block_on(s.list(&Filter::default(), None, Page::default())).unwrap().value.unwrap();
    assert!(ids.is_empty(), "a refused import must leave the store untouched, found {ids:?}");

    // HistoryRestore is advertised false and answers not_implemented rather than faulting, so a
    // caller can tell "this store does not do that" from "your stream was bad".
    // A history stream (two records for one id) is DECLINED — inferred from the stream, since rc1
    // removed the caller's mode field. An unversioned store could not restore a chain even in
    // principle, so declining beats collapsing it to the last revision.
    let two_for_one = vec![
        ExportRecord::Record(rep2.clone()),
        ExportRecord::Record(rep2),
        ExportRecord::End(ExportEnd { count: 2 }),
    ];
    // 400 `invalid-parameter`, NOT 405/501. `import` is an offered primitive; what is unoffered
    // is a MODE of it. This asserted `not_implemented` until it was caught that it conflated an
    // absent OP with an unadvertised MODE of a present one, then asserted 422 on the
    // advertise/enforce dual. ae703386 (PR #460, 2026-11-27) kept the first correction and
    // overturned the second: 422 is for a NUMERIC bound that shrinking fixes, and no smaller
    // history stream is accepted here. The obligation never moved; only the register did, twice.
    match block_on(s.import(&two_for_one, ImportStrategy::default())) {
        Err(BdpError::InvalidParameter { param, .. }) => assert_eq!(param, "historyRestore"),
        other => panic!("a history stream must be refused 400 invalid-parameter, not 405/501; got {other:?}"),
    }
}

/// A BRAND-NEW store's changefeed is EMPTY, not an error.
///
/// `git log` exits non-zero on an unborn HEAD, so a store that has never been written answered
/// `Backend("git log … does not have any commits yet")` where the honest answer is a feed with
/// nothing on it. Every other read on a fresh store already answers emptily, so the changefeed was
/// the one surface where "new" and "broken" were indistinguishable.
///
/// It stayed invisible because an ADVERTISED op is only ever asked whether it answers
/// `not_implemented`, and a `Backend` error is not that. It surfaced when a throwaway caps remap
/// made the changefeed unadvertised and the conformance probe started asking the other question —
/// so the test asserts the value, which is what nobody was checking.
#[test]
fn a_fresh_stores_changefeed_is_empty_rather_than_a_git_error() {
    let d = tmp();
    let s = scope(&d);

    let feed = block_on(s.changes(Page::default(), None, None))
        .expect("a store with no commits has an empty feed, not a backend failure");
    assert!(!feed.not_implemented, "fs implements the changefeed");
    let evs = feed.value.expect("an empty feed is still a feed, not an absent one");
    assert!(evs.is_empty(), "nothing has been written yet, got {} events", evs.len());
    // And it is CAUGHT UP, not mid-walk: an empty feed has been read to its end.
    assert_eq!(feed.protocol.head, Some(true), "an empty feed is at its head");

    // The same store answers normally once written, so the unborn-HEAD branch is not swallowing a
    // real log — this is the half that would catch a guard left permanently on.
    block_on(s.put(rid("alpha"), body("issue", json!({"n": 1}), json!({})), Guards::default())).unwrap();
    let feed = block_on(s.changes(Page::default(), None, None)).unwrap();
    assert_eq!(feed.value.unwrap().len(), 1, "the first write reaches the feed");
}

/// THE UNADVERTISED HALF of the acyclicity pairing: `bdp-fs` declares
/// `Apply(ApplyCaps { acyclicity: false })`, so it must NOT enforce acyclicity.
///
/// inmem and pg advertise `true` and reject a cycle (their own suites cover that half). Nothing
/// checked the other direction, and an unchecked `false` is the arm where a capability drifts into
/// being honest only by accident — the advertisement discriminates across backends, so both halves
/// have to be pinned or neither is evidence.
///
/// I reached this by constructing it rather than by grepping `bdp-fs` for a cycle check and
/// reading the empty result as the answer. That inference is the exact mistake I made earlier
/// today in the other direction.
#[test]
fn fs_advertises_no_acyclicity_and_therefore_accepts_a_cycle() {
    let dir = tmp();
    let s = scope(&dir);

    let advertises_acyclicity = s
        .capabilities()
        .iter()
        .any(|c| matches!(c, PrimitiveCapabilities::Apply(ApplyCaps { acyclicity: true, .. })));
    assert!(!advertises_acyclicity, "this test pins the FALSE arm; fs must not advertise acyclicity");

    // A -> B, then B -> A. Under an enforcing backend the second write is Conflict(Cycle).
    block_on(s.put(rid("A"), body("task", json!({"dependsOn": {"id": "B"}}), json!({})), Guards::default()))
        .expect("A -> B must apply");
    let closing = block_on(s.put(
        rid("B"),
        body("task", json!({"dependsOn": {"id": "A"}}), json!({})),
        Guards::default(),
    ));

    match closing {
        Ok(_) => {}
        Err(BdpError::Conflict(ConstraintViolation::Cycle { .. })) => panic!(
            "fs enforced acyclicity while advertising false — the advertisement is dishonest, \
             which is a Q2 breach (unadvertised must mean not implemented)"
        ),
        Err(other) => panic!("the closing write must simply apply here; got {other:?}"),
    }

    // and the cycle really is in the store, so the Ok above is acceptance, not a silent drop
    let b = block_on(s.get(&rid("B"), None)).unwrap().value.unwrap();
    assert!(
        String::from_utf8_lossy(&b.body.0).contains("dependsOn"),
        "the accepted write must be observable, else Ok proved nothing"
    );
}

/// This scope keeps no tombstones, so it advertises `revive: false` and refuses the option.
#[test]
fn revive_is_advertised_false_and_refused() {
    let dir = tmp();
    let s = scope(&dir);
    let advertised = s.capabilities().into_iter().find_map(|c| match c {
        PrimitiveCapabilities::Put(p) => Some(p.revive),
        _ => None,
    });
    assert_eq!(advertised, Some(false));
    let revive = Guards { revive: true, ..Default::default() };
    let got = block_on(s.put(rid("a"), body("note", json!({}), json!({})), revive));
    assert!(
        matches!(got, Err(BdpError::InvalidParameter { ref param, .. }) if param == "revive"),
        "got {got:?}"
    );
}

#[test]
fn not_matches_where_the_inner_condition_does_not() {
    let dir = tmp();
    let s = scope(&dir);
    for (id, b) in [("yes", json!({"pinned": true})), ("no", json!({"pinned": false})), ("unset", json!({}))] {
        block_on(s.put(rid(id), body("note", b, json!({})), Guards::default())).unwrap();
    }
    let not_pinned = Filter(vec![ListCondition::Not {
        condition: Box::new(ListCondition::Compare {
            field: FieldPath(vec!["body".into(), "pinned".into()]),
            op: CompareOp::Eq,
            value: RawJson(Bytes::from_static(b"true")),
        }),
    }]);
    let hits = block_on(s.list(&not_pinned, None, Page::default())).unwrap().value.unwrap();
    let mut ids: Vec<&str> = hits.iter().map(|r| r.id.id.0.as_ref()).collect();
    ids.sort();
    assert_eq!(ids, ["no", "unset"]);
}

#[test]
fn an_inexact_number_is_refused() {
    let dir = tmp();
    let s = scope(&dir);
    let mut b = body("note", json!({}), json!({}));
    b.body = RawJson(Bytes::from_static(br#"{"n":18446744073709551616}"#));
    let got = block_on(s.put(rid("a"), b, Guards::default()));
    assert!(matches!(got, Err(BdpError::Conflict(ConstraintViolation::Fidelity { .. }))), "got {got:?}");
}

/// No change means no rewrite: the timestamps stay put and the feed gains nothing.
#[test]
fn a_write_equal_as_a_json_value_writes_nothing() {
    let dir = tmp();
    let s = scope(&dir);
    let write = |b: &str| {
        let mut cb = body("note", json!({}), json!({}));
        cb.body = RawJson(Bytes::from(b.to_string()));
        block_on(s.put(rid("eq"), cb, Guards::default())).unwrap();
    };
    write(r#"{"n":1,"l":[100]}"#);
    let events = || block_on(s.changes(Page::default(), None, None)).unwrap().value.unwrap().len();
    let read = || block_on(s.get(&rid("eq"), None)).unwrap().value.unwrap();
    let (before, first) = (events(), read());
    write(r#"{ "l": [1e2], "n": 1.0 }"#);
    let patch = JsonPatch(RawJson(Bytes::from_static(br#"[{"op":"replace","path":"/body/n","value":1}]"#)));
    block_on(s.patch(rid("eq"), patch, Guards::default())).unwrap();
    assert_eq!(events(), before);
    assert_eq!(read().body.0, first.body.0, "the stored text was not rewritten");
    write(r#"{"n":2}"#);
    assert_eq!(events(), before + 1);
}

#[test]
fn an_ad_hoc_type_is_never_a_subtype_of_a_core_type() {
    let dir = tmp();
    let s = scope(&dir);
    let mut adhoc = body("channel/custom", json!({}), json!({}));
    adhoc.authority = None;
    block_on(s.put(rid("adhoc"), adhoc, Guards::default())).unwrap();
    let is_a = Filter(vec![ListCondition::IsType { r#type: TypeRef::bare("channel"), r#match: TypeMatch::IsA }]);
    let hits = block_on(s.list(&is_a, None, Page::default())).unwrap().value.unwrap();
    assert!(hits.is_empty(), "{hits:?}");
}

#[test]
fn equality_is_by_json_value_not_by_text() {
    let dir = tmp();
    let s = scope(&dir);
    for (id, v) in [("num", json!(1)), ("str", json!("1"))] {
        block_on(s.put(rid(id), body("t", json!({ "v": v }), json!({})), Guards::default())).unwrap();
    }
    for value in ["1", "1.0"] {
        let f = Filter(vec![ListCondition::Compare {
            field: FieldPath(vec!["body".into(), "v".into()]),
            op: CompareOp::Eq,
            value: RawJson(Bytes::from(value.to_string())),
        }]);
        let hits = block_on(s.list(&f, None, Page::default())).unwrap().value.unwrap();
        let got: Vec<&str> = hits.iter().map(|r| r.id.id.0.as_ref()).collect();
        assert_eq!(got, ["num"], "{value}");
    }
}

/// A `null` member is present, and only `missing` matches an absent one.
#[test]
fn a_null_member_is_present_and_absence_matches_only_missing() {
    let dir = tmp();
    let s = scope(&dir);
    for (id, b) in [("nil", json!({ "v": null })), ("none", json!({}))] {
        let mut cb = body("t", b, json!({}));
        cb.authority = None;
        block_on(s.put(rid(id), cb, Guards::default())).unwrap();
    }
    let field = || FieldPath(vec!["body".into(), "v".into()]);
    let one = || RawJson(Bytes::from_static(b"1"));
    for (cond, ids) in [
        (ListCondition::Has { field: field() }, vec!["nil"]),
        (ListCondition::Missing { field: field() }, vec!["none"]),
        (ListCondition::Compare { field: field(), op: CompareOp::Ne, value: one() }, vec!["nil"]),
        (ListCondition::Excludes { field: field(), value: one() }, vec!["nil"]),
        (ListCondition::Has { field: FieldPath(vec!["authority".into()]) }, vec![]),
    ] {
        let hits = block_on(s.list(&Filter(vec![cond.clone()]), None, Page::default())).unwrap().value.unwrap();
        let got: Vec<&str> = hits.iter().map(|r| r.id.id.0.as_ref()).collect();
        assert_eq!(got, ids, "{cond:?}");
    }
}

/// `in` matches any element by JSON value, so a caller who wants a value as text or as a literal
/// sends both. bd's `--metadata-field` depends on it.
#[test]
fn in_with_a_mixed_array_matches_each_element_by_json_value() {
    let dir = tmp();
    let s = scope(&dir);
    for (id, v) in [
        ("num", json!(1)),
        ("num_text", json!("1")),
        ("flag", json!(true)),
        ("flag_text", json!("true")),
        ("nil", json!(null)),
        ("nil_text", json!("null")),
        ("other", json!(2)),
    ] {
        block_on(s.put(rid(id), body("t", json!({}), json!({ "n": v })), Guards::default())).unwrap();
    }
    for (value, ids) in [
        (r#"["1",1]"#, ["num", "num_text"]),
        (r#"["true",true]"#, ["flag", "flag_text"]),
        (r#"["null",null]"#, ["nil", "nil_text"]),
    ] {
        let f = Filter(vec![ListCondition::Compare {
            field: FieldPath(vec!["metadata".into(), "n".into()]),
            op: CompareOp::In,
            value: RawJson(Bytes::from(value.to_string())),
        }]);
        let hits = block_on(s.list(&f, None, Page::default())).unwrap().value.unwrap();
        let mut got: Vec<&str> = hits.iter().map(|r| r.id.id.0.as_ref()).collect();
        got.sort();
        assert_eq!(got, ids, "{value}");
    }
}

#[test]
fn an_authority_filter_compares_the_served_form() {
    let dir = tmp();
    let s = scope(&dir);
    for (id, scope, authority) in [
        ("local", Scope::This, "defs/issue"),
        ("foreign", Scope::Named(bdp_primitives::ScopeName("https://types.example/scope".into())), "defs/issue"),
        ("urn", Scope::Web, "urn:example:issue"),
    ] {
        let mut b = body("t", json!({}), json!({}));
        b.authority = Some(ResourceId::head(scope, bdp_primitives::Id(authority.into())));
        block_on(s.put(rid(id), b, Guards::default())).unwrap();
    }
    for (value, want) in [
        (r#""http://here.example""#, "local"),
        (r#""uri""#, "urn"),
        (r#""https://types.example/scope""#, "foreign"),
    ] {
        let f = Filter(vec![ListCondition::ServedFrom {
            base: "http://here.example".into(),
            condition: Box::new(ListCondition::Compare {
                field: FieldPath(vec!["authority".into(), "scope".into()]),
                op: CompareOp::Eq,
                value: RawJson(Bytes::from(value.to_string())),
            }),
        }]);
        let hits = block_on(s.list(&f, None, Page::default())).unwrap().value.unwrap();
        let got: Vec<&str> = hits.iter().map(|r| r.id.id.0.as_ref()).collect();
        assert_eq!(got, [want], "{value}");
    }
}

