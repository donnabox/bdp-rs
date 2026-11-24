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

        // WAIVED AGAINST donnabox/bdp-rs#3, which is the third register: a skipped case carrying a
        // tracking id, sitting on the ledger as KNOWN-UNCOVERED. Chosen (Lydia, 2026-11-24) over
        // both a hard red and a silent hold, and it is strictly better than either:
        //
        //   VISIBLE      -- a `waived:` row in every run, counted in its own register, rather than
        //                   a comment a reader has to go and find;
        //   NON-BLOCKING -- it does not stall every other lane on a gap the backends have not had a
        //                   chance to close;
        //   TRIGGERED    -- and this is the part a held case lacks. The waiver is a claim that the
        //                   gap EXISTS. When it closes, the claim is false, so the case FAILS and
        //                   says so. Nobody has to remember to un-park it; the transition announces
        //                   itself.
        //
        // That is the answer to "a record is not a trigger". A hold recorded in prose decays into
        // coverage nobody wrote; a waiver that outlives its gap fails loudly on the next run.
        if after.len() <= before.len() {
            return Outcome::Skip(format!(
                "waived: donnabox/bdp-rs#3 -- delete mints no tombstone revision yet ({} before, \
                 {} after), so the ruled `body: null` terminal entry (Donna, 2026-11-24) cannot be \
                 asserted. Known-uncovered, not unnoticed.",
                before.len(),
                after.len()
            ));
        }

        // PAST THIS POINT THE WAIVER IS STALE, and both arms below fail on purpose. The gap it
        // claims has closed, so the claim is no longer true and the waiver must come off -- a
        // waiver left standing over a closed gap understates coverage exactly as a missing one
        // overstates it. The two messages distinguish WHICH thing happened, because "the
        // implementation landed" and "the implementation landed wrong" need different fixes.
        let terminal = after.last().expect("non-empty, length checked above");
        match props(terminal) {
            Ok(v) if v.is_null() => Outcome::Fail(
                "WAIVER STALE (donnabox/bdp-rs#3): a delete now mints a tombstone revision and it \
                 carries the ruled null body. The gap is closed, so the waiver is a false claim of \
                 known-uncovered -- remove it and let this case run live. Nothing is wrong with the \
                 implementation; this failure is the waiver expiring, which is what it is for."
                    .into(),
            ),
            Ok(v) => Outcome::Fail(format!(
                "a delete now mints a tombstone revision, so donnabox/bdp-rs#3's gap has closed -- \
                 but its body is {v}, not null, and the ruling (Donna, 2026-11-24) is `body: null`. \
                 So EITHER the implementation is wrong OR the ruling moved; the waiver must not \
                 hide the difference. Resolve it before removing the waiver."
            )),
            Err(o) => o,
        }
    })
}

/// Paging RESUMES FROM THE ENVELOPE CURSOR, which is how a SNAPSHOT pages.
///
/// THIS CASE REPLACES A WRONG ONE OF MINE, and the correction is the interesting part. I first wrote
/// it as "`after` is EXCLUSIVE, mirroring `changes`" and fed it `Cursor("1")`, guessing that the
/// first revision has ordinal 1. It failed on six subjects, and the failure was mine: `Resource`
/// carries no ordinal, so I had asserted against a coordinate I invented because there was none to
/// read. I reported that as a gap -- the paging contract not being client-verifiable.
///
/// It was not a gap. Donna ruled `revisions` is SNAPSHOT-style, and a snapshot resumes at the PAGE
/// BOUNDARY via `BdpResult.protocol.cursor`, not mid-stream via a per-element ordinal. `changes` is
/// a source and does carry one; `revisions` is not and correctly does not. So the element having no
/// ordinal is the design, the "mirrors `changes`" constraint I was handed was the stale part, and I
/// had been testing a source-style contract against a snapshot primitive.
///
/// Which is why this reads the cursor out of the response it just received rather than constructing
/// one: a resumption point the server HANDED BACK cannot be a guess about its numbering.
fn revisions_resumes_from_envelope_cursor<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("revcur");
        for v in 1..=3 {
            tri!(need(
                s.put(rid.clone(), ctx.body("issue", json!({"v": v}), json!({})), Guards::default()).await,
                "put",
            ));
        }
        let first_page = match s.revisions(&rid, None, Page { after: None, from: None, limit: Some(1) }).await {
            Ok(br) if br.not_implemented => {
                return Outcome::Fail("revisions: advertised but returned not_implemented".into())
            }
            Ok(br) => br,
            Err(e) => return Outcome::Fail(format!("revisions: unexpected error {e:?}")),
        };
        let head = match &first_page.value {
            Some(v) if !v.is_empty() => v.clone(),
            _ => return Outcome::Fail("a limit-1 page of a 3-revision history returned nothing".into()),
        };
        let cursor = match first_page.protocol.cursor.clone() {
            Some(c) => c,
            // NOT A FAILURE OF PAGING but of its ADVERTISEMENT: a snapshot that pages must hand back
            // the point to resume from, and a client has nowhere else to get one. Reported as a skip
            // rather than a pass so it cannot read as the contract being satisfied.
            //
            // WAIVED AGAINST AN ISSUE RATHER THAN HELD, and my own tripwire is why. I first wrote
            // this as `held:`, which the composition classifier does not know -- so it landed in
            // `unclassified`, the totality assertion failed the run, and the suite refused to count
            // a state nobody had declared. Exactly right: a `held:` register would have
            // reintroduced the untriggered state the waiver register exists to replace. A gap worth
            // recording is worth tracking, so it got an issue.
            None => {
                return Outcome::Skip(
                    "waived: donnabox/bdp-rs#4 -- a limit-1 page carried no `protocol.cursor`, so \
                     there is no resumption point to feed back. A snapshot pages at the envelope \
                     (Donna, 2026-11-24), so this is the mechanism being unimplemented rather than \
                     the case being unwritable, and a client cannot derive one because `Resource` \
                     carries no ordinal BY DESIGN. Known-uncovered, not unnoticed."
                        .into(),
                )
            }
        };
        let first_v = match props(&head[0]) {
            Ok(v) => v.get("v").and_then(|x| x.as_i64()),
            Err(o) => return o,
        };
        let next = tri!(need(
            s.revisions(&rid, None, Page { after: Some(cursor), from: None, limit: None }).await,
            "revisions (resumed)",
        ));
        for r in &next {
            let v = match props(r) {
                Ok(v) => v.get("v").and_then(|x| x.as_i64()),
                Err(o) => return o,
            };
            if v.is_some() && v == first_v {
                return Outcome::Fail(format!(
                    "resuming from the cursor the server returned re-delivered the revision the \
                     first page already carried (v={v:?}). A page boundary must not overlap, or a \
                     client paging a snapshot sees the same revision twice."
                ));
            }
        }
        if next.is_empty() {
            return Outcome::Fail(
                "resuming from the first page's cursor returned nothing, but a 3-revision history \
                 has more after a limit-1 page"
                    .into(),
            );
        }
        Outcome::Pass
    })
}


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
        Case {
            id: "revision/revisions-resumes-from-envelope-cursor",
            requires: Requirements::new(&[Put, Revisions]).versioned(),
            run: revisions_resumes_from_envelope_cursor,
        },
        Case {
            id: "revision/revisions-survive-delete-with-tombstone",
            requires: Requirements::new(&[Put, Delete, Revisions]).versioned(),
            run: revisions_survive_delete_with_tombstone,
        },
    ]
}
