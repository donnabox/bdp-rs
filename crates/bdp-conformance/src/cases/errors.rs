//! Error-shape conformance cases, built on Donna's Q1/Q2 rulings (2026-11-13):
//! - an UNSUPPORTED op answers `not_implemented` (= ABSENT) — asserted by the runner's negative check;
//! - an op given a request it cannot serve must answer its OWN code, NOT `not_implemented`. The
//!   CODE for that moved, by TWO commits and not one: ea2495c6 (2026-11-26) wrote D.8's 422
//!   membership test — 422 iff shrinking the request fixes it — and ae703386 (2026-11-27) put an
//!   advertised-false option on an offered primitive at `invalid-parameter`/400, resolving
//!   405-vs-400. Donna's Q1/Q2 rulings named the obligation; they did not fix this code.
//!
//!   THAT MEMBERSHIP TEST NO LONGER EXISTS. #469 (Donna ACK'd, 2026-11-28) drops 422 from the
//!   fault surface entirely: an over-bound request answers 400 and keeps the `limit-exceeded`
//!   CODE, so there is no longer a status that distinguishes "shrink the request" from any other
//!   400 — *"the fault surface does not split them by status"*. The paragraph above is kept as the
//!   HISTORY of how the code was settled, because the two commits it names are still why the code
//!   is what it is; it is no longer a description of the surface, and nothing in this module
//!   should be read as asserting a 422 row.
//!
//! It also pins the 409 taxonomy: an existence conflict (`create` of an already-existing id) must
//! answer `BdpError::IdentityTaken` (409 `already-exists`, Lydia §71-72), DISTINCT from a declared
//! `constraint-violation` (`Conflict`) and from `RevisionMismatch`.
//!
//! This module covers the revision-guard and tombstone error shapes, plus the out-of-vocabulary
//! path: `list_over_limit_condition` asserts `InvalidParameter` (wire 400 `invalid-parameter`)
//! naming the `where` parameter, kept DISTINCT from the `not_implemented`/absent bucket so the
//! refusal is never silently folded into "absent". The probe is PER-BACKEND (each subject's
//! boundary is where ITS advertised list vocabulary ends) and the transitional `Unprocessable`
//! stand-in is gone. The case's NAME still says "over-limit": its registered id is kept so the
//! coverage manifest and per-subject waivers do not move under another lane, and the rename is a
//! follow-up.

use bdp_primitives::{
    Guards,
    BdpError, CompareOp, ConditionKind, FieldPath, JsonPatch, ListCondition, Filter, MatchKind,
    Page, PrimitiveCapabilities, RawJson, Resource, Rev,
    RequestedId,
};
use bytes::Bytes;
use serde_json::json;

use crate::caps::{CapKind::*, Requirements};
use crate::case::{Case, Ctx, Outcome};
use crate::subject::Subject;
use crate::BoxFut;

macro_rules! tri {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(o) => return o,
        }
    };
}

fn need<T>(
    r: Result<bdp_primitives::BdpResult<T>, BdpError>,
    op: &str,
) -> Result<T, Outcome> {
    match r {
        Ok(br) if br.not_implemented => Err(Outcome::Fail(format!("{op}: advertised but returned not_implemented"))),
        Ok(br) => br.value.ok_or_else(|| Outcome::Fail(format!("{op}: ok but no value"))),
        Err(e) => Err(Outcome::Fail(format!("{op}: unexpected error {e:?}"))),
    }
}

/// The rep's `body` as JSON. `errors.rs` carries its own `tri!`/`need`, and `core.rs`'s `eqp` and
/// `bead_props` are private to that module, so the guard cases here read the body directly.
fn body_json(rep: &Resource) -> Result<serde_json::Value, Outcome> {
    serde_json::from_slice(rep.body.0.as_ref())
        .map_err(|e| Outcome::Fail(format!("rep body is not JSON: {e}")))
}

fn body_is(rep: &Resource, want: &serde_json::Value, what: &str) -> Result<(), Outcome> {
    let got = body_json(rep)?;
    if &got == want {
        Ok(())
    } else {
        Err(Outcome::Fail(format!("{what}: expected {want}, got {got}")))
    }
}

// ---- existence conflict (409 taxonomy) ---------------------------------------

/// `create` of an ALREADY-EXISTING id is an EXISTENCE conflict carrying its OWN code —
/// `BdpError::IdentityTaken` (wire 409 `already-exists`, Lydia §71-72) — kept DISTINCT from a declared
/// `constraint-violation` (`Conflict`) and from `RevisionMismatch` (optimistic concurrency). This is
/// the stricter sibling of `core/create-duplicate-rejected` (which accepts any principled rejection):
/// here the specific 409 code is asserted. Needs `create`; terminus (no create) self-gates out.
fn create_already_exists<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let id = ctx.id("ae");
        // a client-proposed id lands the first time
        tri!(need(s.create(Some(RequestedId::Exact(id.clone())), ctx.body("note", json!({}), json!({}))).await, "create#1"));
        // the SAME id again is an existence conflict → AlreadyExists specifically (not some other reject)
        match s.create(Some(RequestedId::Exact(id.clone())), ctx.body("note", json!({}), json!({}))).await {
            Err(BdpError::IdentityTaken(_)) => Outcome::Pass,
            Err(e) => Outcome::Fail(format!("create-of-existing: expected AlreadyExists (409), got {e:?}")),
            Ok(_) => Outcome::Fail("create of an existing id was accepted; expected AlreadyExists".into()),
        }
    })
}

// ---- revision guard ----------------------------------------------------------

/// `delete` with a non-matching `if_rev` is rejected as `RevisionMismatch` (optimistic concurrency),
/// and `delete` with the correct rev succeeds. Needs a versioned scope advertising `delete` + if_match.
fn delete_if_rev_mismatch<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("ifr");
        let w = tri!(need(s.put(rid.clone(), ctx.body("issue", json!({"v": 1}), json!({})), Guards::default()).await, "put"));
        let good = match w.rev {
            Some(r) => r,
            None => return Outcome::Fail("versioned put returned no rev to guard on".into()),
        };
        let wrong = Rev("conformance-definitely-not-a-real-rev".into());
        match s.delete(rid.clone(), Guards::if_revision(wrong)).await {
            Err(BdpError::RevisionMismatch { .. }) => {}
            Err(e) => return Outcome::Fail(format!("wrong if_rev delete: expected RevisionMismatch, got {e:?}")),
            Ok(_) => return Outcome::Fail("wrong if_rev delete unexpectedly succeeded".into()),
        }
        // the correct rev deletes
        tri!(need(s.delete(rid.clone(), Guards::if_revision(good)).await, "delete(correct if_rev)"));
        Outcome::Pass
    })
}

/// `patch` with a non-matching `if_rev` is rejected as `RevisionMismatch`, and `patch` with the
/// correct rev applies. The MIRROR of `errors/delete-if-rev-mismatch`, and it did not exist until
/// now: `patch` advertises `if_match` in [[core.lumen#PatchCaps]] exactly as `delete` does, and
/// nothing asserted it. `CapSet::patch_if_match` was captured for this and read by nothing, so the
/// flag was dead because the TEST was missing, not because the flag was spurious.
///
/// Why a stale guard must fault rather than quietly win: optimistic concurrency on `patch` is the
/// only thing standing between two concurrent readers-modifiers and a lost update. `put` overwrites
/// wholesale and the loser can at least see its own value gone; a `patch` that ignores its guard
/// merges into a state the caller never read, and the result is a document neither writer intended
/// with both writes reporting success.
///
/// THE FINAL READ IS THE LOAD-BEARING ASSERTION, and that is measured rather than asserted. Three
/// mutations, each run against inmem's three columns:
///
/// ```text
///   A  guard ignored entirely          -> FAIL "wrong if_rev patch unexpectedly succeeded"
///                                         (the status check catches this one)
///   B  fault correctly, apply anyway   -> NO FAILURE. Not because the assertion is weak: inmem's
///                                         `commit` keeps an undo journal and rolls back
///                                         all-or-nothing, so the bug is UNREACHABLE there.
///   B' same, plus the rollback disabled -> FAIL "body after a refused guarded patch: expected
///                                         {"v":1}, got {"v":2}" on all three columns, while the
///                                         STATUS check passed, because the fault was correct.
/// ```
///
/// So the read catches exactly the class a status-only check cannot see, and B shows the class is
/// excluded today by transactionality rather than by this case. Its standing job is therefore to
/// catch a REGRESSION in that rollback — and it does, which is worth more than it first appears:
///
/// `core/apply-atomic-rollback` and `core/apply-all-or-nothing` cover atomicity directly, but both
/// SKIP on the Protocol and Mixed transports, since `apply` is not forwarded over the wire. They
/// run on 3 of 9 columns. This case runs on all 6 versioned columns, so over the wire **it is the
/// only thing in the suite that would notice a broken rollback at all** — B' failed here on
/// `protocol` and `mixed` where the dedicated atomicity cases were skipped.
/// A `patch` addressing the immutable envelope FAULTS and changes nothing.
///
/// Pins only what the spec pins: `/id`, `/provenance` and `/createdAt` are read-only, so a patch
/// addressing them must fault. It deliberately does NOT demand a particular fault code, since the
/// obligation names none — the weight is carried by the state assertions after the refusal.
///
/// WHY A CASE RATHER THAN A UNIT TEST: the envelope is not part of the patch document, so the
/// natural reading is that a pointer into it cannot resolve. That is true of RFC 6902 `replace`,
/// which needs an existing target, and false of `add`, which creates one. An implementation can
/// therefore satisfy the obligation for `replace` and silently violate it for `add` — applying the
/// op, dropping it on writeback, and minting a revision that reports success. One op per case
/// would have missed it; the loop over ops is the point.
fn patch_envelope_is_read_only<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let envelope = [
            ("add", "/id", json!("conformance-stolen-id")),
            ("replace", "/id", json!("conformance-stolen-id")),
            ("add", "/provenance", json!({"by": "conformance"})),
            ("replace", "/provenance", json!({"by": "conformance"})),
            ("add", "/createdAt", json!("1999-01-01T00:00:00Z")),
            ("replace", "/createdAt", json!("1999-01-01T00:00:00Z")),
        ];

        for (op, path, value) in envelope {
            let rid = ctx.rid(&format!("env{}{}", op, path.replace('/', "")));
            let before = tri!(need(
                s.put(rid.clone(), ctx.body("issue", json!({"v": 1}), json!({})), Guards::default()).await,
                "put"
            ));
            let patch = JsonPatch(RawJson(Bytes::from(
                serde_json::to_vec(&json!([{"op": op, "path": path, "value": value}])).unwrap(),
            )));
            match s.patch(rid.clone(), patch, Guards::default()).await {
                Err(BdpError::NotFound(_)) | Err(BdpError::Erased { .. }) => {
                    return Outcome::Fail(format!(
                        "patch {op} {path}: faulted as if the resource were absent, but it was just written"
                    ));
                }
                Err(_) => {}
                Ok(_) => {
                    return Outcome::Fail(format!("patch {op} {path} on the read-only envelope succeeded"));
                }
            }

            // REFUSED MEANS UNCHANGED. A fault that still mints a revision is indistinguishable
            // over the wire from an accepted write, which is the half a status check misses.
            let rep = tri!(need(s.get(&rid, None).await, "get(after refused envelope patch)"));
            tri!(body_is(&rep, &json!({"v": 1}), &format!("body after refused {op} {path}")));
            if rep.id.id != before.id {
                return Outcome::Fail(format!("patch {op} {path} moved the id to {:?}", rep.id.id));
            }
            // An unversioned scope has no rev to compare, so this half runs where one exists.
            if before.rev.is_some() && rep.id.rev != before.rev {
                return Outcome::Fail(format!(
                    "patch {op} {path} was refused but minted a revision ({:?} -> {:?})",
                    before.rev, rep.id.rev
                ));
            }
        }

        // THE POSITIVE CONTROL. Without it a `patch` that refused everything would pass.
        let rid = ctx.rid("envctl");
        tri!(need(
            s.put(rid.clone(), ctx.body("issue", json!({"v": 1}), json!({})), Guards::default()).await,
            "put(control)"
        ));
        let patch = JsonPatch(RawJson(Bytes::from(
            serde_json::to_vec(&json!([{"op": "replace", "path": "/body/v", "value": 2}])).unwrap(),
        )));
        tri!(need(s.patch(rid.clone(), patch, Guards::default()).await, "patch(control)"));
        let rep = tri!(need(s.get(&rid, None).await, "get(control)"));
        tri!(body_is(&rep, &json!({"v": 2}), "body after a legal patch"));
        Outcome::Pass
    })
}

/// `put` is the ONLY primitive carrying all three write guards, and it had a case for none of them.
///
/// `patch` and `delete` each had their revision guard covered. `put` — the primitive most likely to
/// clobber — had `if_match`, `if_none_match` and `precondition` advertised by every backend and
/// exercised by nothing in the grid. The three cases below take one guard each.
///
/// Each asserts the same two things in the same order, because the fault is the cheap half:
/// the CORRECT fault code, then THE WRITE DID NOT LAND. A guard that faults after writing is the
/// lost update it exists to prevent, and a check that reads only the status cannot see it.
fn put_if_rev_mismatch<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("puifr");
        let first = tri!(need(
            s.put(rid.clone(), ctx.body("issue", json!({"v": 1}), json!({})), Guards::default()).await,
            "put"
        ));
        let good = match first.rev {
            Some(r) => r,
            None => return Outcome::Fail("versioned put returned no rev to guard on".into()),
        };

        let wrong = Rev("conformance-definitely-not-a-real-rev".into());
        match s
            .put(rid.clone(), ctx.body("issue", json!({"v": 2}), json!({})), Guards::if_revision(wrong))
            .await
        {
            Err(BdpError::RevisionMismatch { .. }) => {}
            Err(e) => return Outcome::Fail(format!("stale if_match put: expected RevisionMismatch, got {e:?}")),
            Ok(_) => return Outcome::Fail("stale if_match put unexpectedly succeeded".into()),
        }

        let rep = tri!(need(s.get(&rid, None).await, "get(after refused put)"));
        tri!(body_is(&rep, &json!({"v": 1}), "body after a refused if_match put"));
        if rep.id.rev.as_ref() != Some(&good) {
            return Outcome::Fail(format!(
                "a refused if_match put moved the revision from {good:?} to {:?}",
                rep.id.rev
            ));
        }

        tri!(need(
            s.put(rid.clone(), ctx.body("issue", json!({"v": 3}), json!({})), Guards::if_revision(good)).await,
            "put(matching if_match)"
        ));
        let rep = tri!(need(s.get(&rid, None).await, "get(after accepted put)"));
        tri!(body_is(&rep, &json!({"v": 3}), "body after an accepted if_match put"));
        Outcome::Pass
    })
}

/// `if_none_match` is create-if-absent, and `put` is the only primitive that takes it.
///
/// The fault on an occupied id is `IdentityTaken` — the SAME code as a `create` collision, so a
/// client keeps one id-taken handler (Lydia §71-72). Kept distinct from `PreconditionFailed`: this
/// guard is about EXISTENCE, the other about STATE, and collapsing them would make a client retry
/// the wrong thing.
fn put_if_absent_on_occupied<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("puifa");

        // A free id: the guard holds, so the write lands. This half is also the positive control —
        // without it, a `put` that refused every guarded write would pass.
        tri!(need(
            s.put(rid.clone(), ctx.body("issue", json!({"v": 1}), json!({})), Guards::if_absent()).await,
            "put(if_none_match on a free id)"
        ));
        let before = tri!(need(s.get(&rid, None).await, "get(after the absent-id put)"));
        tri!(body_is(&before, &json!({"v": 1}), "body after if_none_match on a free id"));

        // Now occupied: the same guard must refuse, with the create-collision code.
        match s
            .put(rid.clone(), ctx.body("issue", json!({"v": 2}), json!({})), Guards::if_absent())
            .await
        {
            Err(BdpError::IdentityTaken(_)) => {}
            Err(e) => {
                return Outcome::Fail(format!(
                    "if_none_match on an occupied id: expected IdentityTaken (the create-collision code), got {e:?}"
                ))
            }
            Ok(_) => return Outcome::Fail("if_none_match on an occupied id unexpectedly succeeded".into()),
        }

        let rep = tri!(need(s.get(&rid, None).await, "get(after refused put)"));
        tri!(body_is(&rep, &json!({"v": 1}), "body after a refused if_none_match put"));
        if rep.id.rev != before.id.rev {
            return Outcome::Fail(format!(
                "a refused if_none_match put moved the revision from {:?} to {:?}",
                before.id.rev, rep.id.rev
            ));
        }
        Outcome::Pass
    })
}

/// `precondition` is a STATE guard: the write applies only while the resource satisfies the filter.
///
/// The ordering matters. The guard is checked against the state at the time of the write, so the
/// case makes the SAME guard hold and then stop holding, with the failing attempt last. A guard
/// evaluated against the incoming body rather than the stored resource would pass a test that only
/// ever checked an unsatisfiable filter.
fn put_precondition_unsatisfied<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("pupc");
        tri!(need(
            s.put(rid.clone(), ctx.body("issue", json!({"status": "open"}), json!({})), Guards::default()).await,
            "put"
        ));

        // ROOT-ADDRESSED, like every passing `list` case: 0.2.3 filters address the representation,
        // so the payload lives under `/body`. A bare `["status"]` is what fs refused and what inmem
        // and postgres accepted, which is the divergence this case now pins rather than inherits.
        let guard = |want: &str| Guards {
            precondition: Some(Filter(vec![ListCondition::Compare {
                field: FieldPath(vec!["body".into(), "status".into()]),
                op: CompareOp::Eq,
                value: RawJson(Bytes::from(format!("\"{want}\""))),
            }])),
            ..Default::default()
        };

        // The guard holds, so the write lands — and this is the positive control.
        tri!(need(
            s.put(rid.clone(), ctx.body("issue", json!({"status": "closed"}), json!({})), guard("open")).await,
            "put(satisfied precondition)"
        ));
        let before = tri!(need(s.get(&rid, None).await, "get(after the satisfied put)"));
        tri!(body_is(&before, &json!({"status": "closed"}), "body after a satisfied precondition"));

        // The same guard no longer holds.
        match s
            .put(rid.clone(), ctx.body("issue", json!({"status": "reopened"}), json!({})), guard("open"))
            .await
        {
            Err(BdpError::PreconditionFailed { .. }) => {}
            Err(e) => {
                return Outcome::Fail(format!(
                    "unsatisfied precondition: expected PreconditionFailed, got {e:?}"
                ))
            }
            Ok(_) => return Outcome::Fail("a put with an unsatisfied precondition succeeded".into()),
        }

        let rep = tri!(need(s.get(&rid, None).await, "get(after refused put)"));
        tri!(body_is(&rep, &json!({"status": "closed"}), "body after a refused precondition put"));
        if rep.id.rev != before.id.rev {
            return Outcome::Fail(format!(
                "a refused precondition put moved the revision from {:?} to {:?}",
                before.id.rev, rep.id.rev
            ));
        }
        Outcome::Pass
    })
}

fn patch_if_rev_mismatch<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("pifr");
        let w = tri!(need(
            s.put(rid.clone(), ctx.body("issue", json!({"v": 1}), json!({})), Guards::default()).await,
            "put"
        ));
        let good = match w.rev {
            Some(r) => r,
            None => return Outcome::Fail("versioned put returned no rev to guard on".into()),
        };

        let patch = |to: i32| {
            JsonPatch(RawJson(Bytes::from(
                serde_json::to_vec(&json!([{"op": "replace", "path": "/body/v", "value": to}])).unwrap(),
            )))
        };

        let wrong = Rev("conformance-definitely-not-a-real-rev".into());
        match s.patch(rid.clone(), patch(2), Guards::if_revision(wrong)).await {
            Err(BdpError::RevisionMismatch { .. }) => {}
            Err(e) => return Outcome::Fail(format!("wrong if_rev patch: expected RevisionMismatch, got {e:?}")),
            Ok(_) => return Outcome::Fail("wrong if_rev patch unexpectedly succeeded".into()),
        }

        // REFUSED MEANS NOT APPLIED. A fault with the mutation already written is the lost update
        // this guard exists to prevent, and it is invisible to a check that only reads the status.
        let rep = tri!(need(s.get(&rid, None).await, "get(after refused patch)"));
        tri!(body_is(&rep, &json!({"v": 1}), "body after a refused guarded patch"));

        // And the correct rev applies.
        tri!(need(s.patch(rid.clone(), patch(3), Guards::if_revision(good)).await, "patch(correct if_rev)"));
        let rep = tri!(need(s.get(&rid, None).await, "get(after accepted patch)"));
        tri!(body_is(&rep, &json!({"v": 3}), "body after an accepted guarded patch"));
        Outcome::Pass
    })
}

// ---- tombstone discipline (Erased vs NotFound) -------------------------------
//
// These two cases gate on the `Tombstones` CAPABILITY, not on versioned-ness. They used to gate on
// `versioned`, which was only ever a proxy: a tombstone is a revision, so an unversioned scope
// cannot keep one — but the converse does not follow, and a versioned scope that chose not to keep
// tombstones would have been tested against the wrong expectation. The capability says it directly,
// so the gate now asks the question it means to ask.

/// Where deletion is TERMINAL, a deleted resource reads back as `Erased{at}` — a tombstone, 410 —
/// and NOT as `NotFound`. The distinction is the whole point: a client must be able to tell "this
/// was retired" from "this was never here".
fn erased_on_delete<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("erz");
        tri!(need(s.put(rid.clone(), ctx.body("issue", json!({}), json!({})), Guards::default()).await, "put"));
        tri!(need(s.delete(rid.clone(), Guards::default()).await, "delete"));
        match s.get(&rid, None).await {
            Err(BdpError::Erased { .. }) => Outcome::Pass,
            Err(BdpError::NotFound(_)) => Outcome::Fail(
                "a scope advertising Tombstones read a retired id back as NotFound; expected Erased".into(),
            ),
            Err(e) => Outcome::Fail(format!("expected Erased after delete, got {e:?}")),
            Ok(_) => Outcome::Fail("deleted resource still readable".into()),
        }
    })
}

/// Where deletion is terminal, the IDENTITY is terminal too: a `create` or `put` over a retired id
/// is refused `IdentityTaken` and never revives it. This is the half of the rule that is NOT
/// revision-dependent, and the half a resurrection bug breaks while the 410 above still passes.
///
/// This is Appendix E's guarantee 1 ("never reused") UPHELD, and it holds here because the scope
/// declares `permanent` — not because the guarantee is unconditional. Its mirror is
/// `errors/notfound-without-tombstones`, which asserts the opposite under `reusable` and is equally
/// conformant. Keyed on the declared trait, so it is right whatever Appendix E's wording becomes.
fn retired_identity_is_terminal<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("term");
        tri!(need(s.put(rid.clone(), ctx.body("issue", json!({"v": 1}), json!({})), Guards::default()).await, "put"));
        tri!(need(s.delete(rid.clone(), Guards::default()).await, "delete"));

        // WHICH fault turns on the GUARD, not the operation. Every `put` is id-rooted, so rooting
        // cannot discriminate: a BARE put targets the resource, so a retired target is `Erased`
        // (410) — the same answer `get` gives; a put under `ifAbsent` claims the name, so a spent id
        // is `IdentityTaken` (409), as a `create` collision is. What matters for TERMINALITY is that
        // neither revives the identity, which is asserted by the final read below.
        match s.put(rid.clone(), ctx.body("issue", json!({"v": 2}), json!({})), Guards::default()).await {
            Err(BdpError::Erased { .. }) => {}
            Err(e) => {
                return Outcome::Fail(format!(
                    "a BARE put over a retired id: expected Erased (410), got {e:?}"
                ))
            }
            Ok(_) => return Outcome::Fail("put over a retired id SUCCEEDED — the identity was revived".into()),
        }
        match s.put(rid.clone(), ctx.body("issue", json!({"v": 3}), json!({})), Guards::if_absent()).await {
            Err(BdpError::IdentityTaken(_)) => {}
            Err(e) => {
                return Outcome::Fail(format!(
                    "a put under ifAbsent over a spent id: expected IdentityTaken (409), got {e:?}"
                ))
            }
            Ok(_) => {
                return Outcome::Fail(
                    "a guarded put over a retired id SUCCEEDED — the identity was revived".into(),
                )
            }
        }
        // `create` at the same id must agree: one id-taken answer, however the caller asks.
        match s.create(Some(RequestedId::Exact(rid.id.clone())), ctx.body("issue", json!({"v": 3}), json!({}))).await {
            Err(BdpError::IdentityTaken(_)) => {}
            Ok(br) if br.not_implemented => {} // create not offered: nothing to check here
            Err(e) => return Outcome::Fail(format!("create over a retired id: expected IdentityTaken, got {e:?}")),
            Ok(_) => return Outcome::Fail("create over a retired id SUCCEEDED — the identity was revived".into()),
        }
        // And it is still a tombstone, not something the refused writes resurrected.
        match s.get(&rid, None).await {
            Err(BdpError::Erased { .. }) => Outcome::Pass,
            other => Outcome::Fail(format!("after the refused writes the id should still be Erased, got {other:?}")),
        }
    })
}

/// Under `idModel: reusable`, a deleted resource reads back as `NotFound` — there is no tombstone to
/// retain — and the id is free again. Asserting the id is reusable is what makes this a test of the
/// relaxation rather than just of the 404.
///
/// THIS CASE RUNS ONLY WHERE APPENDIX E's GUARANTEES 1 AND 14 ARE RELAXED, and anyone mapping this
/// suite onto that list needs to know it. Read literally, guarantee 1 ("a stable identity per
/// resource — never reused") and guarantee 14 ("the tombstone is kept") forbid exactly what this
/// case asserts. They are not unconditional: `IdModel` ([[core.lumen#IdModel]]) exists to make
/// guarantee 1 optional, and `delete`'s own text already relaxed the tombstone under `unversioned`.
/// Lydia's bdp#418 trait-conditions both entries so the list says so outright; this case is gated on
/// the DECLARED TRAIT rather than on that wording, so it is correct before and after #418 lands.
///
/// Its mirror is `errors/retired-identity-is-terminal`, which upholds guarantee 1 under `permanent`.
/// Between them the gate is the thing being tested: neither scope is non-conformant, and a suite
/// that derived an unconditional obligation from the list would fail whichever one it ran on.
fn notfound_without_tombstones<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("nf");
        tri!(need(s.put(rid.clone(), ctx.body("issue", json!({"v": 1}), json!({})), Guards::default()).await, "put"));
        tri!(need(s.delete(rid.clone(), Guards::default()).await, "delete"));
        match s.get(&rid, None).await {
            Err(BdpError::NotFound(_)) => {}
            Err(BdpError::Erased { .. }) => {
                return Outcome::Fail(
                    "a scope that does not advertise Tombstones answered Erased (410); without the \
                     capability a retired id must read NotFound (404)"
                        .into(),
                )
            }
            Err(e) => return Outcome::Fail(format!("expected NotFound after delete, got {e:?}")),
            Ok(_) => return Outcome::Fail("deleted resource still readable".into()),
        }
        // The id is reusable — the cost of the relaxation, and why it must be advertised.
        //
        // `not_implemented` is a FAIL here, not a pass: this case requires `Put`, so the subject
        // advertised it, and answering the absent signal is the advertised-implies-implemented
        // breach. Passing on it would make the case report "relaxation verified" having verified
        // nothing — a vacuous pass. The runner's capability check would also catch this, but a case
        // must fail on its own terms rather than lean on a sibling row to go red.
        match s.put(rid.clone(), ctx.body("issue", json!({"v": 2}), json!({})), Guards::default()).await {
            Ok(br) if br.not_implemented => Outcome::Fail(
                "put is advertised (this case requires it) but answered not_implemented, so the \
                 id-reuse half of the relaxation went untested"
                    .into(),
            ),
            Ok(_) => Outcome::Pass,
            Err(e) => Outcome::Fail(format!(
                "without Tombstones a deleted id is free again, so re-writing it must succeed; got {e:?}"
            )),
        }
    })
}

// ---- limits-exceeded (Donna's capability-boundary code) ----------------------

/// A `list` request OUTSIDE the subject's advertised list vocabulary must reject with
/// `BdpError::InvalidParameter { param: "where", .. }` (wire 400 `invalid-parameter`) — NOT
/// `not_implemented`/absent (only legal for an unsupported OP), NOT a generic `Unprocessable` — or
/// honour it (a scope may support more than it advertises).
///
/// THE NAME STILL SAYS "over-limit" AND THE CONDITION NO LONGER IS. ea2495c6 (PR #460, 2026-11-26)
/// reserved 422 for a numeric bound shrinking fixes, and ae703386 (2026-11-27) put an
/// advertised-false or out-of-vocabulary option at 400 on the fixability axis — no smaller
/// request succeeds. `list` declares
/// `[400]` and never 422, so the old expectation asked for a status this operation does not
/// declare. The registered case id is kept so the coverage manifest and the per-subject waivers do
/// not move under another lane; the rename is carried as a follow-up.
///
/// The over-limit probe is PER-BACKEND, because each backend's boundary is where ITS advertised caps
/// end (Shelly / caps co-design):
///  - a subject advertising a SUBSET of condition KINDS (pg, dolt) → probe an UNADVERTISED kind
///    (`Contains`); its boundary surfaces as `limit: "conditions"`;
///  - a subject advertising ALL kinds (fs) has no unadvertised-kind case → probe a mode inside a kind
///    it DOES advertise but cannot honour: a Regex `Matches` (fs does Substring+Glob, not Regex); its
///    boundary surfaces as `limit: "matches"`.
/// The match-MODE sub-capability isn't in `ListCaps` yet (future caps/Types co-design), so the Regex
/// probe isn't cap-gated; a backend that actually honours Regex simply returns `Ok` (also acceptable).
/// The `limit` STRING is backend-specific and provisional, so it is NOT asserted — only the variant
/// and `capability == "list"` are.
fn list_over_limit_condition<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let advertised: Vec<ConditionKind> = s
            .capabilities()
            .into_iter()
            .find_map(|c| match c {
                PrimitiveCapabilities::List(lc) => Some(lc.conditions),
                _ => None,
            })
            .unwrap_or_default();

        let rid = ctx.rid("ol");
        tri!(need(s.put(rid.clone(), ctx.body("issue", json!({"tags": ["x"], "title": "xx"}), json!({})), Guards::default()).await, "put"));

        // Pick THIS subject's actual over-limit request.
        let kind_candidates = [ConditionKind::Contains, ConditionKind::ContainsAny, ConditionKind::Excludes];
        let filter = match kind_candidates.into_iter().find(|c| !advertised.contains(c)) {
            // advertises a subset of kinds → an unadvertised kind is over-limit
            Some(_) => Filter(vec![ListCondition::Contains {
                field: FieldPath(vec!["body".into(), "tags".into()]),
                value: RawJson(Bytes::from(serde_json::to_vec(&json!("x")).unwrap())),
            }]),
            // advertises every kind → an over-limit MODE within an advertised kind: a Regex `Matches`
            None => Filter(vec![ListCondition::Matches {
                field: FieldPath(vec!["body".into(), "title".into()]),
                pattern: "x.*".into(),
                using: MatchKind::Regex,
            }]),
        };

        match s.list(&filter, None, Page::default()).await {
            // `param` names the Filter the caller sent, matching the field-path refusals. A
            // direct subject carries "where"; a protocol subject arrives with `param` EMPTY,
            // because the Problem has no `param` member and `client.rs` rebuilds from `detail`.
            // Both shapes are accepted; pinning `param` alone would fail every protocol subject.
            Err(BdpError::InvalidParameter { ref param, ref detail })
                if param == "where" || detail.contains("where") || detail.contains("condition") =>
            {
                Outcome::Pass
            }
            Err(BdpError::InvalidParameter { param, detail }) => Outcome::Fail(format!(
                "out-of-vocabulary list → InvalidParameter but param={param:?} detail={detail:?} \
                 (expected the refusal to name `where` or the condition)"
            )),
            // Absent is WRONG here: list IS advertised; over-limit must not degrade to not_implemented.
            Ok(br) if br.not_implemented => Outcome::Fail(
                "out-of-vocabulary list answered not_implemented (absent); `list` IS advertised, so \
                 the refusal needs the distinct `invalid-parameter` code".into(),
            ),
            // A scope may actually support the probed kind/mode — honouring it is acceptable.
            Ok(_) => Outcome::Pass,
            Err(e) => Outcome::Fail(format!(
                "out-of-vocabulary list rejected as {e:?}, expected \
                 BdpError::InvalidParameter{{param:\"where\"}} (400, ea2495c6 + ae703386)"
            )),
        }
    })
}

/// A NO-CHANGE delete mints nothing: no revision, no tombstone, no change event. Appendix E.9 is
/// explicit — a durable change record per resource per commit, "none for a failed or no-change
/// request" — and two deletes are no-change: one on an id that never existed, and a second on an
/// already-retired resource.
///
/// This case exists because the defect it catches was INVISIBLE to the suite and actively corrupted
/// it. A delete of a never-created id minted a tombstone, so a later `get` answered 410 — which
/// meant a case could "verify" tombstone semantics with its seed `put` never having run, and claim
/// both a delete row and a 410 row while testing neither (Connie's finding, 2026-11-23). It is also
/// a live hazard under `idModel: permanent`: retiring an id that was never admitted burns it
/// forever, so any caller could consume any unused id just by deleting it.
///
/// The RESPONSE to a delete of a never-created id is deliberately NOT asserted — whether it is a
/// quiet no-op success or a `NotFound` fault is an open spec question (404 is declared on `delete`
/// and this is its only natural producer; `delete` is also declared idempotent). What this asserts is
/// the part true under either reading: nothing is minted and nothing is published.
fn no_change_delete_mints_nothing<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let ghost = ctx.rid("ghost");

        // (a) An id that never existed. Either answer is acceptable; a 410 afterwards is not.
        match s.delete(ghost.clone(), Guards::default()).await {
            Ok(br) if br.not_implemented => {
                return Outcome::Fail("delete is advertised but returned not_implemented".into())
            }
            Ok(_) | Err(BdpError::NotFound(_)) => {}
            Err(e) => {
                return Outcome::Fail(format!(
                    "delete of a never-created id should be a no-op success or NotFound, got {e:?}"
                ))
            }
        }
        // The decisive assertion: it must not have become a tombstone. 410 here means an identity
        // that was never admitted is now retired.
        match s.get(&ghost, None).await {
            Err(BdpError::NotFound(_)) => {}
            Err(BdpError::Erased { .. }) => {
                return Outcome::Fail(
                    "deleting an id that NEVER existed minted a tombstone: the later read answered \
                     Erased (410) instead of NotFound (404), so an identity never admitted is now \
                     retired — and under idModel: permanent that id is burned forever"
                        .into(),
                )
            }
            Err(e) => return Outcome::Fail(format!("expected NotFound for a never-created id, got {e:?}")),
            Ok(br) if br.not_implemented => return Outcome::Fail("get is the floor but answered not_implemented".into()),
            Ok(_) => return Outcome::Fail("a never-created id is readable".into()),
        }

        // (b) A real resource, deleted twice. The second delete is a no-change request, so it must
        //     mint no second revision — the tombstone revision must not move.
        let rid = ctx.rid("nochg");
        tri!(need(s.put(rid.clone(), ctx.body("issue", json!({}), json!({})), Guards::default()).await, "put"));
        let first = tri!(need(s.delete(rid.clone(), Guards::default()).await, "delete#1"));
        let second = tri!(need(s.delete(rid.clone(), Guards::default()).await, "delete#2"));
        // Only comparable where the scope mints revisions at all; an unversioned scope reports none.
        if let (Some(a), Some(b)) = (first.rev.as_ref(), second.rev.as_ref()) {
            if a.0 != b.0 {
                return Outcome::Fail(format!(
                    "a second delete minted a NEW revision ({} -> {}): one logical change, so the \
                     second is a no-change request and must mint nothing",
                    a.0, b.0
                ));
            }
        }
        Outcome::Pass
    })
}

/// Where a scope retains a record of the retirement, a `delete` of an id that NEVER EXISTED faults
/// `NotFound` (404) — Donna's ruling. An absent target is not a resource to retire, so there is
/// nothing for `delete` to act on, and the declared 404 has no other natural producer.
///
/// Keyed on `permanent` ALONE since bdp#416: the retirement record IS the retired-id accounting.
/// This was keyed on `versioned OR permanent` while `versioned` + `reusable` was still an open
/// question — that pair is now forbidden, so a scope whose only record is a tombstone revision
/// cannot exist, and `versioned` ⇒ `permanent` makes the first disjunct redundant rather than
/// wrong. A `reusable` scope retains no record, so "already retired" and "never existed" are one
/// state and it answers the idempotent success instead — which is why this is gated rather than
/// universal, and why `core/delete-idempotent` is NOT gated at all.
///
/// WHAT THIS CASE CANNOT TELL YOU: it passes on inmem and postgres, both of which answer the 404 by
/// finding no `head` row — and `head` is the last entry of the REVISION LOG. So on every subject
/// here the obligation is discharged by a revision mechanism, not by id accounting, and the case
/// cannot see the difference. In `unversioned` + `permanent`, legal and unoccupied, there is no
/// revision log to consult and a separate retired-id set is required; this case would be the thing
/// that catches a backend lacking one, and today it has no subject to catch it on.
fn never_existed_delete_faults_404<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let ghost = ctx.rid("ghost404");
        match s.delete(ghost.clone(), Guards::default()).await {
            Err(BdpError::NotFound(_)) => {}
            Ok(br) if br.not_implemented => {
                return Outcome::Fail("delete is advertised but returned not_implemented".into())
            }
            Ok(_) => {
                return Outcome::Fail(
                    "delete of an id that never existed succeeded; a scope that can tell \
                     never-existed from already-retired must fault NotFound (404)"
                        .into(),
                )
            }
            Err(e) => return Outcome::Fail(format!("expected NotFound for a never-created id, got {e:?}")),
        }
        // And it still minted nothing — the id must remain claimable.
        match s.get(&ghost, None).await {
            Err(BdpError::NotFound(_)) => Outcome::Pass,
            Err(BdpError::Erased { .. }) => Outcome::Fail(
                "the failed delete minted a tombstone anyway: the id is now retired despite the \
                 404, so it has been burned"
                    .into(),
            ),
            other => Outcome::Fail(format!("expected the id to stay absent, got {other:?}")),
        }
    })
}

/// A scope declaring `idModel: reusable` and offering `delete` MUST advertise `precondition` ON
/// `delete`. Donna's ruling, NARROWED by bdp#416 (merged `c511f88c`) from "at least one guard —
/// `ifRevision` or `precondition`" to `precondition` alone: "It cannot discharge this with
/// `ifRevision`: `reusable` requires `unversioned`, so no revision exists for `If-Match` to carry,
/// and `precondition` is the only guard such a scope can offer at all."
///
/// The obligation binds `delete` specifically rather than the writes in general: the hazard is a
/// delete RETRY against an id recycled in between, so guarding `put` while leaving `delete`
/// unguarded satisfies a looser rule and stays unsafe.
///
/// No behaviour change on any subject here — fs, the only `reusable` scope, advertises
/// `precondition: true` and `if_match: false`, so it satisfied both the loose and the narrow form.
/// The configuration the loose form admitted (discharging with `ifRevision` alone) is now doubly
/// impossible: such a scope would need to be `reusable` to owe the guard and `versioned` to have a
/// revision for `If-Match`, and that pair is forbidden outright.
///
/// A capability-document constraint rather than a behavioural one — a conditional invariant across
/// two advertisements. It is checkable here precisely because this harness is not denominated on the
/// wire surface, where such a cross-field invariant could never be a row.
fn reusable_scope_guards_delete<'a>(s: &'a dyn Subject, _ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let del = s.capabilities().into_iter().find_map(|c| match c {
            PrimitiveCapabilities::Delete(d) => Some(d),
            _ => None,
        });
        match del {
            None => Outcome::Pass, // delete not offered: the obligation does not arise
            Some(d) if d.precondition => Outcome::Pass,
            Some(_) => Outcome::Fail(
                "scope declares idModel: reusable and offers delete, but does not advertise \
                 precondition on delete — so a client has no safe way to retry a delete, and \
                 cannot learn that from a failure, because the unsafe retry SUCCEEDS"
                    .into(),
            ),
        }
    })
}

// ---- the suite slice ---------------------------------------------------------

pub fn cases() -> Vec<Case> {
    vec![
        Case {
            id: "errors/create-already-exists",
            requires: Requirements::new(&[Create, Get]),
            run: create_already_exists,
        },
        Case {
            id: "errors/patch-envelope-is-read-only",
            requires: Requirements::new(&[Patch, Put, Get]),
            run: patch_envelope_is_read_only,
        },
        Case {
            id: "errors/patch-if-rev-mismatch",
            requires: Requirements::new(&[Patch, Put, Get]).versioned().patch_if_match(),
            run: patch_if_rev_mismatch,
        },
        Case {
            id: "errors/put-if-rev-mismatch",
            requires: Requirements::new(&[Put, Get]).versioned().put_if_match(),
            run: put_if_rev_mismatch,
        },
        Case {
            id: "errors/put-if-absent-on-occupied",
            requires: Requirements::new(&[Put, Get]).put_if_none_match(),
            run: put_if_absent_on_occupied,
        },
        Case {
            id: "errors/put-precondition-unsatisfied",
            requires: Requirements::new(&[Put, Get]).put_precondition(),
            run: put_precondition_unsatisfied,
        },
        Case {
            id: "errors/delete-if-rev-mismatch",
            requires: Requirements::new(&[Delete, Put, Get]).versioned().delete_if_match(),
            run: delete_if_rev_mismatch,
        },
        Case {
            id: "errors/erased-on-delete",
            requires: Requirements::new(&[Delete, Put, Get]).tombstones(),
            run: erased_on_delete,
        },
        Case {
            id: "errors/retired-identity-is-terminal",
            requires: Requirements::new(&[Delete, Put, Get]).tombstones(),
            run: retired_identity_is_terminal,
        },
        Case {
            id: "errors/notfound-without-tombstones",
            requires: Requirements::new(&[Delete, Put, Get]).no_tombstones(),
            run: notfound_without_tombstones,
        },
        Case {
            id: "errors/no-change-delete-mints-nothing",
            requires: Requirements::new(&[Delete, Put, Get]),
            run: no_change_delete_mints_nothing,
        },
        Case {
            id: "errors/never-existed-delete-404",
            requires: Requirements::new(&[Delete, Get]).retirement_record(),
            run: never_existed_delete_faults_404,
        },
        Case {
            id: "errors/reusable-scope-guards-delete",
            requires: Requirements::new(&[Delete]).no_tombstones(),
            run: reusable_scope_guards_delete,
        },
        Case {
            id: "errors/list-over-limit-condition",
            requires: Requirements::new(&[List, Put]),
            run: list_over_limit_condition,
        },
    ]
}
