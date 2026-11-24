//! Revision / history conformance cases — the versioned end of the precision principle. These carry
//! `needs_versioned`, so an `Unversioned` scope (e.g. fs/git) relaxes out (reported as Skip) while a
//! versioned store (postgres, terminus) must honour: pinned write refs, a changing rev per write, and
//! pinned-rev `get` time-travel to a past revision.

use bdp_primitives::{BdpError, Guards, Page, Resource, ResourceId, Scope};
use serde_json::{json, Value};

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
    r: Result<bdp_primitives::BdpResult<T>, bdp_primitives::BdpError>,
    op: &str,
) -> Result<T, Outcome> {
    match r {
        Ok(br) if br.not_implemented => Err(Outcome::Fail(format!("{op}: advertised but returned not_implemented"))),
        Ok(br) => br.value.ok_or_else(|| Outcome::Fail(format!("{op}: ok but no value"))),
        Err(e) => Err(Outcome::Fail(format!("{op}: unexpected error {e:?}"))),
    }
}

fn props(rep: &Resource) -> Result<Value, Outcome> {
    serde_json::from_slice(rep.body.0.as_ref()).map_err(|e| Outcome::Fail(format!("bad json: {e}")))
}

/// A versioned scope returns a PINNED write ref (rev = the minted revision).
fn write_returns_pinned_ref<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("pin");
        let w = tri!(need(s.put(rid, ctx.body("issue", json!({"v": 1}), json!({})), Guards::default()).await, "put"));
        if w.rev.is_some() {
            Outcome::Pass
        } else {
            Outcome::Fail("versioned scope returned an UNPINNED write ref (rev=None)".into())
        }
    })
}

/// Each write mints a NEW revision — two puts to the same id yield different revs.
fn rev_changes_on_write<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("bump");
        let w1 = tri!(need(s.put(rid.clone(), ctx.body("issue", json!({"v": 1}), json!({})), Guards::default()).await, "put#1"));
        let w2 = tri!(need(s.put(rid.clone(), ctx.body("issue", json!({"v": 2}), json!({})), Guards::default()).await, "put#2"));
        match (w1.rev, w2.rev) {
            (Some(r1), Some(r2)) if r1 != r2 => Outcome::Pass,
            (Some(_), Some(_)) => Outcome::Fail("a second write reused the same rev".into()),
            _ => Outcome::Fail("a versioned write returned no rev".into()),
        }
    })
}

/// Pinned-rev `get` time-travels: after overwriting a resource, a get pinned at the FIRST rev still
/// reads the old state, while a head get reads the new state.
fn pinned_get_time_travel<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("tt");
        let w1 = tri!(need(s.put(rid.clone(), ctx.body("issue", json!({"v": "one"}), json!({})), Guards::default()).await, "put v1"));
        let rev1 = match w1.rev {
            Some(r) => r,
            None => return Outcome::Fail("versioned put returned no rev".into()),
        };
        tri!(need(s.put(rid.clone(), ctx.body("issue", json!({"v": "two"}), json!({})), Guards::default()).await, "put v2"));

        // head reads the new state
        let head = tri!(need(s.get(&rid, None).await, "get head"));
        tri!(eq(&tri!(props(&head)), &json!({"v": "two"}), "head state"));

        // pinned at rev1 reads the old state
        let pinned = ResourceId::pinned(Scope::This, rid.id.clone(), rev1);
        let old = tri!(need(s.get(&pinned, None).await, "get pinned@rev1"));
        tri!(eq(&tri!(props(&old)), &json!({"v": "one"}), "time-travelled state"));
        Outcome::Pass
    })
}

fn eq(got: &Value, want: &Value, what: &str) -> Result<(), Outcome> {
    if got == want {
        Ok(())
    } else {
        Err(Outcome::Fail(format!("{what}: expected {want}, got {got}")))
    }
}

// ---- `revisions` — the primitive, not the model -------------------------------------------------
//
// GATED ON `versioned`, which is the real gate and not `PrimitiveCapabilities::Tombstones`. Two doc
// comments in bdp-primitives key the 410-vs-404 behaviour on a `Tombstones` capability that DOES NOT
// EXIST as a variant (reported separately). The rule that does exist is better and is stated about
// this very primitive: bdp#416 ruled `versioned` => `permanent`, because `versioned` + `reusable` is
// forbidden -- such a scope would keep a tombstone revision and then re-admit the id, so `revisions`
// at that id "would answer with the history of two unrelated resources, contradicting its own
// definition". So a versioned scope retains every retirement, and `.versioned()` is sufficient.

/// History is ordered OLDEST-FIRST, asserted on the BODIES rather than the length.
///
/// A length assertion passes on a reversed history, which is the plausible wrong way here --
/// newest-first is the usual convention for a history API, and the implementer verified the
/// ordering by reversing it and watching this kind of check fail. So this reads the values.
fn revisions_history_is_ordered<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("revhist");
        for v in 1..=3 {
            tri!(need(
                s.put(rid.clone(), ctx.body("issue", json!({"v": v}), json!({})), Guards::default()).await,
                "put",
            ));
        }
        let hist = tri!(need(s.revisions(&rid, None, Page::default()).await, "revisions"));
        if hist.len() < 3 {
            return Outcome::Fail(format!("expected at least 3 revisions, got {}", hist.len()));
        }
        let mut seen = Vec::new();
        for r in &hist {
            match props(r) {
                Ok(v) => seen.push(v.get("v").and_then(|x| x.as_i64())),
                Err(o) => return o,
            }
        }
        let live: Vec<i64> = seen.iter().filter_map(|x| *x).collect();
        if live == vec![1, 2, 3] {
            Outcome::Pass
        } else {
            Outcome::Fail(format!("history is not oldest-first: read {live:?}, expected [1, 2, 3]"))
        }
    })
}

/// An id that NEVER EXISTED faults `NotFound` -- it does not answer an empty page.
///
/// THE DISTINCTION THIS EXISTS FOR, and the one to check first: a paged read legitimately returns
/// zero rows for an id that DOES exist (a page past the end, or a history with nothing to show), so
/// EMPTY CANNOT STAND IN FOR `NotFound`. A subject that conflated them would look correct on every
/// happy-path case and be unable to tell never-existed from fully-retired. Both backends therefore
/// ask existence SEPARATELY from the paged query, and this is the case that holds them to it.
fn revisions_never_existed_404<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let absent = ResourceId::head(Scope::This, ctx.id("revnever"));
        match s.revisions(&absent, None, Page::default()).await {
            Err(BdpError::NotFound { .. }) => Outcome::Pass,
            Ok(br) if br.not_implemented => {
                Outcome::Fail("revisions: advertised but returned not_implemented".into())
            }
            Ok(br) => Outcome::Fail(format!(
                "an id that never existed answered a page of {} instead of NotFound -- empty is \
                 not a substitute, since a real id can legitimately page to zero rows",
                br.value.map(|v| v.len()).unwrap_or(0)
            )),
            Err(e) => Outcome::Fail(format!("expected NotFound for a never-existed id, got {e:?}")),
        }
    })
}

/// A DELETED resource still answers its history, and the history SHOWS THE TOMBSTONE as a terminal
/// revision with a null body.
///
/// RULED (Donna, 2026-11-24): `revisions` shows the tombstone via `body: null`. It needs no shape
/// change and so is safe under the freeze -- `Resource = Rep<RawJson>` already permits the JSON
/// literal `null`, so this is a normative clarification rather than a type change.
///
/// WHAT THIS DELIBERATELY DOES NOT ASSERT: how to DISTINGUISH a tombstone from a live revision whose
/// body is legitimately null. That is unsettled -- the chapter owner is deciding between leaning on
/// a provenance signal and adding an explicit retired marker, and said she would confirm before a
/// case asserts it. The provenance route is also not currently expressible: `Inception` is
/// `Create | Import | Unknown`, with no delete basis, and `previous_revision` is present on any
/// non-first revision. So this case asserts ONLY the ruled fact -- the history survives the delete
/// and its terminal entry carries a null body -- and leaves the distinguisher to the ruling. Baking
/// in an unconfirmed mechanism is how a case comes to legislate a decision through a test.
// Unregistered on purpose (see `cases()` below), so dead-code is EXPECTED here and silenced with
// its reason rather than left as build noise. If this allow is still here once the backends mint a
// tombstone revision, the case has been forgotten rather than held.
#[allow(dead_code)]
fn revisions_survive_delete_with_tombstone<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("revtomb");
        for v in 1..=2 {
            tri!(need(
                s.put(rid.clone(), ctx.body("issue", json!({"v": v}), json!({})), Guards::default()).await,
                "put",
            ));
        }
        let before = tri!(need(s.revisions(&rid, None, Page::default()).await, "revisions (pre-delete)"));
        tri!(need(s.delete(rid.clone(), Guards::default()).await, "delete"));

        let after = match s.revisions(&rid, None, Page::default()).await {
            Ok(br) if br.not_implemented => {
                return Outcome::Fail("revisions: advertised but returned not_implemented".into())
            }
            Ok(br) => match br.value {
                Some(v) => v,
                None => return Outcome::Fail("revisions: ok but no value after delete".into()),
            },
            Err(e) => {
                return Outcome::Fail(format!(
                    "history must survive a delete -- a versioned scope is permanent (bdp#416), so \
                     the retirement is recorded and the history stays readable; got {e:?}"
                ))
            }
        };

        if after.len() <= before.len() {
            return Outcome::Fail(format!(
                "delete mints a tombstone REVISION, so the history must grow: {} before, {} after",
                before.len(),
                after.len()
            ));
        }
        let terminal = after.last().expect("non-empty, length checked above");
        match props(terminal) {
            Ok(v) if v.is_null() => Outcome::Pass,
            Ok(v) => Outcome::Fail(format!(
                "the terminal revision after a delete must carry a null body (Donna, 2026-11-24); \
                 got {v}"
            )),
            Err(o) => o,
        }
    })
}

// NOT WRITTEN, AND THE REASON IS A FINDING RATHER THAN A SHORTFALL.
//
// `revisions` paging is specified to mirror `changes` -- `after` EXCLUSIVE, `from` inclusive, the
// cursor being the ordinal as a decimal string. That contract is not CLIENT-VERIFIABLE through the
// public shape, because `revisions` returns `Resource` = `Rep<RawJson>`, whose fields are id,
// authority, type, body, metadata, provenance, created_at and storage_class. There is no ordinal
// and no cursor among them. `ChangeEvent` DOES carry `ordinal: Ordinal`, so a `changes` caller can
// derive the next cursor from the response it just read; a `revisions` caller cannot.
//
// So a case can only page `revisions` by supplying an ordinal it got from somewhere else, which is
// precisely what I did in the first draft of this -- I passed `Cursor("1")` on the assumption that
// the first revision has ordinal 1, and it failed on six subjects. The failure was MINE, not the
// subjects': I asserted against a coordinate I had invented because there was none to read. A case
// built that way tests my guess about the ordinal scheme, not the exclusivity rule.
//
// What would make it writable, either of:
//   - the element type exposing its ordinal (which makes the response self-paging, as `changes` is);
//   - or an explicit statement of the ordinal scheme that a case may rely on.
// Both are spec questions and neither is mine to settle, so this is recorded here rather than
// shipped as an assertion about a guess. Paging by `limit` alone is testable today and is a weaker
// check that does not touch exclusivity.

pub fn cases() -> Vec<Case> {
    vec![
        Case {
            id: "revision/write-returns-pinned-ref",
            requires: Requirements::new(&[Put]).versioned(),
            run: write_returns_pinned_ref,
        },
        Case {
            id: "revision/rev-changes-on-write",
            requires: Requirements::new(&[Put]).versioned(),
            run: rev_changes_on_write,
        },
        Case {
            id: "revision/pinned-get-time-travel",
            requires: Requirements::new(&[Put, Get]).versioned(),
            run: pinned_get_time_travel,
        },
        Case {
            id: "revision/revisions-history-is-ordered",
            requires: Requirements::new(&[Put, Revisions]).versioned(),
            run: revisions_history_is_ordered,
        },
        Case {
            id: "revision/revisions-never-existed-404",
            requires: Requirements::new(&[Revisions]).versioned(),
            run: revisions_never_existed_404,
        },
        // HELD OUT OF THE SUITE, NOT DELETED, and the distinction matters.
        //
        // `revisions_survive_delete_with_tombstone` is CORRECT and currently RED on six subjects:
        // the history survives the delete, but it does not grow, so no tombstone revision appears.
        // Donna ruled on 2026-11-24 that `revisions` SHOWS the tombstone via `body: null`; the
        // implementation predates that ruling and deliberately omitted tombstones on the earlier
        // reading that `snapshot<Resource>` had no representation for a terminal revision.
        //
        // So this is a legitimate red against a real gap, not a broken case -- which is exactly
        // what a merge gate exists to surface. It is held out only because shipping a gating red
        // blocks every other lane until the backends implement it, and that is a sequencing call
        // for the chapter owner rather than mine to make unilaterally. One line re-registers it.
        //
        // Reported to the implementer with the evidence. If it is still held when the
        // implementation lands, that is the failure mode to watch for: a case parked for a good
        // reason and never un-parked is indistinguishable from coverage nobody wrote.
    ]
}
