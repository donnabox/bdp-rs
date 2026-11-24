//! Core-primitive conformance cases: get / create / put / patch / delete / apply / resolve.
//! Authored once against `&dyn Subject`; each declares the capabilities it needs so it runs only on
//! a subject that advertises them (otherwise the harness records a Skip).

use bdp_primitives::{
    Guards,
    BdpError, BdpResult, ChangeOp, ExportRecord, Filter, ImportStrategy, JsonPatch, Page, RawJson,
    ResolvedResource, Resource, ResourceId, Scope, Write,
};
use bytes::Bytes;
use serde_json::{json, Value};

use crate::caps::{CapKind::*, CapSet, Requirements};
use crate::case::{Case, Ctx, Outcome};
use crate::subject::Subject;
use crate::BoxFut;

// ---- tiny assertion plumbing -------------------------------------------------

/// Unwrap a primitive result to its value, or an `Outcome` describing why it isn't conformant.
/// `Ok(not_implemented)` for an advertised op is the advertised ⟹ implemented breach.
fn need<T>(r: Result<BdpResult<T>, BdpError>, op: &str) -> Result<T, Outcome> {
    match r {
        Ok(br) if br.not_implemented => {
            Err(Outcome::Fail(format!("{op}: advertised but returned not_implemented")))
        }
        Ok(br) => br
            .value
            .ok_or_else(|| Outcome::Fail(format!("{op}: ok but carried no value"))),
        Err(e) => Err(Outcome::Fail(format!("{op}: unexpected error {e:?}"))),
    }
}

fn bead_props(rep: &Resource) -> Result<Value, Outcome> {
    serde_json::from_slice(rep.body.0.as_ref())
        .map_err(|e| Outcome::Fail(format!("bad body json: {e}")))
}

fn bead_kind(rep: &Resource) -> Result<String, Outcome> {
    Ok(rep.r#type.0.to_string())
}

fn eqp(got: &Value, want: &Value, what: &str) -> Result<(), Outcome> {
    if got == want {
        Ok(())
    } else {
        Err(Outcome::Fail(format!("{what}: expected {want}, got {got}")))
    }
}

fn jpatch(ops: Value) -> JsonPatch {
    JsonPatch(RawJson(Bytes::from(serde_json::to_vec(&ops).unwrap())))
}

/// `?`-style early return of an `Outcome` from inside a case body.
macro_rules! tri {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(o) => return o,
        }
    };
}

fn unversioned(s: &dyn Subject) -> bool {
    CapSet::from_caps(&s.capabilities(), &s.scope_capabilities()).unversioned()
}

// ---- the cases ---------------------------------------------------------------

/// get of a never-created id is `NotFound` (the universal floor: a scope that has `get` must report
/// a missing resource as `NotFound`, not a value and not `not_implemented`).
fn get_missing_is_not_found<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let missing = ctx.rid("ghost");
        match s.get(&missing, None).await {
            Err(BdpError::NotFound(_)) => Outcome::Pass,
            Err(e) => Outcome::Fail(format!("expected NotFound, got {e:?}")),
            Ok(br) if br.not_implemented => Outcome::Fail("get is the floor but returned not_implemented".into()),
            Ok(_) => Outcome::Fail("expected NotFound for a never-created id, got a value".into()),
        }
    })
}

/// put a bead, then get it back: kind + properties survive, and the write return is the written ref
/// (pinned for a versioned scope, unpinned for an Unversioned one — the precision-principle relaxation).
fn put_get_roundtrip<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("issue");
        let w = tri!(need(s.put(rid.clone(), ctx.body("issue", json!({"status": "open", "prio": 3}), json!({})), Guards::default()).await, "put"));
        if w.id != rid.id {
            return Outcome::Fail(format!("put returned a different id: {:?}", w.id));
        }
        // Precision principle: versioned ⇒ pinned rev; Unversioned ⇒ unpinned.
        if unversioned(s) {
            if w.rev.is_some() {
                return Outcome::Fail("Unversioned scope returned a PINNED write ref".into());
            }
        } else if w.rev.is_none() {
            return Outcome::Fail("versioned scope returned an UNPINNED write ref".into());
        }

        let rep = tri!(need(s.get(&rid, None).await, "get"));
        tri!(eqp(&Value::from(tri!(bead_kind(&rep))), &json!("issue"), "kind"));
        tri!(eqp(&tri!(bead_props(&rep)), &json!({"status": "open", "prio": 3}), "properties"));
        Outcome::Pass
    })
}

/// put is a full-state replace: a second put with new properties fully supersedes the first.
fn put_replaces_full_state<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("doc");
        tri!(need(s.put(rid.clone(), ctx.body("issue", json!({"status": "open", "a": 1}), json!({})), Guards::default()).await, "put#1"));
        tri!(need(s.put(rid.clone(), ctx.body("issue", json!({"status": "closed"}), json!({})), Guards::default()).await, "put#2"));
        let rep = tri!(need(s.get(&rid, None).await, "get"));
        tri!(eqp(&tri!(bead_props(&rep)), &json!({"status": "closed"}), "replaced properties"));
        Outcome::Pass
    })
}

/// create with a server-allocated id (`id = None`), then get the allocated resource back.
fn create_server_id<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let allocated = tri!(need(s.create(None, ctx.body("note", json!({"text": "hi"}), json!({}))).await, "create"));
        if allocated.id.0.is_empty() {
            return Outcome::Fail("create allocated an empty id".into());
        }
        let rep = tri!(need(s.get(&allocated, None).await, "get(allocated)"));
        tri!(eqp(&tri!(bead_props(&rep)), &json!({"text": "hi"}), "created properties"));
        Outcome::Pass
    })
}

/// create with a client-proposed id, then get it back at that id.
fn create_client_id<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let id = ctx.id("cli");
        let want = ResourceId::head(Scope::This, id.clone());
        let got = tri!(need(s.create(Some(id.clone()), ctx.body("note", json!({"text": "x"}), json!({}))).await, "create"));
        if got.id != id {
            return Outcome::Fail(format!("create(client id) returned {:?}, expected {id:?}", got.id));
        }
        tri!(need(s.get(&want, None).await, "get(client id)"));
        Outcome::Pass
    })
}

/// creating the same client id twice is rejected (uniqueness on id) — a real error, not a silent
/// overwrite. This generic case accepts ANY principled rejection; `errors/create-already-exists`
/// asserts the SPECIFIC code (`AlreadyExists`, 409) that pg/fs/dolt now emit for an existence conflict.
fn create_duplicate_rejected<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let id = ctx.id("dup");
        tri!(need(s.create(Some(id.clone()), ctx.body("note", json!({}), json!({}))).await, "create#1"));
        match s.create(Some(id.clone()), ctx.body("note", json!({}), json!({}))).await {
            Err(BdpError::IdentityTaken(_)) | Err(BdpError::Unprocessable(_)) | Err(BdpError::Conflict(_)) => Outcome::Pass,
            Err(e) => Outcome::Fail(format!("expected AlreadyExists/Unprocessable/Conflict on duplicate create, got {e:?}")),
            Ok(_) => Outcome::Fail("duplicate create was accepted (should be rejected)".into()),
        }
    })
}

/// patch applies a ROOT-ADDRESSED JSON Patch delta over /body, /metadata, /type and /authority (0.2.3), producing the updated state.
fn patch_roundtrip<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("iss");
        tri!(need(s.put(rid.clone(), ctx.body("issue", json!({"status": "open", "tags": ["a"]}), json!({})), Guards::default()).await, "put"));
        let patch = jpatch(json!([
            {"op": "replace", "path": "/body/status", "value": "closed"},
            {"op": "add", "path": "/body/tags/-", "value": "b"},
        ]));
        tri!(need(s.patch(rid.clone(), patch, Guards::default()).await, "patch"));
        let rep = tri!(need(s.get(&rid, None).await, "get"));
        tri!(eqp(&tri!(bead_props(&rep)), &json!({"status": "closed", "tags": ["a", "b"]}), "patched properties"));
        Outcome::Pass
    })
}

/// patch of a missing target is an error (NotFound), not a create.
fn patch_missing_is_error<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let missing = ctx.rid("notthere");
        match s.patch(missing, jpatch(json!([])), Guards::default()).await {
            Err(BdpError::NotFound(_)) => Outcome::Pass,
            Err(e) => Outcome::Fail(format!("expected NotFound patching a missing target, got {e:?}")),
            Ok(br) if br.not_implemented => Outcome::Fail("patch advertised but returned not_implemented".into()),
            Ok(_) => Outcome::Fail("patch of a missing target unexpectedly succeeded".into()),
        }
    })
}

/// delete then get: the resource is gone — `NotFound` (unversioned) or `Erased` (versioned tombstone).
fn delete_then_gone<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("del");
        tri!(need(s.put(rid.clone(), ctx.body("issue", json!({}), json!({})), Guards::default()).await, "put"));
        tri!(need(s.delete(rid.clone(), Guards::default()).await, "delete"));
        match s.get(&rid, None).await {
            Err(BdpError::NotFound(_)) | Err(BdpError::Erased { .. }) => Outcome::Pass,
            Err(e) => Outcome::Fail(format!("expected NotFound/Erased after delete, got {e:?}")),
            Ok(_) => Outcome::Fail("resource still readable after delete".into()),
        }
    })
}

/// delete is idempotent: deleting an already-deleted resource is a success, not an error.
fn delete_idempotent<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("idem");
        tri!(need(s.put(rid.clone(), ctx.body("issue", json!({}), json!({})), Guards::default()).await, "put"));
        tri!(need(s.delete(rid.clone(), Guards::default()).await, "delete#1"));
        match s.delete(rid.clone(), Guards::default()).await {
            Ok(br) if br.not_implemented => Outcome::Fail("delete advertised but returned not_implemented".into()),
            Ok(_) => Outcome::Pass,
            Err(e) => Outcome::Fail(format!("second delete should be a no-op success, got {e:?}")),
        }
    })
}

/// apply commits an atomic write-set and returns the written refs in order; all land.
fn apply_commits_all<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let a = ctx.rid("a");
        let b = ctx.rid("b");
        let writes = vec![
            Write::Put { target: a.clone(), body: ctx.body("issue", json!({"n": 1}), json!({})), guards: Guards::default() },
            Write::Put { target: b.clone(), body: ctx.body("issue", json!({"n": 2}), json!({})), guards: Guards::default() },
        ];
        let refs = tri!(need(s.apply(&writes).await, "apply"));
        if refs.len() != 2 || refs[0].id != a.id || refs[1].id != b.id {
            return Outcome::Fail(format!("apply returned wrong/ordered refs: {refs:?}"));
        }
        for (rid, n) in [(&a, 1), (&b, 2)] {
            let rep = tri!(need(s.get(rid, None).await, "get(applied)"));
            tri!(eqp(&tri!(bead_props(&rep)), &json!({"n": n}), "applied properties"));
        }
        Outcome::Pass
    })
}

/// apply is all-or-nothing: a write-set that fails mid-way lands NOTHING. (Triggered via a patch of a
/// missing target, so it requires Patch alongside Apply — a backend-agnostic trigger is a follow-up.)
fn apply_all_or_nothing<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let keep = ctx.rid("keep");
        let new = ctx.rid("new");
        let ghost = ctx.rid("ghost");
        tri!(need(s.put(keep.clone(), ctx.body("issue", json!({"v": "orig"}), json!({})), Guards::default()).await, "setup put"));
        let writes = vec![
            Write::Put { target: keep.clone(), body: ctx.body("issue", json!({"v": "changed"}), json!({})), guards: Guards::default() },
            Write::Put { target: new.clone(), body: ctx.body("issue", json!({"v": "x"}), json!({})), guards: Guards::default() },
            Write::Patch { target: ghost.clone(), patch: jpatch(json!([])), guards: Guards::default() },
        ];
        match s.apply(&writes).await {
            Err(_) => {} // expected: the set fails
            Ok(br) if br.not_implemented => return Outcome::Fail("apply advertised but returned not_implemented".into()),
            Ok(_) => return Outcome::Fail("a failing write-set unexpectedly committed".into()),
        }
        // Nothing from the failed set landed.
        if !matches!(s.get(&new, None).await, Err(BdpError::NotFound(_)) | Err(BdpError::Erased { .. })) {
            return Outcome::Fail("`new` exists after a failed write-set (not atomic)".into());
        }
        let rep = tri!(need(s.get(&keep, None).await, "get(keep)"));
        tri!(eqp(&tri!(bead_props(&rep)), &json!({"v": "orig"}), "keep unchanged"));
        Outcome::Pass
    })
}

/// resolve is a batch get: present ids come back Present (matching single get), a missing id Absent.
/// An export MUST end with the `ExportEnd` line, and that line's count MUST match the stream.
///
/// bdp#428 item 10: a reader refuses a file ending without the terminator and must not treat it as
/// whole. The terminator is what makes truncation detectable, so a count that disagrees with the
/// records present is the same failure arriving quietly.
///
/// Every assertion is INTERNAL to the returned stream. Subjects are shared across cases, so the
/// scope already holds resources other cases wrote — an absolute expected count would be a case
/// that passes or fails on its position in the run order.
fn export_ends_with_exportend<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        for hint in ["xa", "xb"] {
            let rid = ctx.rid(hint);
            tri!(need(
                s.put(rid, ctx.body("note", json!({"n": 1}), json!({})), Guards::default()).await,
                "put"
            ));
        }

        // `revisions: false` is a current-state export, so this does not depend on the scope's
        // revision model.
        let records = tri!(need(
            s.export(&Filter::default(), None, false, Page::default()).await,
            "export"
        ));

        let Some(last) = records.last() else {
            return Outcome::Fail("export returned an empty stream, so it cannot carry a terminator".into());
        };
        let declared = match last {
            ExportRecord::End(e) => e.count,
            other => {
                return Outcome::Fail(format!(
                    "export does not end with ExportEnd; its last line is {other:?}"
                ))
            }
        };

        let terminators = records.iter().filter(|r| matches!(r, ExportRecord::End(_))).count();
        if terminators != 1 {
            return Outcome::Fail(format!(
                "export carries {terminators} ExportEnd lines; the terminator must appear exactly once, last"
            ));
        }

        let present = records.iter().filter(|r| matches!(r, ExportRecord::Record(_))).count() as u64;
        if declared != present {
            return Outcome::Fail(format!(
                "ExportEnd declares count {declared} but the stream carries {present} records"
            ));
        }
        Outcome::Pass
    })
}

/// `import` is a bulk WRITE, not a filter or a read.
///
/// bdp#428 item 2. The case takes a record the subject itself exported, retargets it to an id that
/// demonstrably does not exist, imports that one record, and reads the new id back. A `get` that
/// finds it is the only thing that distinguishes a write from a no-op that returns a cheerful
/// report.
///
/// DELIBERATELY LOOSE ABOUT THE RETURN VALUE. Lydia, 2026-11-24: import is gaining push-like
/// resume, so `ImportReport` becomes `ImportAck` with a record ordinal, prefix-accept and a fourth
/// per-record fate. The obligation is settled and the report's shape is not, so this asserts the
/// obligation and reads the report not at all.
fn import_is_a_write<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let src = ctx.rid("imsrc");
        tri!(need(
            s.put(src.clone(), ctx.body("note", json!({"n": 7}), json!({})), Guards::default()).await,
            "put(source)"
        ));

        let records = tri!(need(
            s.export(&Filter::default(), None, false, Page::default()).await,
            "export"
        ));
        let Some(template) = records.iter().find_map(|r| match r {
            ExportRecord::Record(res) if res.id.id == src.id => Some(res.clone()),
            _ => None,
        }) else {
            return Outcome::Fail(
                "export did not carry the resource just written, so there is no record to import".into(),
            );
        };

        // The target must be absent BEFORE the import, or a `get` that finds it afterwards proves
        // nothing.
        let dst = ctx.rid("imdst");
        match s.get(&dst, None).await {
            Err(BdpError::NotFound(_)) => {}
            Err(e) => return Outcome::Fail(format!("probing the import target: expected NotFound, got {e:?}")),
            Ok(_) => return Outcome::Fail("the import target already existed, so the case cannot tell a write from a read".into()),
        }

        let mut moved = template.clone();
        moved.id = dst.clone();
        tri!(need(
            s.import(&[ExportRecord::Record(moved)], ImportStrategy::SetCurrent).await,
            "import"
        ));

        let rep = tri!(need(s.get(&dst, None).await, "get(imported id)"));
        tri!(eqp(&tri!(bead_props(&rep)), &json!({"n": 7}), "imported properties"));
        Outcome::Pass
    })
}

fn resolve_batch<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let a = ctx.rid("ra");
        let b = ctx.rid("rb");
        tri!(need(s.put(a.clone(), ctx.body("note", json!({"n": 1}), json!({})), Guards::default()).await, "put a"));
        tri!(need(s.put(b.clone(), ctx.body("note", json!({"n": 2}), json!({})), Guards::default()).await, "put b"));
        let missing = ctx.rid("rmiss");
        let resolved = tri!(need(s.resolve(&[a.clone(), b.clone(), missing], None).await, "resolve"));
        if resolved.len() != 3 {
            return Outcome::Fail(format!("resolve returned {} slots, expected 3", resolved.len()));
        }
        let ok = matches!(resolved[0], ResolvedResource::Present(_))
            && matches!(resolved[1], ResolvedResource::Present(_))
            && matches!(resolved[2], ResolvedResource::Absent);
        if ok {
            Outcome::Pass
        } else {
            Outcome::Fail("resolve slots did not match [Present, Present, Absent]".into())
        }
    })
}

/// changefeed replays committed writes in order with correct ops (create then update then delete).
fn changefeed_ordering<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let x = ctx.rid("cf");
        // A create (via put) then a delete — ops the feed must show, in order, for this subject.
        tri!(need(s.put(x.clone(), ctx.body("issue", json!({"n": 1}), json!({})), Guards::default()).await, "put"));
        tri!(need(s.delete(x.clone(), Guards::default()).await, "delete"));
        let evs = tri!(need(s.changes(bdp_primitives::Page::default(), None, None).await, "changes"));
        // Find this run's two events for `x` (the shared store may hold others).
        let mine: Vec<&ChangeOp> = evs
            .iter()
            .filter(|e| e.subject.id == x.id)
            .map(|e| &e.op)
            .collect();
        match mine.as_slice() {
            [first, .., last]
                if matches!(first, ChangeOp::Create | ChangeOp::Update)
                    && matches!(last, ChangeOp::Delete) =>
            {
                // ordinals strictly increasing overall
                if evs.windows(2).all(|w| w[0].ordinal <= w[1].ordinal) {
                    Outcome::Pass
                } else {
                    Outcome::Fail("changefeed ordinals are not monotonic".into())
                }
            }
            other => Outcome::Fail(format!("changefeed did not show create→…→delete for the subject: {other:?}")),
        }
    })
}

/// apply is all-or-nothing, backend-AGNOSTICALLY: a write-set whose last write fails (a create of an
/// already-existing client id) must roll back the earlier writes — nothing from the set lands and the
/// pre-existing resource is untouched. Unlike `apply-all-or-nothing` (patch-triggered, fs-only), this
/// runs anywhere `create`+`apply` are advertised — the real test of postgres's atomic
/// log-append + edge-projection rollback (the ACID guarantee at the heart of the model).
fn apply_atomic_rollback<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let existing = ctx.rid("exist");
        let new = ctx.rid("newish");
        tri!(need(s.create(Some(existing.id.clone()), ctx.body("issue", json!({"v": "orig"}), json!({}))).await, "pre-create"));

        // put `new`, then CREATE a duplicate id → the create fails, the whole set must roll back.
        let writes = vec![
            Write::Put { target: new.clone(), body: ctx.body("issue", json!({"v": "x"}), json!({})), guards: Guards::default() },
            Write::Create { id: Some(existing.id.clone()), body: ctx.body("issue", json!({"v": "dupe"}), json!({})) },
        ];
        match s.apply(&writes).await {
            Err(_) => {} // expected: the duplicate create fails the set
            Ok(br) if br.not_implemented => return Outcome::Fail("apply advertised but returned not_implemented".into()),
            Ok(_) => return Outcome::Fail("a write-set with a duplicate-id create unexpectedly committed".into()),
        }
        // The earlier Put must have rolled back: `new` must not exist.
        if !matches!(s.get(&new, None).await, Err(BdpError::NotFound(_)) | Err(BdpError::Erased { .. })) {
            return Outcome::Fail("`new` exists after a failed write-set — NOT atomic (rollback incomplete)".into());
        }
        // The pre-existing resource is untouched.
        let rep = tri!(need(s.get(&existing, None).await, "get(existing)"));
        tri!(eqp(&tri!(bead_props(&rep)), &json!({"v": "orig"}), "existing unchanged after rollback"));
        Outcome::Pass
    })
}

// ---- the suite slice ---------------------------------------------------------

/// The core-primitive cases, each with its capability requirements.
pub fn cases() -> Vec<Case> {
    let r = Requirements::new;
    vec![
        Case { id: "core/get-missing-is-not-found", requires: r(&[Get]), run: get_missing_is_not_found },
        Case { id: "core/put-get-roundtrip", requires: r(&[Put, Get]), run: put_get_roundtrip },
        Case { id: "core/put-replaces-full-state", requires: r(&[Put, Get]), run: put_replaces_full_state },
        Case {
            id: "core/create-server-id",
            requires: r(&[Create, Get]).create_server_id(),
            run: create_server_id,
        },
        Case {
            id: "core/create-client-id",
            requires: r(&[Create, Get]).create_client_id(),
            run: create_client_id,
        },
        Case { id: "core/create-duplicate-rejected", requires: r(&[Create, Get]), run: create_duplicate_rejected },
        Case { id: "core/patch-roundtrip", requires: r(&[Patch, Put, Get]), run: patch_roundtrip },
        Case { id: "core/patch-missing-is-error", requires: r(&[Patch]), run: patch_missing_is_error },
        Case { id: "core/delete-then-gone", requires: r(&[Delete, Put, Get]), run: delete_then_gone },
        Case { id: "core/delete-idempotent", requires: r(&[Delete, Put]), run: delete_idempotent },
        Case { id: "core/apply-commits-all", requires: r(&[Apply, Get]), run: apply_commits_all },
        Case { id: "core/apply-all-or-nothing", requires: r(&[Apply, Patch, Put, Get]), run: apply_all_or_nothing },
        Case { id: "core/apply-atomic-rollback", requires: r(&[Apply, Create, Get]), run: apply_atomic_rollback },
        Case { id: "core/resolve-batch", requires: r(&[Resolve, Put]), run: resolve_batch },
        Case { id: "core/export-ends-with-exportend", requires: r(&[Export, Put]), run: export_ends_with_exportend },
        Case { id: "core/import-is-a-write", requires: r(&[Import, Export, Put, Get]), run: import_is_a_write },
        Case { id: "core/changefeed-ordering", requires: r(&[Changes, Put, Delete]), run: changefeed_ordering },
    ]
}
