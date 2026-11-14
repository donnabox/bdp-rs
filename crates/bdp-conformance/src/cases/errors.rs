//! Error-shape conformance cases, built on Donna's Q1/Q2 rulings (2026-11-13):
//! - an UNSUPPORTED op answers `not_implemented` (= ABSENT) — asserted by the runner's negative check;
//! - an op given an OVER-LIMIT request must answer its OWN code (`BdpError::LimitExceeded`, wire 422),
//!   NOT `not_implemented`.
//!
//! It also pins the 409 taxonomy: an existence conflict (`create` of an already-existing id) must
//! answer `BdpError::AlreadyExists` (409 `already-exists`, Lydia §71-72), DISTINCT from a declared
//! `constraint-violation` (`Conflict`) and from `RevisionMismatch`.
//!
//! This module covers the revision-guard and tombstone error shapes, plus the limits-exceeded path:
//! [`is_limits_exceeded`] matches the now-integrated `LimitExceeded` code (with a transitional
//! `Unprocessable` arm until every backend emit-site is wired), kept DISTINCT from the
//! `not_implemented`/absent bucket so an over-limit refusal is never silently folded into "absent".

use bdp_primitives::{
    BdpError, ConditionKind, FieldPath, ListCondition, ListFilter, Page, PrimitiveCapabilities,
    RawJson, Rev,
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

// ---- existence conflict (409 taxonomy) ---------------------------------------

/// `create` of an ALREADY-EXISTING id is an EXISTENCE conflict carrying its OWN code —
/// `BdpError::AlreadyExists` (wire 409 `already-exists`, Lydia §71-72) — kept DISTINCT from a declared
/// `constraint-violation` (`Conflict`) and from `RevisionMismatch` (optimistic concurrency). This is
/// the stricter sibling of `core/create-duplicate-rejected` (which accepts any principled rejection):
/// here the specific 409 code is asserted. Needs `create`; terminus (no create) self-gates out.
fn create_already_exists<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let id = ctx.id("ae");
        // a client-proposed id lands the first time
        tri!(need(s.create(Some(id.clone()), ctx.body("note", json!({}), json!({}))).await, "create#1"));
        // the SAME id again is an existence conflict → AlreadyExists specifically (not some other reject)
        match s.create(Some(id.clone()), ctx.body("note", json!({}), json!({}))).await {
            Err(BdpError::AlreadyExists(_)) => Outcome::Pass,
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
        let w = tri!(need(s.put(rid.clone(), ctx.body("issue", json!({"v": 1}), json!({}))).await, "put"));
        let good = match w.rev {
            Some(r) => r,
            None => return Outcome::Fail("versioned put returned no rev to guard on".into()),
        };
        let wrong = Rev("conformance-definitely-not-a-real-rev".into());
        match s.delete(rid.clone(), Some(wrong)).await {
            Err(BdpError::RevisionMismatch { .. }) => {}
            Err(e) => return Outcome::Fail(format!("wrong if_rev delete: expected RevisionMismatch, got {e:?}")),
            Ok(_) => return Outcome::Fail("wrong if_rev delete unexpectedly succeeded".into()),
        }
        // the correct rev deletes
        tri!(need(s.delete(rid.clone(), Some(good)).await, "delete(correct if_rev)"));
        Outcome::Pass
    })
}

// ---- tombstone discipline (Erased vs NotFound) -------------------------------

/// On a VERSIONED scope, a deleted resource reads back as `Erased{at}` (a tombstone revision), not
/// `NotFound` — the history is retained.
fn erased_on_versioned_delete<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("erz");
        tri!(need(s.put(rid.clone(), ctx.body("issue", json!({}), json!({}))).await, "put"));
        tri!(need(s.delete(rid.clone(), None).await, "delete"));
        match s.get(&rid, None).await {
            Err(BdpError::Erased { .. }) => Outcome::Pass,
            Err(BdpError::NotFound(_)) => Outcome::Fail("versioned delete read back as NotFound; expected Erased tombstone".into()),
            Err(e) => Outcome::Fail(format!("expected Erased after versioned delete, got {e:?}")),
            Ok(_) => Outcome::Fail("deleted resource still readable".into()),
        }
    })
}

/// On an UNVERSIONED scope, a deleted resource reads back as `NotFound` (no tombstone to retain).
fn notfound_on_unversioned_delete<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("nf");
        tri!(need(s.put(rid.clone(), ctx.body("issue", json!({}), json!({}))).await, "put"));
        tri!(need(s.delete(rid.clone(), None).await, "delete"));
        match s.get(&rid, None).await {
            Err(BdpError::NotFound(_)) => Outcome::Pass,
            Err(e) => Outcome::Fail(format!("expected NotFound after unversioned delete, got {e:?}")),
            Ok(_) => Outcome::Fail("deleted resource still readable".into()),
        }
    })
}

// ---- limits-exceeded SEAM ----------------------------------------------------

/// Donna's "limits exceeded" code, now integrated (`BdpError::LimitExceeded`, wire 422). An ADVERTISED
/// op given a request that exceeds its advertised limits must reject with THIS code — distinct from
/// `not_implemented` (absent) and from a silent wrong answer.
fn is_limits_exceeded(e: &BdpError) -> bool {
    matches!(e, BdpError::LimitExceeded { .. })
        // TRANSITIONAL: backends not yet wired to emit LimitExceeded still reject an over-limit request
        // with `Unprocessable` (pg's unadvertised-List-condition is the first emit-site, landing in a
        // follow-on integration). Drop this arm once every emit-site is wired.
        || matches!(e, BdpError::Unprocessable(_))
}

/// list given a condition kind it does NOT advertise = an over-limit request. It must reject via the
/// limits-exceeded path (NOT `not_implemented`/absent, which is only legal for an unsupported OP),
/// or honour it (a scope may support more than it advertises). Self-gates: skipped where the subject
/// advertises every condition (nothing to exceed).
fn list_over_limit_condition<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        // Find a condition kind this subject's `list` does NOT advertise.
        let advertised: Vec<ConditionKind> = s
            .capabilities()
            .into_iter()
            .find_map(|c| match c {
                PrimitiveCapabilities::List(lc) => Some(lc.conditions),
                _ => None,
            })
            .unwrap_or_default();
        let candidates = [ConditionKind::Contains, ConditionKind::ContainsAny, ConditionKind::Excludes];
        let unsupported = candidates.into_iter().find(|c| !advertised.contains(c));
        let Some(_kind) = unsupported else {
            return Outcome::Skip("list advertises every candidate condition — nothing to exceed".into());
        };

        // Put a bead, then filter with the unadvertised `Contains` condition (an over-limit request).
        let rid = ctx.rid("ol");
        tri!(need(s.put(rid.clone(), ctx.body("issue", json!({"tags": ["x"]}), json!({}))).await, "put"));
        let filter = ListFilter(vec![ListCondition::Contains {
            field: FieldPath(vec!["properties".into(), "tags".into()]),
            value: RawJson(Bytes::from(serde_json::to_vec(&json!("x")).unwrap())),
        }]);

        match s.list(&filter, Page::default()).await {
            // The limits-exceeded path (its own code; today the Unprocessable stand-in).
            Err(ref e) if is_limits_exceeded(e) => Outcome::Pass,
            // Absent is WRONG here: list IS advertised; over-limit must not degrade to not_implemented.
            Ok(br) if br.not_implemented => {
                Outcome::Fail("over-limit list answered not_implemented (absent); Donna's ruling needs a distinct limits-exceeded code".into())
            }
            // A scope may support more than it advertises — honouring it is acceptable.
            Ok(_) => Outcome::Pass,
            Err(e) => Outcome::Fail(format!("over-limit list rejected as {e:?}, expected the limits-exceeded code (or Unprocessable stand-in)")),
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
            id: "errors/delete-if-rev-mismatch",
            requires: Requirements::new(&[Delete, Put, Get]).versioned().delete_if_match(),
            run: delete_if_rev_mismatch,
        },
        Case {
            id: "errors/erased-on-versioned-delete",
            requires: Requirements::new(&[Delete, Put, Get]).versioned(),
            run: erased_on_versioned_delete,
        },
        Case {
            id: "errors/notfound-on-unversioned-delete",
            requires: Requirements::new(&[Delete, Put, Get]).unversioned(),
            run: notfound_on_unversioned_delete,
        },
        Case {
            id: "errors/list-over-limit-condition",
            requires: Requirements::new(&[List, Put]),
            run: list_over_limit_condition,
        },
    ]
}
