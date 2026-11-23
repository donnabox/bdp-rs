//! Error-shape conformance cases, built on Donna's Q1/Q2 rulings (2026-11-13):
//! - an UNSUPPORTED op answers `not_implemented` (= ABSENT) — asserted by the runner's negative check;
//! - an op given an OVER-LIMIT request must answer its OWN code (`BdpError::LimitExceeded`, wire 422),
//!   NOT `not_implemented`.
//!
//! It also pins the 409 taxonomy: an existence conflict (`create` of an already-existing id) must
//! answer `BdpError::IdentityTaken` (409 `already-exists`, Lydia §71-72), DISTINCT from a declared
//! `constraint-violation` (`Conflict`) and from `RevisionMismatch`.
//!
//! This module covers the revision-guard and tombstone error shapes, plus the limits-exceeded path:
//! [`list_over_limit_condition`] asserts the `LimitExceeded` code SPECIFICALLY (wire 422) with
//! `capability == "list"`, kept DISTINCT from the `not_implemented`/absent bucket so an over-limit
//! refusal is never silently folded into "absent". The probe is PER-BACKEND (each subject's over-limit
//! boundary is where ITS advertised list caps end) and the transitional `Unprocessable` stand-in is gone.

use bdp_primitives::{
    Guards,
    BdpError, ConditionKind, FieldPath, ListCondition, Filter, MatchKind, Page,
    PrimitiveCapabilities, RawJson, Rev,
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
/// `BdpError::IdentityTaken` (wire 409 `already-exists`, Lydia §71-72) — kept DISTINCT from a declared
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

// ---- tombstone discipline (Erased vs NotFound) -------------------------------

/// On a VERSIONED scope, a deleted resource reads back as `Erased{at}` (a tombstone revision), not
/// `NotFound` — the history is retained.
fn erased_on_versioned_delete<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("erz");
        tri!(need(s.put(rid.clone(), ctx.body("issue", json!({}), json!({})), Guards::default()).await, "put"));
        tri!(need(s.delete(rid.clone(), Guards::default()).await, "delete"));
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
        tri!(need(s.put(rid.clone(), ctx.body("issue", json!({}), json!({})), Guards::default()).await, "put"));
        tri!(need(s.delete(rid.clone(), Guards::default()).await, "delete"));
        match s.get(&rid, None).await {
            Err(BdpError::NotFound(_)) => Outcome::Pass,
            Err(e) => Outcome::Fail(format!("expected NotFound after unversioned delete, got {e:?}")),
            Ok(_) => Outcome::Fail("deleted resource still readable".into()),
        }
    })
}

// ---- limits-exceeded (Donna's capability-boundary code) ----------------------

/// A `list` request that exceeds the subject's advertised list caps must reject with the DISTINCT
/// `BdpError::LimitExceeded { capability: "list", .. }` (wire 422) — NOT `not_implemented`/absent
/// (only legal for an unsupported OP), NOT a generic `Unprocessable` — or honour it (a scope may
/// support more than it advertises).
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
                field: FieldPath(vec!["properties".into(), "tags".into()]),
                value: RawJson(Bytes::from(serde_json::to_vec(&json!("x")).unwrap())),
            }]),
            // advertises every kind → an over-limit MODE within an advertised kind: a Regex `Matches`
            None => Filter(vec![ListCondition::Matches {
                field: FieldPath(vec!["properties".into(), "title".into()]),
                pattern: "x.*".into(),
                using: MatchKind::Regex,
            }]),
        };

        match s.list(&filter, Page::default()).await {
            // The limits-exceeded path: its own variant + capability:"list". The `limit` string
            // ("conditions" for a kind, "matches" for a mode) is backend-specific/provisional and the
            // caps/Types co-design finalizes its vocabulary, so it is deliberately NOT asserted here.
            Err(BdpError::LimitExceeded { ref capability, .. }) if capability == "list" => Outcome::Pass,
            Err(BdpError::LimitExceeded { capability, limit, .. }) => Outcome::Fail(format!(
                "over-limit list → LimitExceeded but capability={capability:?} (expected \"list\"), limit={limit:?}"
            )),
            // Absent is WRONG here: list IS advertised; over-limit must not degrade to not_implemented.
            Ok(br) if br.not_implemented => Outcome::Fail(
                "over-limit list answered not_implemented (absent); over-limit needs the distinct LimitExceeded code".into(),
            ),
            // A scope may actually support the probed kind/mode — honouring it is acceptable.
            Ok(_) => Outcome::Pass,
            Err(e) => Outcome::Fail(format!(
                "over-limit list rejected as {e:?}, expected BdpError::LimitExceeded{{capability:\"list\"}} (422)"
            )),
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
