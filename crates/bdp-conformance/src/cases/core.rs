//! Core-primitive conformance cases: get / create / put / patch / delete / apply / resolve.
//! Authored once against `&dyn Subject`; each declares the capabilities it needs so it runs only on
//! a subject that advertises them (otherwise the harness records a Skip).

use bdp_primitives::{
    Guards,
    BdpError, BdpResult, ChangeOp, ExportBegin, ExportEnd, ExportRecord, Filter, ImportStrategy,
    JsonPatch, Page, RawJson, ResolvedResource, Resource, ResourceId, Scope, StorageClass, Write,
    RequestedId,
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
        let got = tri!(need(s.create(Some(RequestedId::Exact(id.clone())), ctx.body("note", json!({"text": "x"}), json!({}))).await, "create"));
        if got.id != id {
            return Outcome::Fail(format!("create(client id) returned {:?}, expected {id:?}", got.id));
        }
        tri!(need(s.get(&want, None).await, "get(client id)"));
        Outcome::Pass
    })
}

/// create with `requestedId.kind = "prefix"` — the scope mints a FRESH LEAF under the value.
///
/// WHY THIS CASE EXISTS AT THE TRAIT AND NOT ONLY IN THE HTTP TESTS. The binding's roundtrip test
/// proves the arm end to end over HTTP against one backend. That is one backend and one transport;
/// this grid runs nine subjects, and the arm is a STORE capability — each store mints in its own
/// way (uuid here and in pg, a counter in fs), so "the join is segment-bounded" is a claim about
/// each of them, not about the binding that forwards it.
///
/// A SUBSET-DECLINE IS A PASS, and that is not leniency. core.lumen:1084: `clientProposedId`
/// "does NOT distinguish its RequestedId arms: a scope advertising it MAY support a subset —
/// `exact` but not `prefix`, say — and declines an unsupported arm `400` (`invalid-parameter`)
/// naming it, so a client discovers per-arm support only by proposing." So a scope that refuses
/// here is conformant and a scope that mints here is conformant; what neither may do is accept the
/// proposal and mint OUTSIDE the prefix, which is the silent-success defect this case is really
/// aimed at. The refusal is accepted only as `Unprocessable` — the 400 family — and NOT as a
/// success, so "declined" cannot be reached by a store that simply ignored the arm.
fn create_prefix_mints_a_leaf<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let base = ctx.id("nest");
        let first = match s.create(
            Some(RequestedId::Prefix(base.0.clone())),
            ctx.body("note", json!({"n": 1}), json!({})),
        ).await {
            // The declining arm the subset rule allows. Named rather than lumped into a catch-all,
            // so a store that faults for some OTHER reason still fails this case.
            Err(BdpError::Unprocessable(_)) => return Outcome::Pass,
            other => tri!(need(other, "create(prefix)")),
        };

        // UNDER the prefix, and at a `/` boundary. `starts_with(base)` alone would pass on
        // `nest-1/x` for a prefix of `nest`, which is a SIBLING presented as a child — the
        // false-match the spec's own prefix rule is segment-bounded to avoid (core.lumen:428).
        let want_prefix = format!("{}/", base.0);
        if !first.id.0.starts_with(&want_prefix) {
            return Outcome::Fail(format!(
                "create(prefix {:?}) minted {:?}, which is not a leaf under it at a `/` boundary",
                base.0, first.id.0
            ));
        }
        if first.id.0.len() <= want_prefix.len() {
            return Outcome::Fail(format!(
                "create(prefix {:?}) minted {:?} — the leaf is empty", base.0, first.id.0
            ));
        }

        // THE MINTED ID IS WHERE THE RESOURCE REALLY IS. A 201 naming an id that does not resolve
        // is the accepted-and-ignored defect wearing a success, and it is invisible to any check
        // that only reads the write's own answer.
        tri!(need(s.get(&ResourceId::head(Scope::This, first.id.clone()), None).await, "get(minted)"));

        // FRESH, not a restatement of the prefix: a second mint must not collide with the first.
        let second = tri!(need(
            s.create(
                Some(RequestedId::Prefix(base.0.clone())),
                ctx.body("note", json!({"n": 2}), json!({})),
            ).await,
            "create(prefix)#2"
        ));
        if second.id == first.id {
            return Outcome::Fail(format!(
                "two mints under {:?} returned the same id {:?} — the leaf is not fresh",
                base.0, first.id.0
            ));
        }
        Outcome::Pass
    })
}

/// creating the same client id twice is rejected (uniqueness on id) — a real error, not a silent
/// overwrite. This generic case accepts ANY principled rejection; `errors/create-already-exists`
/// asserts the SPECIFIC code (`AlreadyExists`, 409) that pg/fs/dolt now emit for an existence conflict.
fn create_duplicate_rejected<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let id = ctx.id("dup");
        tri!(need(s.create(Some(RequestedId::Exact(id.clone())), ctx.body("note", json!({}), json!({}))).await, "create#1"));
        match s.create(Some(RequestedId::Exact(id.clone())), ctx.body("note", json!({}), json!({}))).await {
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
/// DELIBERATELY LOOSE ABOUT THE RETURN VALUE. Decided 2026-11-24: import is gaining push-like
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

        // FRAMED. This case used to hand `import` a bare record, which a reader must now refuse as
        // a stream that does not end with `ExportEnd` — so the begin line is taken from the
        // subject's own export and the terminator declares the one record that follows it.
        let Some(begin) = records.iter().find_map(|r| match r {
            ExportRecord::Begin(b) => Some(b.clone()),
            _ => None,
        }) else {
            return Outcome::Fail("export carried no ExportBegin line to frame an import with".into());
        };
        let mut moved = template.clone();
        moved.id = dst.clone();
        let stream = [
            ExportRecord::Begin(begin),
            ExportRecord::Record(moved),
            ExportRecord::End(ExportEnd { count: 1 }),
        ];
        tri!(need(s.import(&stream, ImportStrategy::default()).await, "import"));

        let rep = tri!(need(s.get(&dst, None).await, "get(imported id)"));
        tri!(eqp(&tri!(bead_props(&rep)), &json!({"n": 7}), "imported properties"));
        Outcome::Pass
    })
}

/// A reader MUST refuse an export stream that does not end with `ExportEnd`.
///
/// `core.lumen`, on `ExportEnd`: "An export MUST end with the `ExportEnd` line. ANY reader of an
/// export stream MUST refuse a file that does not end with `ExportEnd` (truncation detection) and
/// MUST NOT treat it as whole." `import` takes `source<ExportRecord>`, so `import` IS such a
/// reader. "ANY reader" is what makes the obligation bindable here rather than only against a
/// hypothetical file-reading CLI — and `import` is the only reader `Subject` exposes.
///
/// Each refused stream carries ONE record aimed at an id the case first proves absent, so the
/// refusal has an observable besides its own status: a stream taken as whole writes that id. That
/// is the "MUST NOT treat it as whole" half, and it is the half a status check misses.
///
/// WHICH READER. From the review of #432 (transport + import-resume), 2026-11-23: the obligation
/// attaches to the COMPLETED import, not to each delivery. Resume's prefix-accept hands a reader a
/// prefix ON PURPOSE, so intermediate chunks are acked without a terminator and truncation is
/// enforced against the ack that consumed `ExportEnd` (`ImportAck.complete`). This case only ever
/// hands `import` a whole stream, which is that completed reader — so it stays correct through the
/// resume re-typing rather than being invalidated by it.
///
/// Two things this case deliberately does NOT pin, BOTH of them moving:
///
///   * WHICH fault a refusal carries. The spec gives `import` 400/409/422 and does not say which
///     one truncation is. Any refusal counts; only a refusal that claims the target is absent is
///     rejected, because that is the backend answering about the wrong thing. RULED since:
///     A ruling put `malformed-request` on 400 (2026-11-23), so the readers here answer 400 and 422
///     belongs to `limit-exceeded` alone. The case did not move, because it never named a code —
///     which is what let the ruling land as one line in the wire mapping.
///   * Whether an `ExportEnd` whose `count` disagrees with the records it closes over must ALSO be
///     refused. That the count exists to make truncation detectable is spec DESCRIPTION, not the
///     normative sentence, so the readers here refuse it (unit-tested at
///     `ExportRecord::check_terminated`) while this case requires it of nobody. It is being promoted
///     to normative in #432 — it defends the implicit record ordinal, since two concatenated
///     exports each end with a terminator and give ambiguous stream positions. The demand belongs
///     here once that text is CUT, not before.
///
/// DROPPED ROW. An earlier version refused a stream carrying a record AFTER the terminator, on the
/// sentence's literal text. The sentence is read narrower — terminator-then-more is not
/// truncation — so the suite no longer demands it. `check_terminated` still refuses such a stream,
/// which is a reader being careful rather than a reader conforming, in the same bucket as the
/// count check above.
fn import_refuses_a_truncated_stream<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        // The framing comes from the subject's OWN export, so the streams below are shapes it
        // itself emits. A hand-built cursor would risk failing the positive control on a reader
        // that inspects one, which would look like the obligation failing.
        let seed = ctx.rid("trseed");
        tri!(need(
            s.put(seed.clone(), ctx.body("note", json!({"n": 1}), json!({})), Guards::default()).await,
            "put(seed)"
        ));
        let exported = tri!(need(
            s.export(&Filter::default(), None, false, Page::default()).await,
            "export"
        ));
        let begin = match exported.first() {
            Some(ExportRecord::Begin(b)) => b.clone(),
            other => {
                return Outcome::Fail(format!(
                    "export does not open with ExportBegin (first line is {other:?}), so this case \
                     cannot frame a stream the way the subject does"
                ))
            }
        };
        let Some(template) = exported.iter().find_map(|r| match r {
            ExportRecord::Record(res) if res.id.id == seed.id => Some(res.clone()),
            _ => None,
        }) else {
            return Outcome::Fail(
                "export did not carry the resource just written, so there is no record to replay".into(),
            );
        };

        let framed = |b: &ExportBegin, rec: Option<Resource>| -> Vec<ExportRecord> {
            let mut v = vec![ExportRecord::Begin(b.clone())];
            let n = rec.is_some() as u64;
            if let Some(r) = rec {
                v.push(ExportRecord::Record(r));
            }
            v.push(ExportRecord::End(ExportEnd { count: n }));
            v
        };
        let aimed_at = |id: &ResourceId| -> Resource {
            let mut r = template.clone();
            r.id = id.clone();
            r
        };

        // Each row: a label, and a stream that does not end with ExportEnd.
        let truncated: Vec<(&str, Vec<ExportRecord>)> = vec![
            // Cut after a record — the classic truncation, a file whose writer died mid-stream.
            ("cut after a record", {
                let hole = ctx.rid("trcut");
                vec![
                    ExportRecord::Begin(begin.clone()),
                    ExportRecord::Record(aimed_at(&hole)),
                ]
            }),
            // No framing at all. A reader that only looks for Record lines accepts this, which is
            // exactly how both readers in this workspace behaved before the check landed.
            ("a bare record, unframed", vec![ExportRecord::Record(aimed_at(&ctx.rid("trbare")))]),
        ];

        for (label, stream) in truncated {
            // The id the stream aims at must be absent BEFORE the import, or "still absent"
            // afterwards proves nothing.
            let target = stream.iter().find_map(|r| match r {
                ExportRecord::Record(res) => Some(res.id.clone()),
                _ => None,
            });
            if let Some(t) = &target {
                match s.get(t, None).await {
                    Err(BdpError::NotFound(_)) | Err(BdpError::Erased { .. }) => {}
                    Err(e) => {
                        return Outcome::Fail(format!(
                            "{label}: probing the target id: expected NotFound, got {e:?}"
                        ))
                    }
                    Ok(_) => {
                        return Outcome::Fail(format!(
                            "{label}: the target id already existed, so the case cannot tell a \
                             refusal from a no-op"
                        ))
                    }
                }
            }

            match s.import(&stream, ImportStrategy::default()).await {
                Ok(br) if br.not_implemented => {
                    return Outcome::Fail(format!(
                        "{label}: import is advertised but returned not_implemented"
                    ))
                }
                Ok(_) => {
                    return Outcome::Fail(format!(
                        "{label}: import accepted a stream that does not end with ExportEnd"
                    ))
                }
                Err(BdpError::NotFound(_)) | Err(BdpError::Erased { .. }) => {
                    return Outcome::Fail(format!(
                        "{label}: refused, but as if a resource were missing — the stream's framing \
                         is what is wrong, not its target"
                    ))
                }
                Err(_) => {}
            }

            // REFUSED MEANS NOT APPLIED — the "MUST NOT treat it as whole" half.
            if let Some(t) = &target {
                match s.get(t, None).await {
                    Err(BdpError::NotFound(_)) | Err(BdpError::Erased { .. }) => {}
                    Err(e) => {
                        return Outcome::Fail(format!("{label}: get after a refused import: {e:?}"))
                    }
                    Ok(_) => {
                        return Outcome::Fail(format!(
                            "{label}: the stream was refused but its record landed anyway"
                        ))
                    }
                }
            }
        }

        // An empty stream carries no terminator either. Status-only: there is no record whose
        // absence could corroborate the refusal.
        match s.import(&[], ImportStrategy::default()).await {
            Ok(br) if br.not_implemented => {
                return Outcome::Fail("empty stream: import advertised but returned not_implemented".into())
            }
            Ok(_) => return Outcome::Fail("import accepted an empty stream as a whole export".into()),
            Err(_) => {}
        }

        // THE POSITIVE CONTROL. Without it a subject that refused every import would pass every
        // row above, and the case would be measuring nothing.
        let good = ctx.rid("trgood");
        tri!(need(
            s.import(&framed(&begin, Some(aimed_at(&good))), ImportStrategy::default()).await,
            "import(a properly terminated stream)"
        ));
        let rep = tri!(need(s.get(&good, None).await, "get(imported id)"));
        tri!(eqp(&tri!(bead_props(&rep)), &json!({"n": 1}), "imported properties"));

        // And the no-op control: a terminated stream with no records is legal and writes nothing.
        tri!(need(
            s.import(&framed(&begin, None), ImportStrategy::default()).await,
            "import(a terminated stream carrying no records)"
        ));
        Outcome::Pass
    })
}

/// An `Ephemeral` resource is NEVER in an export stream.
///
/// `core.lumen` on `StorageClass`: "Export (the primitive) includes only `Durable` resources;
/// `StorageClass` is per-resource, so a `Durable` scope MAY hold individual `Ephemeral` resources,
/// and an `Ephemeral` resource is local state that is NEVER included in an export stream."
///
/// Pinned as "no exported record is Ephemeral", NOT as "every exported record is Durable". The
/// representation's `storageClass` is OPTIONAL, so a record that carries no class is not thereby
/// claiming one, and demanding `Some(Durable)` would pin presence where the spec pins none. The
/// normative sentence is about Ephemeral never appearing, and that is the half with teeth.
///
/// WHAT THIS CAUGHT: `bdp-inmem` stamped EVERY resource `Ephemeral` while offering export, so
/// every record it exported was one the spec says can never be exported. See the sibling case
/// below for the mistake it does NOT catch.
fn export_carries_only_durable_resources<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("scd");
        tri!(need(
            s.put(rid, ctx.body("note", json!({"n": 1}), json!({})), Guards::default()).await,
            "put"
        ));
        let records = tri!(need(
            s.export(&Filter::default(), None, false, Page::default()).await,
            "export"
        ));

        let mut seen = 0usize;
        for r in &records {
            let ExportRecord::Record(res) = r else { continue };
            seen += 1;
            if res.storage_class == Some(StorageClass::Ephemeral) {
                return Outcome::Fail(format!(
                    "export carried {:?}, whose storageClass is Ephemeral — an Ephemeral resource is \
                     never included in an export stream",
                    res.id.id
                ));
            }
        }
        // Without this the case passes on an export that carries no records at all, which is the
        // other way to satisfy "no record is Ephemeral" and satisfies nothing anyone wanted.
        if seen == 0 {
            return Outcome::Fail(
                "export carried no resource records, so the case cannot observe any storage class".into(),
            );
        }
        Outcome::Pass
    })
}

/// A resource's storage class must be one the scope says it can honor.
///
/// `core.lumen` on `ScopeCapabilities::storageClasses`: "Which persistence classes the scope can
/// honor — a set over `Durable` / `Ephemeral`. A resource whose class is not honored cannot be
/// hosted." So a scope hosting a resource whose class it does not advertise is hosting something
/// it says it cannot.
///
/// WHAT THIS CATCHES, AND WHAT IT DOES NOT. It would NOT have caught inmem's breach: that scope
/// stamped `Ephemeral` and advertised `[Ephemeral]`, which agrees with itself. What it catches is
/// the repair going in half — the stamp moved to `Durable` and the advertisement left behind — and
/// that is a mistake one edit away at all times, in a place no other case reads. It needs only
/// `get`, not `export`, so unlike its sibling it runs on every column.
///
/// `Intrinsic` is exempt by the same spec line: it "is universal and never appears here", so a
/// scope advertising nothing still honors it.
fn storage_class_is_one_the_scope_honors<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let honored = s.scope_capabilities().storage_classes;
        let rid = ctx.rid("sch");
        tri!(need(
            s.put(rid.clone(), ctx.body("note", json!({"n": 1}), json!({})), Guards::default()).await,
            "put"
        ));
        let rep = tri!(need(s.get(&rid, None).await, "get"));

        match rep.storage_class {
            // Absent: the member is optional, so the scope claims nothing and breaches nothing.
            None => {}
            Some(StorageClass::Intrinsic) => {}
            Some(sc) if honored.contains(&sc) => {}
            Some(sc) => {
                return Outcome::Fail(format!(
                    "the scope hosts a resource classed {sc:?} while advertising storageClasses \
                     {honored:?} — a resource whose class is not honored cannot be hosted"
                ))
            }
        }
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
        // READ THROUGH WHICHEVER SURFACE IS ADVERTISED -- `Changes` on a Direct subject, `pull` on
        // a protocol-wrapped one. See `cases::feed`: the wire advertises the feed as `pull` while
        // the trait keeps `Changes`, so hard-coding `s.changes()` here gated this case off six of
        // nine subjects whose feed was perfectly readable.
        let evs = match crate::cases::feed::read_changefeed(s).await {
            Ok(v) => v,
            Err(o) => return o,
        };
        // Find this run's two events for `x` (the shared store may hold others).
        let mine: Vec<&ChangeOp> = evs.iter().filter(|e| e.id == x.id).map(|e| &e.op).collect();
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
        tri!(need(s.create(Some(RequestedId::Exact(existing.id.clone())), ctx.body("issue", json!({"v": "orig"}), json!({}))).await, "pre-create"));

        // put `new`, then CREATE a duplicate id → the create fails, the whole set must roll back.
        let writes = vec![
            Write::Put { target: new.clone(), body: ctx.body("issue", json!({"v": "x"}), json!({})), guards: Guards::default() },
            Write::Create { requested: Some(RequestedId::Exact(existing.id.clone())), body: ctx.body("issue", json!({"v": "dupe"}), json!({})) },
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
        Case {
            id: "core/create-prefix-mints-a-leaf",
            requires: r(&[Create, Get]).create_client_id(),
            run: create_prefix_mints_a_leaf,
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
        Case {
            id: "core/import-refuses-a-truncated-stream",
            requires: r(&[Import, Export, Put, Get]),
            run: import_refuses_a_truncated_stream,
        },
        Case {
            id: "core/export-carries-only-durable-resources",
            requires: r(&[Export, Put]),
            run: export_carries_only_durable_resources,
        },
        Case {
            id: "core/storage-class-is-one-the-scope-honors",
            requires: r(&[Put, Get]),
            run: storage_class_is_one_the_scope_honors,
        },
        Case {
            id: "core/changefeed-ordering",
            requires: r(&[Put, Delete]).any_of(&[Changes, Pull]),
            run: changefeed_ordering,
        },
    ]
}
