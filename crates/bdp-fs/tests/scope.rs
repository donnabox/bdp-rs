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
fn tmp() -> TmpDir {
    let mut p = std::env::temp_dir();
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    p.push(format!("bdp-fs-test-{}-{n}", std::process::id()));
    fs::create_dir_all(&p).unwrap();
    TmpDir(p)
}

fn scope(dir: &TmpDir) -> FsScope {
    FsScope::open(dir.0.clone(), Scope::This).unwrap()
}

fn body(kind: &str, properties: Value, metadata: Value) -> CreateBody {
    CreateBody {
        kind: Kind(kind.into()),
        r#type: ResourceId::head(Scope::This, Id(format!("BeadType:{kind}").into())),
        properties: RawJson(Bytes::from(serde_json::to_vec(&properties).unwrap())),
        metadata: RawJson(Bytes::from(serde_json::to_vec(&metadata).unwrap())),
    }
}

fn rid(id: &str) -> ResourceId {
    ResourceId::head(Scope::This, Id(id.into()))
}

fn props(rep: &Representation) -> Value {
    match rep {
        Representation::Bead { properties, .. } => serde_json::from_slice(properties.0.as_ref()).unwrap(),
        _ => panic!("expected a bead"),
    }
}
fn kind_of(rep: &Representation) -> String {
    match rep {
        Representation::Bead { kind, .. } => kind.0.to_string(),
        _ => panic!("expected a bead"),
    }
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
    let w = block_on(s.put(rid("issue-1"), b)).unwrap();
    assert_eq!(w.value.unwrap(), rid("issue-1"), "put returns the written ref (unpinned for fs)");

    let got = block_on(s.get(&rid("issue-1"), None)).unwrap();
    let rep = got.value.unwrap();
    assert_eq!(kind_of(&rep), "issue");
    assert_eq!(props(&rep), json!({"status": "open", "prio": 3}));

    // put again = full-state replace. (create-vs-update now lives on the changefeed's ChangeEvent.op,
    // not the write return, so it is verified by the state below, not a flag on the result.)
    let w2 = block_on(s.put(rid("issue-1"), body("issue", json!({"status": "closed"}), json!({})))).unwrap();
    assert_eq!(w2.value.unwrap(), rid("issue-1"), "replace returns the same ref");
    let rep2 = block_on(s.get(&rid("issue-1"), None)).unwrap().value.unwrap();
    assert_eq!(props(&rep2), json!({"status": "closed"}));
}

#[test]
fn advertises_unversioned_capability() {
    let dir = tmp();
    let s = scope(&dir);
    // fs is a non-versioned scope (git owns history): it must advertise Unversioned, which is what
    // sanctions returning unpinned (rev: None) write refs from the pinned base signatures.
    assert!(
        s.capabilities().iter().any(|c| matches!(c, PrimitiveCapabilities::Unversioned(_))),
        "fs must advertise the Unversioned capability",
    );
}

#[test]
fn changefeed_replays_writes_in_order() {
    let dir = tmp();
    let s = scope(&dir);
    // Four applies -> four git commits -> four change events.
    block_on(s.put(rid("alpha"), body("issue", json!({"n": 1}), json!({})))).unwrap();
    block_on(s.put(rid("beta"), body("note", json!({"n": 2}), json!({})))).unwrap();
    block_on(s.patch(
        rid("alpha"),
        JsonPatch(RawJson(Bytes::from_static(br#"[{"op":"replace","path":"/properties/n","value":9}]"#))),
        None,
    ))
    .unwrap();
    block_on(s.delete(rid("beta"), None)).unwrap();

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
        block_on(s.put(rid(&format!("r{i}")), body("note", json!({"i": i}), json!({})))).unwrap();
    }

    // Page 1: one commit's worth of events; not yet at the live edge.
    let p1 = block_on(s.changes(Page { after: None, from: None, limit: Some(1) }, None, None)).unwrap();
    let e1 = p1.value.unwrap();
    assert_eq!(e1.iter().map(|e| sid(&e.subject)).collect::<Vec<_>>(), vec!["r0"]);
    assert_eq!(p1.protocol.head, Some(false));

    // Page 2: resume after the sha cursor -> the remaining events, then head=true.
    let cursor = p1.protocol.cursor.clone().expect("cursor");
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
    block_on(s.create(Some(Id("note-x".into())), body("note", json!({"text": "x"}), json!({})))).unwrap();

    let resolved = block_on(s.resolve(&[allocated.clone(), rid("note-x"), rid("does-not-exist")], None))
        .unwrap()
        .value
        .unwrap();
    assert_eq!(resolved.len(), 3);
    assert!(matches!(resolved[0], ResolvedRepresentation::Present(_)));
    assert!(matches!(resolved[1], ResolvedRepresentation::Present(_)));
    assert!(matches!(resolved[2], ResolvedRepresentation::Absent));

    // creating the same client id again is an existence conflict → AlreadyExists (Lydia §72:
    // 409 already-exists, distinct from a payload error), carrying the conflicting id.
    let dup = block_on(s.create(Some(Id("note-x".into())), body("note", json!({}), json!({}))));
    match dup {
        Err(BdpError::AlreadyExists(r)) => assert_eq!(r.id.0.to_string(), "note-x"),
        other => panic!("re-create same id -> AlreadyExists; got {other:?}"),
    }
}

#[test]
fn patch_then_get() {
    let dir = tmp();
    let s = scope(&dir);
    block_on(s.put(rid("issue-7"), body("issue", json!({"status": "open", "tags": ["a"]}), json!({})))).unwrap();

    let patch = JsonPatch(RawJson(Bytes::from(
        serde_json::to_vec(&json!([
            {"op": "replace", "path": "/properties/status", "value": "closed"},
            {"op": "add", "path": "/properties/tags/-", "value": "b"},
            {"op": "add", "path": "/metadata/closedBy", "value": "ada"}
        ]))
        .unwrap(),
    )));
    block_on(s.patch(rid("issue-7"), patch, None)).unwrap();

    let rep = block_on(s.get(&rid("issue-7"), None)).unwrap().value.unwrap();
    assert_eq!(props(&rep), json!({"status": "closed", "tags": ["a", "b"]}));

    // patch of a missing target is an error
    let bad = block_on(s.patch(rid("nope"), JsonPatch(RawJson(Bytes::from_static(b"[]"))), None));
    assert!(matches!(bad, Err(BdpError::NotFound(_))));
}

#[test]
fn delete_then_get_is_not_found() {
    let dir = tmp();
    let s = scope(&dir);
    block_on(s.put(rid("d1"), body("issue", json!({}), json!({})))).unwrap();
    block_on(s.delete(rid("d1"), None)).unwrap();
    assert!(matches!(block_on(s.get(&rid("d1"), None)), Err(BdpError::NotFound(_))));
    // idempotent: deleting again is a no-op success
    assert!(block_on(s.delete(rid("d1"), None)).is_ok());
}

// ---- list filtering ----------------------------------------------------------

#[test]
fn list_filtering_and_paging() {
    let dir = tmp();
    let s = scope(&dir);
    block_on(s.put(rid("i-open-1"), body("issue", json!({"status": "open", "prio": 1}), json!({})))).unwrap();
    block_on(s.put(rid("i-open-2"), body("issue", json!({"status": "open", "prio": 5}), json!({})))).unwrap();
    block_on(s.put(rid("i-closed"), body("issue", json!({"status": "closed", "prio": 9}), json!({})))).unwrap();

    let fp = |p: &[&str]| FieldPath(p.iter().map(|s| s.to_string()).collect());
    let raw = |v: Value| RawJson(Bytes::from(serde_json::to_vec(&v).unwrap()));

    // status == open AND prio >= 2  -> only i-open-2
    let filter = ListFilter(vec![
        ListCondition::Compare { field: fp(&["properties", "status"]), op: CompareOp::Eq, value: raw(json!("open")) },
        ListCondition::Compare { field: fp(&["properties", "prio"]), op: CompareOp::Ge, value: raw(json!(2)) },
    ]);
    let ids = block_on(s.list(&filter, Page::default())).unwrap().value.unwrap();
    assert_eq!(ids.len(), 1);
    assert_eq!(&*ids[0].id.0, "i-open-2");

    // all open, paged by limit
    let open = ListFilter(vec![ListCondition::Compare {
        field: fp(&["properties", "status"]),
        op: CompareOp::Eq,
        value: raw(json!("open")),
    }]);
    let page1 = block_on(s.list(&open, Page { after: None, from: None, limit: Some(1) })).unwrap().value.unwrap();
    assert_eq!(page1.len(), 1);
    assert_eq!(&*page1[0].id.0, "i-open-1");
}

// ---- apply: atomic write-set -------------------------------------------------

#[test]
fn apply_commits_all_writes() {
    let dir = tmp();
    let s = scope(&dir);
    let writes = vec![
        Write::Put { target: rid("a"), body: body("issue", json!({"n": 1}), json!({})) },
        Write::Put { target: rid("b"), body: body("issue", json!({"n": 2}), json!({})) },
        Write::Create { id: Some(Id("c".into())), body: body("issue", json!({"n": 3}), json!({})) },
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
    block_on(s.put(rid("keep"), body("issue", json!({"v": "orig"}), json!({})))).unwrap();

    // A write-set that mutates `keep`, adds `new`, then fails on a patch of a missing target.
    let writes = vec![
        Write::Put { target: rid("keep"), body: body("issue", json!({"v": "changed"}), json!({})) },
        Write::Put { target: rid("new"), body: body("issue", json!({"v": "x"}), json!({})) },
        Write::Patch { target: rid("ghost"), patch: JsonPatch(RawJson(Bytes::from_static(b"[]"))), if_rev: None },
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
            Write::Put { target: rid("p1"), body: body("issue", json!({"status": "open"}), json!({})) },
            Write::Put { target: rid("p2"), body: body("issue", json!({"status": "done"}), json!({})) },
        ]))
        .unwrap();
        block_on(s.delete(rid("p2"), None)).unwrap();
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
    let ids = block_on(s.list(&ListFilter::default(), Page::default())).unwrap().value.unwrap();
    assert_eq!(ids.len(), 1);
    assert_eq!(&*ids[0].id.0, "note-1");
}

#[test]
fn markdown_projection_can_be_disabled() {
    let dir = tmp();
    write_md(&dir, "note-off", "---\nk: v\n---\nbody");
    let s = FsScope::open_with(dir.0.clone(), Scope::This, FsOptions { markdown: false, markdown_kind: "note".into() }).unwrap();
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
        block_on(s.put(rid("m1"), body("task", json!({"status": "done", "body": "new body"}), json!({})))).unwrap();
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
    block_on(s.create(Some(Id("c1".into())), body("issue", json!({"status": "open"}), json!({})))).unwrap();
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
        ))
        .unwrap();
    }
    // reopen and confirm kind, type, properties (incl. body), and metadata all survived the md write
    let s2 = scope(&dir);
    let rep = block_on(s2.get(&rid("rt"), None)).unwrap().value.unwrap();
    assert_eq!(kind_of(&rep), "issue");
    assert_eq!(props(&rep), json!({"status": "open", "tags": ["a", "b"], "body": "# Notes\n\ndetail"}));
    match &rep {
        Representation::Bead { r#type, metadata, .. } => {
            assert_eq!(&*r#type.id.0, "BeadType:issue");
            let m: serde_json::Value = serde_json::from_slice(metadata.0.as_ref()).unwrap();
            assert_eq!(m, json!({"src": "api"}));
        }
        _ => panic!("expected bead"),
    }
}

#[test]
fn json_wins_over_markdown_for_same_id() {
    let dir = tmp();
    // force a json-backed bead (markdown off), then drop a competing .md with the same id
    {
        let s = FsScope::open_with(dir.0.clone(), Scope::This, FsOptions { markdown: false, markdown_kind: "note".into() }).unwrap();
        block_on(s.put(rid("dup"), body("issue", json!({"src": "json"}), json!({})))).unwrap();
    }
    write_md(&dir, "dup", "---\nsrc: markdown\n---\nbody");
    let s2 = scope(&dir); // markdown on
    let rep = block_on(s2.get(&rid("dup"), None)).unwrap().value.unwrap();
    assert_eq!(props(&rep), json!({"src": "json"}), "json authoritative over md");
}

// ---- derived edge index (bare-ref convention, §80) ---------------------------

#[test]
fn edges_are_derived_on_write() {
    let dir = tmp();
    let s = scope(&dir);
    block_on(s.put(
        rid("task-1"),
        body("task", json!({"blocks": {"id": "task-2"}, "owner": {"id": "alice"}}), json!({})),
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
    block_on(s.put(rid("n1"), body("note", json!({"text": "hello"}), json!({})))).unwrap();

    // fs advertises `Matches` = Substring + Glob, NOT Regex. A Regex matcher is an over-limit
    // request (advertised `list` op, beyond advertised condition limits) → LimitExceeded, not
    // Unprocessable and not not_implemented (Donna's capability ruling; mirrors pg).
    let f = ListFilter(vec![ListCondition::Matches {
        field: FieldPath(vec!["properties".into(), "text".into()]),
        pattern: "hel.o".into(),
        using: MatchKind::Regex,
    }]);
    let r = block_on(s.list(&f, Page::default()));
    match r {
        Err(BdpError::LimitExceeded { capability, limit, .. }) => {
            assert_eq!(capability, "list");
            // fs's exceeded dimension is its matcher set (Substring+Glob, not Regex), not the
            // condition-kind set it advertises in full — so the limit is "matches".
            assert_eq!(limit, "matches");
        }
        other => panic!("regex matcher -> LimitExceeded; got {other:?}"),
    }
}

#[test]
fn bare_refs_detected_old_wrapper_is_not() {
    let dir = tmp();
    let s = scope(&dir);
    block_on(s.put(
        rid("holder"),
        body(
            "task",
            json!({
                // §80: a bare ResourceId (scope optional) is a ref -> an edge.
                "assignee": {"scope": "people", "id": "ada"},
                // the dropped prototype `{$ref}` wrapper is just a plain record now -> NOT a ref.
                "legacy": {"$ref": {"id": "task-2"}},
            }),
            json!({}),
        ),
    ))
    .unwrap();
    let edges = s.edges_for("holder");
    assert_eq!(edges.len(), 1, "only the bare ref is an edge; the old $ref wrapper is not");
    assert_eq!(edges[0].fromprop, "assignee");
    assert_eq!(edges[0].to_scope, "people", "bare ref carries its scope");
    assert_eq!(edges[0].to_id, "ada");
}

#[test]
fn unscoped_bare_ref_defaults_to_holder_scope() {
    let dir = tmp();
    // A NAMED-scope store. A bare ref that omits `scope` is intra-scope → its derived edge resolves
    // to the HOLDER's scope ("team"), not "" (Shelly's ruling; matches pg/dolt).
    let s = FsScope::open(dir.0.clone(), Scope::Named(ScopeName("team".into()))).unwrap();
    block_on(s.put(
        rid("mgr"), // rid is Scope::This, which is in-scope for any store
        body("person", json!({"reports_to": {"id": "boss"}}), json!({})),
    ))
    .unwrap();
    let edges = s.edges_for("mgr");
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].to_id, "boss");
    assert_eq!(edges[0].to_scope, "team", "unscoped bare ref -> holder scope, not empty");
}
