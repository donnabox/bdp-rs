//! Revision / history conformance cases — the versioned end of the precision principle. These carry
//! `needs_versioned`, so an `Unversioned` scope (e.g. fs/git) relaxes out (reported as Skip) while a
//! versioned store (postgres, terminus) must honour: pinned write refs, a changing rev per write, and
//! pinned-rev `get` time-travel to a past revision.

use bdp_primitives::{
    BdpError, Guards, Page, PrimitiveCapabilities, RawJson, Resource, ResourceId, RevisionModel,
    Scope, Selector,
};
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
            // #4 CLOSED at 8a1f278: both backends now return `protocol.cursor` (last emitted
            // ordinal as a decimal string, the convention `changes` already used) and `head`. The
            // waiver that stood here is removed because the gap it claimed no longer exists -- a
            // waiver outliving its gap understates coverage exactly as a missing one overstates it.
            //
            // AND ITS EXPIRY WAS SILENT, WHICH WAS A DEFECT IN MY OWN DESIGN. The #3 waiver FAILS
            // when its gap closes; this one was an inline arm that simply stopped being taken, so
            // the case went live and passed and the suite stayed green. Had nobody been watching,
            // a dead arm would have gone on claiming known-uncovered and the issue would have
            // stayed open forever. The per-case discipline is evidently not something I can rely on
            // from myself, so the fix is structural rather than a resolution to be careful:
            // `EXPECTED_WAIVERS` in tests/conformance.rs now asserts the OBSERVED waiver set
            // against the DECLARED one, in both directions, so a waiver that stops firing fails
            // loudly however the case was written.
            None => {
                return Outcome::Fail(
                    "`protocol.cursor` is absent on a limit-1 page. donnabox/bdp-rs#4 closed this \
                     at 8a1f278, so this is a REGRESSION rather than the known gap: a snapshot \
                     pages at the envelope (Donna, 2026-11-24) and a client cannot derive a cursor \
                     from the elements, which carry no ordinal by design."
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


/// An UNVERSIONED scope must not advertise `Revisions` — the advertisement has to agree with the
/// scope-wide trait.
///
/// THE CONSTRAINT NO TYPE CAN HOLD, which is why it is a case. rc1 says `revisions` is "offered only
/// by a `versioned` scope", and that spans a PER-PRIMITIVE capability (`PrimitiveCapabilities`) and
/// a SCOPE-WIDE trait (`ScopeCapabilities::revision_model`) — two different records, so neither
/// crate's types can express the pairing and no compiler can check it. The implementer recorded it
/// at the type as a note for whoever advertises; this is the check that note asks for.
///
/// ONE DIRECTION ONLY, deliberately. Unversioned ⇒ not advertised is normative. The converse is
/// NOT: the primitive set is à la carte, so a versioned scope may legitimately decline `revisions`,
/// and asserting the converse would make an optional capability mandatory.
///
/// UNGATED, so it runs on every subject including the ones that offer nothing — a declaration check
/// needs no capability, and gating it on `Revisions` would skip exactly the subjects it exists to
/// check.
fn revisions_advertisement_agrees_with_revision_model<'a>(
    s: &'a dyn Subject,
    _ctx: &'a Ctx,
) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let advertised = s
            .capabilities()
            .iter()
            .any(|c| matches!(c, PrimitiveCapabilities::Revisions(_)));
        match s.scope_capabilities().revision_model {
            RevisionModel::Unversioned if advertised => Outcome::Fail(
                "an UNVERSIONED scope advertises `Revisions`, but it has no revision identity to \
                 enumerate — rc1 offers this primitive only on a `versioned` scope. The two records \
                 disagree: `ScopeCapabilities::revision_model` says unversioned while \
                 `PrimitiveCapabilities` offers the history."
                    .into(),
            ),
            _ => Outcome::Pass,
        }
    })
}

/// `select` on `revisions` is REFUSED, not honoured and not ignored.
///
/// `RevisionsCaps` is empty — presence is the whole advertisement — so no scope advertises a
/// selector for it, and a request carrying one exceeds a static bound. That is `LimitExceeded`
/// (422), the hard refusal, and specifically NOT the soft backpressure path.
///
/// ASSERTS THE VARIANT AND THE `capability`, AND IS DELIBERATELY LENIENT ON `limit`. The convention
/// elsewhere is `capability` = the operation and `limit` = the feature, so `limit` would read
/// something like "selector" — but I have not been told that string, and pinning a value I inferred
/// from a sibling is how the first draft of the paging case went wrong. The part that matters is
/// that the refusal names THIS primitive rather than arriving as a generic rejection.
fn revisions_select_is_refused<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("revsel");
        tri!(need(
            s.put(rid.clone(), ctx.body("issue", json!({"v": 1}), json!({})), Guards::default()).await,
            "put",
        ));
        let sel = Selector(RawJson(bytes::Bytes::from_static(br#"["/body"]"#)));
        match s.revisions(&rid, Some(&sel), Page::default()).await {
            Err(BdpError::LimitExceeded { capability, .. }) if capability.contains("revision") => {
                Outcome::Pass
            }
            Err(BdpError::LimitExceeded { capability, limit, .. }) => Outcome::Fail(format!(
                "a selector on `revisions` was refused LimitExceeded, correctly, but named \
                 capability={capability:?} limit={limit:?} — the refusal should name `revisions`, \
                 or a client cannot tell which request it must shrink"
            )),
            Ok(br) if br.not_implemented => {
                Outcome::Fail("revisions: advertised but returned not_implemented".into())
            }
            // WAIVED PER SUBJECT against donnabox/bdp-rs#5, which is where the waiver register
            // pays off in a way a case-level hold could not: this fails on exactly two of the nine
            // subjects (`inmem · direct` and `postgres · direct`) and passes on the rest, so the
            // waiver fires where the gap IS and the four conformant subjects keep asserting.
            //
            // The gap: the refusal lives only in `bdp-protocol/src/server.rs`, while both stores
            // take `_selector` — a deliberate silent ignore — so a caller driving a backend
            // in-process gets no refusal. `Subject` is a blanket impl over `BdpScope` precisely so
            // that is a supported way to use it, which makes the guarantee transport-dependent.
            //
            // Only the grid could see this: a direct-only suite would have caught it, a
            // protocol-only suite would have reported conformance. It took one store behind two
            // transports.
            // #5 CLOSED at e72e457: both stores refuse at the trait now, so an acceptance here is
            // a REGRESSION rather than the known gap. `RevisionsCaps {}` is empty, so no scope can
            // advertise a selector, and `Subject` being a blanket impl over `BdpScope` is exactly
            // why the refusal has to live at the trait -- in-process driving is a supported path,
            // not a test fixture, so a wire-only refusal leaves the guarantee transport-dependent.
            Ok(_) => Outcome::Fail(
                "a selector on `revisions` was ACCEPTED. `RevisionsCaps` is empty, so no scope \
                 advertises one, and accepting it silently is worse than refusing or honouring: the \
                 caller cannot tell a projection it asked for from one it did not get."
                    .into(),
            ),
            Err(e) => Outcome::Fail(format!(
                "a selector on `revisions` must be refused LimitExceeded (422, the hard bound), not \
                 {e:?}"
            )),
        }
    })
}

/// `head` TERMINATES a paging walk, and the pages reconstruct the history exactly.
///
/// This is the property that makes the cursor usable rather than merely present: `head` is true only
/// on the final page, so a `while !head` loop ends. Without it a client either loops forever or
/// guesses when to stop, and #4 showed that a paging test which never walks the pages passes while
/// the mechanism is entirely absent.
///
/// BOUNDED ON PURPOSE. The loop has a hard cap well above the 3 revisions it writes, so a subject
/// that never sets `head` fails with a diagnostic instead of hanging the suite — a non-terminating
/// test reports nothing at all, which is worse than a red.
fn revisions_head_terminates_paging<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("revhead");
        for v in 1..=3 {
            tri!(need(
                s.put(rid.clone(), ctx.body("issue", json!({"v": v}), json!({})), Guards::default()).await,
                "put",
            ));
        }
        let mut seen: Vec<i64> = Vec::new();
        let mut after = None;
        for step in 0..12 {
            let page = match s.revisions(&rid, None, Page { after, from: None, limit: Some(1) }).await {
                Ok(br) if br.not_implemented => {
                    return Outcome::Fail("revisions: advertised but returned not_implemented".into())
                }
                Ok(br) => br,
                Err(e) => return Outcome::Fail(format!("revisions page {step}: {e:?}")),
            };
            for r in page.value.iter().flatten() {
                match props(r) {
                    Ok(v) => {
                        if let Some(n) = v.get("v").and_then(|x| x.as_i64()) {
                            seen.push(n);
                        }
                    }
                    Err(o) => return o,
                }
            }
            if page.protocol.head == Some(true) {
                if seen == vec![1, 2, 3] {
                    return Outcome::Pass;
                }
                return Outcome::Fail(format!(
                    "the walk terminated on `head` but the pages do not reconstruct the history: \
                     read {seen:?}, expected [1, 2, 3]. A boundary that drops or repeats a revision \
                     is worse than one that never ends, because it looks like it worked."
                ));
            }
            match page.protocol.cursor {
                Some(c) => after = Some(c),
                None => {
                    return Outcome::Fail(
                        "a non-final page carried no cursor, so the walk cannot continue — `head` \
                         was not true and there is nothing to resume from"
                            .into(),
                    )
                }
            }
        }
        Outcome::Fail(format!(
            "paging a 3-revision history did not terminate in 12 steps — `head` is never true, so a \
             `while !head` client loops forever. Read {seen:?}."
        ))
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
            id: "revision/revisions-advertisement-agrees-with-revision-model",
            requires: Requirements::new(&[]),
            run: revisions_advertisement_agrees_with_revision_model,
        },
        Case {
            id: "revision/revisions-select-is-refused",
            requires: Requirements::new(&[Put, Revisions]).versioned(),
            run: revisions_select_is_refused,
        },
        Case {
            id: "revision/revisions-head-terminates-paging",
            requires: Requirements::new(&[Put, Revisions]).versioned(),
            run: revisions_head_terminates_paging,
        },
        Case {
            id: "revision/revisions-survive-delete-with-tombstone",
            requires: Requirements::new(&[Put, Delete, Revisions]).versioned(),
            run: revisions_survive_delete_with_tombstone,
        },
    ]
}
