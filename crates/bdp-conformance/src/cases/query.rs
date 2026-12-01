//! Query-family conformance cases: list (filter + paging), changes (changefeed), resolve.
//!
//! These run against a SHARED live store (one backend per column, many cases), so each case tags its
//! beads with a unique `marker` property (from a fresh id) and filters on it — isolating its own data
//! from every other case's without needing a private scope.

use bdp_primitives::{
    BdpError, Guards, StorageClass,
    ChangeOp, CompareOp, FieldPath, Id, ListCondition, Filter, Page, PrimitiveCapabilities, RawJson,
    Ordinal, ResolvedResource, Resource, ResourceId, Scope, Selector, CHANGEFEED_ID,
};
use bytes::Bytes;
use serde_json::{json, Value};

use crate::caps::{CapKind::*, CapSet, Requirements};
use crate::case::{Case, Ctx, Outcome};
use crate::subject::Subject;
use crate::BoxFut;

// ---- shared helpers ----------------------------------------------------------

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
        Ok(br) if br.not_implemented => {
            Err(Outcome::Fail(format!("{op}: advertised but returned not_implemented")))
        }
        Ok(br) => br.value.ok_or_else(|| Outcome::Fail(format!("{op}: ok but no value"))),
        Err(e) => Err(Outcome::Fail(format!("{op}: unexpected error {e:?}"))),
    }
}

fn fp(parts: &[&str]) -> FieldPath {
    FieldPath(parts.iter().map(|s| s.to_string()).collect())
}

fn raw(v: Value) -> RawJson {
    RawJson(Bytes::from(serde_json::to_vec(&v).unwrap()))
}

/// A body carrying a unique `marker` (for filter isolation) plus the given extra properties.
fn marked(ctx: &Ctx, marker: &str, mut props: Value) -> bdp_primitives::CreateBody {
    props.as_object_mut().unwrap().insert("marker".into(), json!(marker));
    ctx.body("issue", props, json!({}))
}

// ---- list --------------------------------------------------------------------

/// `list` returns REPRESENTATIONS, not refs — bdp#487's `ResourcePage`.
///
/// WHY THIS CASE EXISTS AT ALL, when every other list case here already reads `r.id.id`: the
/// suite could not tell the two shapes apart. Each case projected the ids out of whatever it got
/// and compared those, so a subject returning a page of bare refs and one returning a page of full
/// representations produced IDENTICAL verdicts on all of them. The generated OpenAPI could not tell
/// them apart either — before #487 the read responses were `{"description": "success"}` with no
/// schema — which is exactly how this binding served refs and stayed green for weeks.
///
/// So this asserts the members a ref CANNOT carry: `type` and `body`. The expectation comes from
/// what this case itself wrote, not from anything the subject returned, so a subject that is wrong
/// in the same way twice cannot satisfy it by agreeing with itself.
fn list_returns_representations<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let marker = ctx.id("rep").0.to_string();
        let rid = ctx.rid("lrep");
        tri!(need(
            s.put(rid.clone(), marked(ctx, &marker, json!({"n": 7})), Guards::default()).await,
            "put"
        ));

        let filter = Filter(vec![ListCondition::Compare {
            field: fp(&["body", "marker"]),
            op: CompareOp::Eq,
            value: raw(json!(marker)),
        }]);
        let found = tri!(need(s.list(&filter, None, Page::default()).await, "list"));
        let item = match found.iter().find(|r| r.id.id == rid.id) {
            Some(i) => i,
            None => {
                return Outcome::Fail(format!(
                    "list did not return the bead this case just wrote ({:?})",
                    rid.id
                ))
            }
        };

        // 1. `type` — a ref has no type path.
        if &*item.r#type.0 != "issue" {
            return Outcome::Fail(format!(
                "listed item's `type` is {:?}, expected \"issue\" — the kind this case created it \
                 with. A `ResourcePage` item is a `Resource`, and a `Resource` carries its type",
                item.r#type.0
            ));
        }

        // 2. `body` — a ref has no body, and an EMPTY body would pass a mere presence check, so
        //    this reads the marker back out. The marker is this case's own value.
        let body: Value = match serde_json::from_slice(&item.body.0) {
            Ok(v) => v,
            Err(e) => {
                return Outcome::Fail(format!(
                    "listed item's `body` is not JSON ({e}) — `list` returns `ResourcePage`, whose \
                     items are full representations with the body the resource was written with"
                ))
            }
        };
        match body.get("marker").and_then(|m| m.as_str()) {
            Some(m) if m == marker => Outcome::Pass,
            other => Outcome::Fail(format!(
                "listed item's body carries marker {other:?}, expected {marker:?}. The body is \
                 present but not this resource's, so the page is not carrying representations of \
                 what it matched"
            )),
        }
    })
}

/// list returns exactly the ids a filter matches (here, this case's two marked beads).
fn list_returns_matching_ids<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let marker = ctx.id("mk").0.to_string();
        let a = ctx.rid("la");
        let b = ctx.rid("lb");
        tri!(need(s.put(a.clone(), marked(ctx, &marker, json!({"n": 1})), Guards::default()).await, "put a"));
        tri!(need(s.put(b.clone(), marked(ctx, &marker, json!({"n": 2})), Guards::default()).await, "put b"));

        let filter = Filter(vec![ListCondition::Compare {
            field: fp(&["body", "marker"]),
            op: CompareOp::Eq,
            value: raw(json!(marker)),
        }]);
        let found = tri!(need(s.list(&filter, None, Page::default()).await, "list"));
        let mut got: Vec<String> = found.iter().map(|r| r.id.id.0.to_string()).collect();
        got.sort();
        let mut want = vec![a.id.0.to_string(), b.id.0.to_string()];
        want.sort();
        if got == want {
            Outcome::Pass
        } else {
            Outcome::Fail(format!("list by marker returned {got:?}, expected {want:?}"))
        }
    })
}

/// list honours a conjunction of conditions (marker == X AND status == open) → only the open one.
fn list_conjunction_filter<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let marker = ctx.id("mk").0.to_string();
        let open = ctx.rid("open");
        let closed = ctx.rid("closed");
        tri!(need(s.put(open.clone(), marked(ctx, &marker, json!({"status": "open"})), Guards::default()).await, "put open"));
        tri!(need(s.put(closed.clone(), marked(ctx, &marker, json!({"status": "closed"})), Guards::default()).await, "put closed"));

        let filter = Filter(vec![
            ListCondition::Compare { field: fp(&["body", "marker"]), op: CompareOp::Eq, value: raw(json!(marker)) },
            ListCondition::Compare { field: fp(&["body", "status"]), op: CompareOp::Eq, value: raw(json!("open")) },
        ]);
        let found = tri!(need(s.list(&filter, None, Page::default()).await, "list"));
        match found.as_slice() {
            [only] if only.id.id == open.id => Outcome::Pass,
            other => Outcome::Fail(format!("conjunction filter returned {:?}, expected [{:?}]", other, open.id)),
        }
    })
}

/// EVERY ROOT MEMBER IS ADDRESSABLE BY A FILTER — and now there are nine of them.
///
/// Donna ruled the set 2026-11-28 (gastownhall/bdp#468): the filterable roots are EXACTLY the
/// closed `rep<T>` envelope — `id`, `authority`, `type`, `body`, `metadata`, `provenance`,
/// `createdAt`, `storageClass`, `retired`. Before the ruling this case pinned four and explicitly
/// declined to pin the other half, because neither four nor nine was derivable from a tagged
/// normative line. It is derivable now, so the case asserts it.
///
/// THE CASE DRIVES OFF A READ, not off literals. The invariant that matters to a client is: take a
/// value out of a representation you just read, filter on it, get that resource back. Every
/// member's value therefore comes from `get`, and a member the read did not return is SKIPPED
/// rather than guessed — which is also what makes one case work across subjects with different
/// models (an `Unversioned` scope returns no `id.rev`; a scope that mints no tombstones returns no
/// `retired`).
///
/// A literal would pin the author's idea of each shape, and the author's idea of the shape is
/// precisely what was wrong in this lane: `bdp-fs` resolved `["id"]` to a bare id STRING where the
/// wire's `id` is `{scope?, id, rev?}` — the right NAME to the wrong SHAPE, which a four-root case
/// could never see and a literal-valued nine-root case would have hard-coded around.
///
/// WHAT THIS CASE PROVES, AND WHAT IT DOES NOT. It proves that the FILTER path and the READ path
/// render each member IDENTICALLY. It does NOT prove either is correct in absolute terms: two paths
/// that render a member wrongly in the SAME way pass this case, because the expectation is taken
/// from one of the two paths under test. Driving off the read removes the author's idea of the
/// shape from the loop, which was the defect it was built for — it does not remove the subject's.
///
/// That matters most on `createdAt`, where the two paths are genuinely separate code. `bdp-postgres`
/// reads `created_at::text` and normalizes through `rfc3339`, while the filter lowers the same
/// column through `rfc3339_sql`; getting the second to mirror the first is the whole reason that
/// helper exists, and had I instead made BOTH render a space-separated timestamp this case would be
/// green and the wire would be wrong.
///
/// MEASURED, NOT ARGUED: both paths were broken to emit `+00:00` where RFC 3339 wants `Z`, and this
/// grid stayed FULLY GREEN — 549 pass · 0 fail — while every timestamp on the wire was wrong. The
/// blind spot is real and that is its size.
///
/// SO THE CORRECTNESS OF EACH PATH IS ANCHORED ABSOLUTELY, ELSEWHERE, against literals rather than
/// against each other: `rfc3339` by `postgres_timestamps_are_normalized_to_rfc3339`, and
/// `rfc3339_sql` by `rfc3339_sql_matches_rfc3339_on_literals`, which runs the generated SQL against
/// postgres and compares the output to the same literals. Both failed under that break while this
/// case passed, which is what makes them the anchors and this case the corroboration.
///
/// The SQL-side anchor was added for this reason. Before it, only the read side was pinned and the
/// filter was correct only TRANSITIVELY — through a chain resting on one unit test in another
/// crate's test module, where anyone editing it could not see what depended on it. An anchor one
/// crate away is still an anchor, and it is exactly the kind that gets deleted by someone who
/// cannot see the load on it.
fn filter_addresses_named_roots<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let marker = ctx.id("mk").0.to_string();
        let rid = ctx.rid("roots");
        // `ctx.body` names the type "issue" and sets authority to BeadType:issue, so the two
        // non-body roots have known values to match against.
        // Not `marked`, which leaves metadata empty — the `metadata` root needs a value of its own
        // to be addressable at all.
        let body = ctx.body(
            "issue",
            json!({"status": "open", "marker": marker.clone()}),
            json!({"marker": marker.clone()}),
        );
        tri!(need(s.put(rid.clone(), body, Guards::default()).await, "put"));
        let rep = tri!(need(s.get(&rid, None).await, "get"));

        let marker_cond =
            ListCondition::Compare { field: fp(&["body", "marker"]), op: CompareOp::Eq, value: raw(json!(marker)) };

        // Each entry is (label, path, the value THE READ returned). `None` ⇒ the read did not
        // carry that member on this subject, so there is nothing to round-trip and it is skipped.
        let mut probes: Vec<(&str, Vec<&str>, Option<Value>)> = vec![
            ("body", vec!["body", "status"], Some(json!("open"))),
            ("metadata", vec!["metadata", "marker"], Some(json!(marker.clone()))),
            ("type", vec!["type"], Some(json!(rep.r#type.0.to_string()))),
            ("id.id", vec!["id", "id"], Some(json!(rep.id.id.0.to_string()))),
            ("id.rev", vec!["id", "rev"], rep.id.rev.as_ref().map(|r| json!(r.0.to_string()))),
            (
                "authority.id",
                vec!["authority", "id"],
                rep.authority.as_ref().map(|a| json!(a.id.0.to_string())),
            ),
            (
                "createdAt",
                vec!["createdAt"],
                rep.created_at.as_ref().map(|c| json!(c.0.to_string())),
            ),
            (
                "provenance.committedAt",
                vec!["provenance", "committedAt"],
                rep.provenance.as_ref().map(|pr| json!(pr.committed_at.0.to_string())),
            ),
            (
                "storageClass",
                vec!["storageClass"],
                rep.storage_class.map(|sc| json!(match sc {
                    StorageClass::Durable => "durable",
                    StorageClass::Ephemeral => "ephemeral",
                    StorageClass::Intrinsic => "intrinsic",
                })),
            ),
        ];
        probes.retain(|(_, _, v)| v.is_some());

        let mut exercised = 0usize;
        for (label, path, want) in &probes {
            let want = want.clone().unwrap();
            let filter = Filter(vec![
                marker_cond.clone(),
                ListCondition::Compare { field: fp(path), op: CompareOp::Eq, value: raw(want.clone()) },
            ]);
            let found = tri!(need(s.list(&filter, None, Page::default()).await, &format!("list(root {label})")));
            if !found.iter().any(|i| i.id.id == rid.id) {
                return Outcome::Fail(format!(
                    "a filter on the `{label}` root did not reach the resource. #468 makes it \
                     one of the nine addressable roots, and {want} is the value THIS SUBJECT'S OWN \
                     `get` just returned for it — so the filter renders the member differently \
                     from the read, and a client that round-trips its own read matches nothing \
                     (got {found:?})"
                ));
            }
            exercised += 1;
        }

        // `retired` is absent on a live revision rather than `false`, so `missing` is how it is
        // addressed — and a subject that implements it as a plain `false` selects nothing here.
        //
        // THIS ARM IS WEAK ON ITS OWN and says so rather than being trusted: no ordinary body
        // carries a `retired` key, so a subject that resolved the root against the BODY would
        // satisfy this trivially, for everything. The discriminating version — a body that shadows
        // `retired` with `true` on a live resource — lives in `filter_root_set_is_closed`. Kept
        // here because it pins the absent-not-`false` rendering, which is a different defect.
        let live = Filter(vec![
            marker_cond.clone(),
            ListCondition::Missing { field: fp(&["retired"]) },
        ]);
        let found = tri!(need(s.list(&live, None, Page::default()).await, "list(missing retired)"));
        if !found.iter().any(|i| i.id.id == rid.id) {
            return Outcome::Fail(format!(
                "`missing [\"retired\"]` did not reach a LIVE resource. `retired?: bool` is \
                 absent on a live revision, not `false`, so this is how the root is addressed \
                 (got {found:?})"
            ));
        }

        // THE COUNT IS PINNED TO THE SUBJECT'S DECLARED MODEL, not to a floor.
        //
        // It was `< 4` and that was too weak to be worth having: the probe list is built from what
        // the read returned, so a subject whose read goes quiet silently shrinks this case, and a
        // floor of 4 on a NINE-member envelope tolerates losing five of them while still reporting
        // a pass. A floor is exactly the shape that survives the change it exists to report.
        //
        // Measured rather than guessed: inmem and postgres exercise 9, fs exercises 8. That
        // difference is not a quirk, it is fs's DECLARED revision model — `Unversioned`, so its
        // read builds a head id with no `rev` and `["id","rev"]` has nothing to round-trip. The
        // expectation is therefore derived from the declaration: nine members, less `id.rev` when
        // the scope says it is unversioned.
        //
        // Deriving it from the declared model rather than from the read is what makes this an
        // assertion instead of a restatement of whatever came back. It now catches a read that
        // drops a member this case would have probed, AND a subject whose read disagrees with the
        // model it advertises. EQUALITY, not a floor, so a probe list that grows without this
        // expectation growing is also a failure.
        let unversioned = CapSet::from_caps(&s.capabilities(), &s.scope_capabilities()).unversioned();
        let want = if unversioned { 8 } else { 9 };
        if exercised != want {
            return Outcome::Fail(format!(
                "exercised {exercised} of the nine envelope roots, expected {want} for a scope \
                 declaring itself {} (nine members, less `id.rev` when unversioned). Either the \
                 read dropped a member this case would otherwise have probed, or the subject's \
                 read disagrees with its own declared revision model",
                if unversioned { "unversioned" } else { "versioned" }
            ));
        }
        Outcome::Pass
    })
}

/// THE ROOT SET IS CLOSED, AND A FILTER ON `["id"]` NAMES IDENTITY — NEVER A BODY MEMBER.
///
/// The second half of #468, and the half with a victim: *"A first segment that is not one of those
/// fields faults `400` (`invalid-parameter`) — a malformed filter, not an unsatisfied one — and a
/// scope MUST NOT resolve it against the body (so a filter on `["id"]` names the resource's
/// identity, never a body member called `id`)."*
///
/// This lane had BOTH silent alternatives live and measured them, which is what the ruling was made
/// on: two backends fell through to body-relative, so a caller filtering on identity was silently
/// shadowed by payload content; one no-matched. `["nonsense"]` agreed across all three only because
/// no body carried that member — agreement by accident, which is why this case puts an `id` member
/// IN the body and asserts the two outcomes separately:
///   1. `["status"]` (a real BODY member, unrooted) must FAULT, not quietly resolve;
///   2. `["id"]` must not fault AND must not match the body's `id` value.
/// An implementation that only added the five new names to its accept-list passes (1) and fails
/// (2), which is the whole reason they are different assertions.
fn filter_root_set_is_closed<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let marker = ctx.id("mk").0.to_string();
        let rid = ctx.rid("closed");
        let shadow = format!("SHADOW-{marker}");
        // THE BODY SHADOWS FIVE ENVELOPE ROOTS BY NAME. Each value is one a correct scope can never
        // return for that member — a bogus id, a type this resource is not, `retired: true` on a
        // resource that is live, a birth time in 1999, an `ephemeral` class — so every arm below
        // discriminates by its VALUE and not merely by whether something resolved.
        let body = ctx.body(
            "issue",
            json!({
                "status": "open",
                "marker": marker.clone(),
                "id": shadow.clone(),
                "type": "shadow/not-this-type",
                "retired": true,
                "createdAt": "1999-01-01T00:00:00Z",
                "storageClass": "ephemeral",
            }),
            json!({}),
        );
        tri!(need(s.put(rid.clone(), body, Guards::default()).await, "put"));

        let eq = |path: &[&str], v: Value| {
            Filter(vec![ListCondition::Compare { field: fp(path), op: CompareOp::Eq, value: raw(v) }])
        };

        // 1. A non-member first segment faults. `status` is a real member of the body, so a
        //    body-relative fall-through would resolve it and answer about the wrong thing.
        //
        //    THE FAULT'S `param` IS NOT ASSERTED, deliberately. `BdpError::InvalidParameter`
        //    carries a `param`, but `Problem.param` is a wire EXTENSION member still held pending
        //    the 0.2.4 `capability: <op>.<field>` convergence, so it does not survive a protocol
        //    hop: the direct subjects report `param: "where"` while the protocol and mixed subjects
        //    report `param: ""` with the name folded into the detail. Asserting it would fail six
        //    of nine subjects over a wire member nobody has ruled yet. The CODE is the conformance
        //    surface; `param` is a local nicety until 0.2.4 says otherwise.
        for bad in [vec!["status"], vec!["nonsense"], vec!["rev"]] {
            match s.list(&eq(&bad, json!("open")), None, Page::default()).await {
                Err(BdpError::InvalidParameter { .. }) => {}
                other => {
                    return Outcome::Fail(format!(
                        "a filter rooted at {bad:?} must fault 400 `invalid-parameter` (#468: a \
                         malformed filter, not an unsatisfied one). Got {other:?} — a scope that \
                         no-matches here hides a client bug, and one that resolves it against the \
                         body answers about a different member entirely"
                    ))
                }
            }
        }

        // 2. `["id"]` is a VALID root, so it must not fault — and it must name the identity, so it
        //    must not match the body member either. Both halves, separately.
        let got = tri!(need(s.list(&eq(&["id"], json!(shadow.clone())), None, Page::default()).await, "list(id)"));
        if got.iter().any(|i| i.id.id == rid.id) {
            return Outcome::Fail(format!(
                "a filter on `[\"id\"]` matched the BODY member `id` ({shadow:?}). #468: it \
                 names the resource's identity, never a body member called `id` — the body \
                 fall-through is still live and a caller filtering on identity is shadowed by \
                 payload content"
            ));
        }

        // 3. `missing ["retired"]` MUST STILL SELECT THIS LIVE RESOURCE, whose BODY carries
        //    `retired: true`.
        //
        //    This arm exists because the obvious one is VACUOUS. "`missing [\"retired\"]` selects
        //    the live resources" passes on a subject that never reads the envelope at all, since no
        //    ordinary body carries a `retired` key and the condition is then trivially satisfied for
        //    everything — Connie measured exactly that in her lane. The natural fix, a tombstone
        //    that must NOT be selected, is vacuous HERE for a different reason: every list and
        //    precondition path in this workspace selects `op <> 'delete'` before any condition runs,
        //    so a tombstone never reaches root resolution and the arm would pass upstream of the
        //    thing it claims to test. A body that shadows the member is the discriminator that
        //    survives both models: under body resolution the key is present and this resource is
        //    excluded; under envelope resolution `retired` is absent on a live revision and it is
        //    selected.
        let live = Filter(vec![
            ListCondition::Compare { field: fp(&["body", "marker"]), op: CompareOp::Eq, value: raw(json!(marker)) },
            ListCondition::Missing { field: fp(&["retired"]) },
        ]);
        let found = tri!(need(s.list(&live, None, Page::default()).await, "list(missing retired)"));
        if !found.iter().any(|i| i.id.id == rid.id) {
            return Outcome::Fail(format!(
                "`missing [\"retired\"]` did not select a LIVE resource whose BODY carries \
                 `retired: true`. The envelope's `retired` is absent on a live revision, so this \
                 resource must be selected; excluding it means the filter read the BODY member and \
                 the envelope never came into it (got {found:?})"
            ));
        }

        // 4. THE SAME DISCRIMINATOR ON THREE MORE ROOTS, each compared against the value THIS
        //    SUBJECT'S READ returns while the body offers a different one under the same name. An
        //    arm that only checked "something resolved" would pass on the shadow.
        let rep = tri!(need(s.get(&rid, None).await, "get"));
        let mut probes: Vec<(&str, Vec<&str>, Option<String>)> = vec![
            ("type", vec!["type"], Some(rep.r#type.0.to_string())),
            ("createdAt", vec!["createdAt"], rep.created_at.as_ref().map(|c| c.0.to_string())),
            (
                "storageClass",
                vec!["storageClass"],
                rep.storage_class.map(|sc| match sc {
                    StorageClass::Durable => "durable".to_string(),
                    StorageClass::Ephemeral => "ephemeral".to_string(),
                    StorageClass::Intrinsic => "intrinsic".to_string(),
                }),
            ),
        ];
        probes.retain(|(_, _, v)| v.is_some());
        for (label, path, want) in &probes {
            let want = want.clone().unwrap();
            let f = Filter(vec![
                ListCondition::Compare { field: fp(&["body", "marker"]), op: CompareOp::Eq, value: raw(json!(marker)) },
                ListCondition::Compare { field: fp(path), op: CompareOp::Eq, value: raw(json!(want)) },
            ]);
            let found = tri!(need(s.list(&f, None, Page::default()).await, &format!("list({label} shadowed)")));
            if !found.iter().any(|i| i.id.id == rid.id) {
                return Outcome::Fail(format!(
                    "a filter on `{label}` did not match {want:?} — the value this subject's own \
                     `get` returned — while the BODY carries a different value under the same \
                     name. The filter resolved the body member, not the envelope one (got {found:?})"
                ));
            }
        }
        Outcome::Pass
    })
}

/// THE SAME ROOT RULE ON `export`'s `where` — the second of #468's three filter sites.
///
/// *"The same grammar and roots govern `list`'s `where`, `export`'s `where`, and a write's
/// `precondition`."* Three separate entry points, each of which has to be wired, and a rule added
/// to two of them is a rule the third quietly disagrees with. Gated on the `Export` capability, so
/// a subject that does not offer export reports a SKIP with a reason rather than passing because
/// the site is not there.
fn filter_root_fault_on_export_where<'a>(s: &'a dyn Subject, _ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let bad = Filter(vec![ListCondition::Compare {
            field: fp(&["nonsense"]),
            op: CompareOp::Eq,
            value: raw(json!("x")),
        }]);
        match s.export(&bad, None, false, Page::default()).await {
            Err(BdpError::InvalidParameter { .. }) => Outcome::Pass,
            other => Outcome::Fail(format!(
                "`export`'s `where` must validate roots exactly as `list`'s does and fault 400 \
                 `invalid-parameter` on a non-member first segment (#468 governs all three filter \
                 sites with one rule). Got {other:?}"
            )),
        }
    })
}

/// THE SAME ROOT RULE ON A WRITE'S `precondition` — the third site, and the one that was broken.
///
/// `bdp-postgres` validated `list` and `export` and NOT the write guard, so a precondition naming a
/// non-member root went straight to SQL lowering instead of the ruled 400. That is why this is its
/// own case rather than an arm of another: a subject that simply LACKS the guard must report the
/// site ABSENT, not satisfy the obligation by not having one. Connie's point, and she is right —
/// had this ridden along inside the closed-set case, a lane with no state guard would pass at
/// 2-of-3 sites while exactly the third was the broken one, and the failure would be invisible
/// anywhere it was not already wired.
///
/// There is no `CapKind` for `precondition` — it is a sub-flag of `PutCaps`, not a primitive — so
/// the harness cannot gate this case by `requires` and the gate is read here, returning a reported
/// `Skip` rather than a silent `Pass`.
fn filter_root_fault_on_write_precondition<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let advertises = s.capabilities().into_iter().any(|c| match c {
            PrimitiveCapabilities::Put(p) => p.precondition,
            _ => false,
        });
        if !advertises {
            return Outcome::Skip(
                "this subject advertises no `precondition` state guard on `put`, so the third \
                 filter site does not exist here — reported absent rather than satisfied by its \
                 absence"
                    .into(),
            );
        }
        let rid = ctx.rid("preroot");
        tri!(need(
            s.put(rid.clone(), ctx.body("issue", json!({"status": "open"}), json!({})), Guards::default()).await,
            "put(seed)"
        ));
        let bad = Filter(vec![ListCondition::Compare {
            field: fp(&["nonsense"]),
            op: CompareOp::Eq,
            value: raw(json!("open")),
        }]);
        let guarded = s.put(
            rid.clone(),
            ctx.body("issue", json!({"status": "x"}), json!({})),
            Guards { precondition: Some(bad), ..Default::default() },
        ).await;
        match guarded {
            Err(BdpError::InvalidParameter { .. }) => Outcome::Pass,
            other => Outcome::Fail(format!(
                "a write guard's `precondition` rooted at [\"nonsense\"] must fault 400 \
                 `invalid-parameter`, exactly as `list`'s `where` does — this subject ADVERTISES \
                 the guard, so the site exists and the rule reaches it. Got {other:?}"
            )),
        }
    })
}

/// `from` IS PULL-ONLY — one case per snapshot read, plus the positive arm on the changefeed.
///
/// Donna-ruled 2026-11-28 (gastownhall/bdp#470, core.lumen:642): *"`from` (an Ordinal) applies ONLY
/// to a changefeed (`pull`) ... A SNAPSHOT read (`list` / `revisions` / `export` / stdlib `query`)
/// has no stable ordinals, so it REJECTS `from` with `400` (`invalid-parameter`) and resumes only by
/// `after` (a Cursor)."*
///
/// WHY THIS IS PORTABLE AND NOT A UNIT TEST: before the ruling this lane had THREE answers to the
/// same parameter, and none was a refusal. `bdp-fs`'s `list` HONOURED `from` as an index offset;
/// inmem and postgres IGNORED it and returned the whole set; `revisions` accepted it as a resume
/// coordinate on inmem and postgres. A client passing `from` got a resumed page on one backend and
/// every match on two others, with nothing anywhere saying which it had received. An IGNORED resume
/// coordinate is the worst of the three, because the caller believes it resumed — and only a case
/// that runs on every subject reports that they disagree.
///
/// One case per site, each gated by its own capability, so a subject that does not offer the read
/// reports a SKIP rather than passing because the site is absent.
fn from_rejected_by_list<'a>(s: &'a dyn Subject, _ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move { from_must_fault(s.list(&Filter(vec![]), None, ordinal_page()).await.map(|_| ()), "list") })
}

fn from_rejected_by_revisions<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("fromrev");
        tri!(need(s.put(rid.clone(), ctx.body("issue", json!({}), json!({})), Guards::default()).await, "put"));
        from_must_fault(s.revisions(&rid, None, ordinal_page()).await.map(|_| ()), "revisions")
    })
}

fn from_rejected_by_export<'a>(s: &'a dyn Subject, _ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        from_must_fault(s.export(&Filter(vec![]), None, false, ordinal_page()).await.map(|_| ()), "export")
    })
}

/// THE POSITIVE ARM, and it is why the rule is not "reads reject `from`". A changefeed is the one
/// reader for which an ordinal IS the coordinate, so a scope that refused `from` everywhere would
/// break `pull` while passing all three cases above. Without this, "reject `from`" is a rule a
/// subject can over-apply and still look conformant.
fn from_accepted_by_changes<'a>(s: &'a dyn Subject, _ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        // `need`, NOT a bare `Ok(_)` — AND THIS IS THE WHOLE REASON THE CASE IS WRITTEN THIS WAY.
        //
        // My first version matched `Ok(_) => Pass`, which made it VACUOUS: a subject that
        // implements nothing answers `Ok` with `not_implemented: true`, so the case passed against
        // a backend that does nothing at all. The repo's own `null_subject` harness caught it —
        // it runs every case against a subject advertising everything and implementing nothing,
        // and requires each to FAIL — and it named this case as the only vacuous one in the suite.
        //
        // A POSITIVE arm is where this is easy to get wrong, which is the general shape worth
        // keeping. The three negative arms beside it assert a FAULT, so "did nothing" cannot
        // satisfy them. This one asserts an ABSENCE of fault, and "did nothing" satisfies that
        // perfectly. Every positive assertion needs a second clause saying the operation actually
        // happened; `need` is that clause, and it is why the rest of this module uses it.
        match s.changes(ordinal_page(), None, None).await {
            Err(BdpError::InvalidParameter { ref param, .. }) if param == "from" => Outcome::Fail(
                "the changefeed REFUSED `from`. #470 makes an Ordinal pull-only, not forbidden: a \
                 changefeed is a position in a monotonic stream and `from` is its resume \
                 coordinate. A scope that refuses it everywhere breaks `pull` while satisfying \
                 every snapshot-read case"
                    .into(),
            ),
            other => match need(other, "changes(from)") {
                Ok(_) => Outcome::Pass,
                Err(o) => o,
            },
        }
    })
}

/// A `Page` carrying only `from`, which is the shape under test in all four cases above.
fn ordinal_page() -> Page {
    Page { after: None, from: Some(Ordinal(1)), limit: None }
}

/// The shared verdict: a snapshot read must fault 400 `invalid-parameter`, not ignore and not
/// resume. `param` is deliberately not asserted — it is a wire extension held pending the 0.2.4
/// `capability: <op>.<field>` convergence and does not survive a protocol hop.
fn from_must_fault(r: Result<(), BdpError>, op: &str) -> Outcome {
    match r {
        Err(BdpError::InvalidParameter { .. }) => Outcome::Pass,
        Ok(()) => Outcome::Fail(format!(
            "`{op}` accepted `from` instead of faulting 400 `invalid-parameter` (#470: `from` is \
             pull-only). Succeeding here is the dangerous answer either way — ignoring the \
             parameter tells the caller it resumed when it received everything, and honouring it \
             resumes against an ordering the snapshot does not have"
        )),
        Err(e) => Outcome::Fail(format!(
            "`{op}` refused `from` with {e:?}; #470 puts it at 400 `invalid-parameter` — a \
             parameter that is not valid for this operation, not a malformed request"
        )),
    }
}

/// list paging respects `limit`: a limit of 1 over a 2-match filter returns a single (matching) id.
fn list_paging_limit<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let marker = ctx.id("mk").0.to_string();
        let a = ctx.rid("pa");
        let b = ctx.rid("pb");
        tri!(need(s.put(a.clone(), marked(ctx, &marker, json!({})), Guards::default()).await, "put a"));
        tri!(need(s.put(b.clone(), marked(ctx, &marker, json!({})), Guards::default()).await, "put b"));

        let filter = Filter(vec![ListCondition::Compare {
            field: fp(&["body", "marker"]),
            op: CompareOp::Eq,
            value: raw(json!(marker)),
        }]);
        let page1 = tri!(need(s.list(&filter, None, Page { after: None, from: None, limit: Some(1) }).await, "list limit=1"));
        if page1.len() != 1 {
            return Outcome::Fail(format!("limit=1 returned {} items, expected 1", page1.len()));
        }
        let got = page1[0].id.id.0.to_string();
        if got == a.id.0.to_string() || got == b.id.0.to_string() {
            Outcome::Pass
        } else {
            Outcome::Fail(format!("paged id {got} is not one of this case's beads"))
        }
    })
}

/// `list` WALKED TO EXHAUSTION with `limit` + `after`: every match exactly once, and `head` true
/// only on the final page.
///
/// The existing `list_paging_limit` reads ONE page and stops, which is why this is a separate case
/// rather than an extra assertion there: a one-page check cannot see either of the two things that
/// break on a real walk.
///
///   1. `head` on the LAST page. A final page that exactly FILLS the limit looks identical to a
///      truncated one, so a backend inferring "more remains" from `items.len() >= limit` reports
///      `head: false` at the end of the walk and a client looping on it asks again.
///   2. Whether resuming `after` a cursor drops rows. If a backend applies `limit` and `after` in
///      the wrong order — windowing first and skipping second — a resumed page comes back short or
///      empty while matches remain, and the walk ENDS EARLY. That is silent loss: every response
///      is a well-formed 200 and the client cannot tell a finished walk from a truncated one.
///
/// The seeds are this case's own, so the expected set comes from what it wrote, not from a first
/// unpaged read it would then be comparing against itself.
fn list_walks_to_exhaustion<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let marker = ctx.id("walk").0.to_string();
        let mut want: Vec<String> = Vec::new();
        for n in 0..3 {
            let rid = ctx.rid(&format!("w{n}"));
            tri!(need(
                s.put(rid.clone(), marked(ctx, &marker, json!({"n": n})), Guards::default()).await,
                "put"
            ));
            want.push(rid.id.0.to_string());
        }
        want.sort();

        let filter = Filter(vec![ListCondition::Compare {
            field: fp(&["body", "marker"]),
            op: CompareOp::Eq,
            value: raw(json!(marker)),
        }]);

        let mut seen: Vec<String> = Vec::new();
        let mut after: Option<bdp_primitives::Cursor> = None;
        // A hard stop, so a backend that never sets `head` fails the case instead of looping here.
        for step in 0..(want.len() + 2) {
            let res = match s
                .list(&filter, None, Page { after: after.clone(), from: None, limit: Some(1) })
                .await
            {
                Ok(r) if r.not_implemented => return Outcome::Skip("list not implemented".into()),
                Ok(r) => r,
                Err(e) => return Outcome::Fail(format!("list at step {step}: {e:?}")),
            };
            let items = res.value.unwrap_or_default();
            let head = res.protocol.head;

            if items.is_empty() {
                return Outcome::Fail(format!(
                    "the walk ran dry at step {step} with {} of {} matches seen ({seen:?} of \
                     {want:?}). A page came back EMPTY while matches remained, so resuming `after` \
                     a cursor is dropping rows — most often `limit` applied BEFORE the `after` \
                     skip, which windows the head of the set and then discards it",
                    seen.len(),
                    want.len()
                ));
            }
            if items.len() != 1 {
                return Outcome::Fail(format!(
                    "step {step}: limit=1 returned {} items — `limit` is a floor control a read \
                     MUST honour (core.lumen:643)",
                    items.len()
                ));
            }
            seen.push(items[0].id.id.0.to_string());

            let last = seen.len() == want.len();
            if head == Some(!last) || (last && head.is_none()) {
                return Outcome::Fail(format!(
                    "step {step}: `head` is {head:?} after {} of {} matches. `head` means caught \
                     up to the live edge, so it is true ONLY on the final page — and a final page \
                     that exactly fills `limit` is the case that breaks a backend inferring it \
                     from `items.len() >= limit` rather than from whether anything remains",
                    seen.len(),
                    want.len()
                ));
            }
            if last {
                break;
            }
            match res.protocol.cursor.clone() {
                Some(c) => after = Some(c),
                None => {
                    return Outcome::Fail(format!(
                        "step {step}: a non-final page handed back no cursor, so the walk cannot \
                         be resumed — the window was applied and the position to resume from was \
                         not returned"
                    ))
                }
            }
        }

        seen.sort();
        if seen == want {
            Outcome::Pass
        } else {
            Outcome::Fail(format!("the walk saw {seen:?}, expected exactly {want:?}"))
        }
    })
}

// ---- changes -----------------------------------------------------------------

/// the changefeed records a put as a create/update event for that subject.
/// AN ADVERTISED-FALSE SELECTOR ON `list` MUST BE REFUSED, NOT SILENTLY DROPPED — and until
/// 2026-11-30 this case could not be written.
///
/// `BdpScope::list` took no selector parameter, so the refusal lived only in the HTTP binding.
/// That made the guarantee transport-dependent in the one direction the grid could not see: every
/// `protocol` and `mixed` subject refused correctly because the binding was in the path, while
/// every `direct` subject accepted-and-ignored — and the grid drives the TRAIT, so it could not
/// express the input at all. The binding's own comment named the weakness and named the fix as a
/// trait-surface change held with Lydia. Donna lifted the hold; this is the case that was waiting
/// for it.
///
/// BOTH DIRECTIONS, read from the advertisement rather than from today's value of it: false must
/// refuse, true must not. Modelled on `changes-refuses-unadvertised-options`, which exists because
/// the identical silent drop was green across 230 unit tests and 513 grid cases.
///
/// The problem code is NOT pinned, for the same reason that case does not pin one: a refusal of any
/// kind is the property under test and the silent 200 is the defect.
fn list_refuses_an_unadvertised_selector<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let x = ctx.rid("lsel");
        tri!(need(s.put(x.clone(), ctx.body("issue", json!({"n": 1}), json!({})), Guards::default()).await, "put"));

        let caps = s.capabilities();
        let advertised = match caps.iter().find_map(|c| match c {
            PrimitiveCapabilities::List(l) => Some(l.selector),
            _ => None,
        }) {
            Some(v) => v,
            None => return Outcome::Skip("list not advertised".into()),
        };

        let sel = Selector(RawJson(Bytes::from_static(br#"["/body"]"#)));
        // A CONTROL, and it is what stops this case passing on a subject that refuses every list.
        // Without it "refused" is satisfied by a store that is simply broken, and the assertion
        // below would read as a guard while testing nothing about the selector at all.
        tri!(need(s.list(&Filter::default(), None, Page::default()).await, "list without a selector"));

        let refused = match s.list(&Filter::default(), Some(&sel), Page::default()).await {
            Ok(br) if br.not_implemented => {
                return Outcome::Fail("list: advertised but returned not_implemented".into())
            }
            Ok(_) => false,
            Err(_) => true,
        };

        if !advertised && !refused {
            return Outcome::Fail(
                "`ListCaps.selector` is advertised FALSE and a selector was ACCEPTED — silently \
                 dropped, not refused. The caller gets 200 and unprojected bodies with no \
                 indication their `select` was ignored (core.lumen:1654)."
                    .into(),
            );
        }
        if advertised && refused {
            return Outcome::Fail(
                "`ListCaps.selector` is advertised TRUE and a selector was REFUSED — a client \
                 reads the advertisement and is then denied."
                    .into(),
            );
        }
        Outcome::Pass
    })
}

/// AN ADVERTISED-FALSE CHANGEFEED OPTION MUST BE REFUSED, NOT SILENTLY DROPPED.
///
/// `ChangesCaps`/`PullCaps` carry FOUR flags and two of them are request options: `filter` and
/// `selector`. This case reads what the subject ADVERTISES and asserts the behaviour that
/// advertisement promises, in both directions — false must refuse, true must not refuse. It does
/// NOT pin the problem code, because which 400-adjacent code applies to this class is the open
/// ruling; a refusal of any kind is the property, and the silent 200 is the defect.
///
/// WHY THIS IS A GRID CASE AND NOT A UNIT TEST. Both backends in this workspace dropped `filter`
/// silently — `_filter` underscore-bound, never read — while the binding parsed `?where=` and
/// passed it, so a caller's filter vanished behind a 200. 230 unit tests and 513 grid cases were
/// green across it. A Direct subject advertises `Changes` and a protocol-wrapped one advertises
/// `Pull` for the same feed (caps.rs:365), so only the grid checks both transports, which is the
/// same reason bdp-rs#5 needed it.
///
/// Added after Connie found the identical pair in her own subject and measured that a new case
/// cannot move her surface (it is derived from the generated OpenAPI at run time, not from case
/// counts).
fn changes_refuses_unadvertised_options<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let x = ctx.rid("cfopt");
        tri!(need(s.put(x.clone(), ctx.body("issue", json!({"n": 1}), json!({})), Guards::default()).await, "put"));

        // The advertisement, read from the subject under either spelling — AND which spelling,
        // because that decides the method to call. A Direct subject advertises `Changes` and a
        // protocol-wrapped one advertises `Pull` for the same feed (caps.rs:365), and
        // `RemoteScope::changes` is RETIRED to not_implemented, so calling `changes`
        // unconditionally probes a method that does not answer on half the grid. The first draft
        // of this case did exactly that and reported "silently dropped" for six subjects whose
        // real answer was "not implemented on this path" — a probe failing for the wrong cause,
        // reporting identically to one failing for the right cause.
        let caps = s.capabilities();
        let (adv_filter, adv_selector, via_pull) = match caps.iter().find_map(|c| match c {
            PrimitiveCapabilities::Changes(x) => Some((x.filter, x.selector, false)),
            PrimitiveCapabilities::Pull(x) => Some((x.filter, x.selector, true)),
            _ => None,
        }) {
            Some(v) => v,
            None => return Outcome::Skip("no changefeed capability advertised".into()),
        };

        let filter = Filter(vec![ListCondition::Has { field: FieldPath(vec!["body".into(), "n".into()]) }]);
        let sel = Selector(RawJson(Bytes::from_static(br#"["/body"]"#)));
        let channel = ResourceId::head(Scope::This, Id(CHANGEFEED_ID.into()));

        for (name, advertised, with_filter) in
            [("filter", adv_filter, true), ("selector", adv_selector, false)]
        {
            let (f, sl) = if with_filter { (Some(&filter), None) } else { (None, Some(&sel)) };
            let refused = if via_pull {
                match s.pull(&channel, Page::default(), f, sl).await {
                    Ok(br) if br.not_implemented => {
                        return Outcome::Fail(
                            "pull: advertised but returned not_implemented".into(),
                        )
                    }
                    Ok(_) => false,
                    Err(_) => true,
                }
            } else {
                match s.changes(Page::default(), f, sl).await {
                    Ok(br) if br.not_implemented => {
                        return Outcome::Fail(
                            "changes: advertised but returned not_implemented".into(),
                        )
                    }
                    Ok(_) => false,
                    Err(_) => true,
                }
            };

            if !advertised && !refused {
                return Outcome::Fail(format!(
                    "`{name}` is advertised FALSE on the changefeed and the request was ACCEPTED \
                     — silently dropped, not refused. A caller gets 200 and the whole feed with \
                     no indication their `{name}` was ignored."
                ));
            }
            if advertised && refused {
                return Outcome::Fail(format!(
                    "`{name}` is advertised TRUE on the changefeed and the request was REFUSED — \
                     a client reads the advertisement and is then denied."
                ));
            }
        }
        Outcome::Pass
    })
}

fn changes_records_put<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let x = ctx.rid("cfput");
        tri!(need(s.put(x.clone(), ctx.body("issue", json!({"n": 1}), json!({})), Guards::default()).await, "put"));
        let evs = match crate::cases::feed::read_changefeed(s).await {
            Ok(v) => v,
            Err(o) => return o,
        };
        let found = evs.iter().find(|e| e.id == x.id).map(|e| e.op);
        match found {
            Some(ChangeOp::Create) | Some(ChangeOp::Update) => Outcome::Pass,
            Some(op) => Outcome::Fail(format!("put recorded as {op:?}, expected Create/Update")),
            None => Outcome::Fail("put did not appear in the changefeed".into()),
        }
    })
}

/// changefeed ordinals are monotonic non-decreasing across committed writes.
fn changes_ordinals_monotonic<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        tri!(need(s.put(ctx.rid("o1"), ctx.body("issue", json!({"n": 1}), json!({})), Guards::default()).await, "put1"));
        tri!(need(s.put(ctx.rid("o2"), ctx.body("issue", json!({"n": 2}), json!({})), Guards::default()).await, "put2"));
        let evs = match crate::cases::feed::read_changefeed(s).await {
            Ok(v) => v,
            Err(o) => return o,
        };
        if evs.windows(2).all(|w| w[0].ordinal <= w[1].ordinal) {
            Outcome::Pass
        } else {
            Outcome::Fail("changefeed ordinals are not monotonic".into())
        }
    })
}

// ---- resolve -----------------------------------------------------------------

/// a present resolve slot carries the same representation a single get returns (batch ≡ N× get).
fn resolve_matches_get<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let x = ctx.rid("rg");
        tri!(need(s.put(x.clone(), ctx.body("note", json!({"n": 7}), json!({})), Guards::default()).await, "put"));
        let resolved = tri!(need(s.resolve(std::slice::from_ref(&x), None).await, "resolve"));
        let rep = match resolved.as_slice() {
            [ResolvedResource::Present(rep)] => rep.clone(),
            other => return Outcome::Fail(format!("resolve returned {other:?}, expected [Present]")),
        };
        let direct = tri!(need(s.get(&x, None).await, "get"));
        if props_eq(&rep, &direct) {
            Outcome::Pass
        } else {
            Outcome::Fail("resolve slot differs from single get".into())
        }
    })
}

fn props_eq(a: &Resource, b: &Resource) -> bool {
    fn p(r: &Resource) -> Option<Value> {
        serde_json::from_slice(r.body.0.as_ref()).ok()
    }
    a.id().id == b.id().id && p(a) == p(b)
}

// ---- the suite slice ---------------------------------------------------------

pub fn cases() -> Vec<Case> {
    let r = Requirements::new;
    vec![
        Case { id: "query/list-returns-matching-ids", requires: r(&[List, Put]), run: list_returns_matching_ids },
        Case { id: "query/list-conjunction-filter", requires: r(&[List, Put]), run: list_conjunction_filter },
        Case { id: "query/filter-addresses-named-roots", requires: r(&[List, Put, Get]), run: filter_addresses_named_roots },
        Case { id: "query/filter-root-set-is-closed", requires: r(&[List, Put]), run: filter_root_set_is_closed },
        Case { id: "query/filter-root-fault-on-export-where", requires: r(&[Export]), run: filter_root_fault_on_export_where },
        Case { id: "query/filter-root-fault-on-write-precondition", requires: r(&[Put]), run: filter_root_fault_on_write_precondition },
        Case { id: "query/list-paging-limit", requires: r(&[List, Put]), run: list_paging_limit },
        Case { id: "query/from-rejected-by-list", requires: r(&[List]), run: from_rejected_by_list },
        Case { id: "query/from-rejected-by-revisions", requires: r(&[Revisions, Put]), run: from_rejected_by_revisions },
        Case { id: "query/from-rejected-by-export", requires: r(&[Export]), run: from_rejected_by_export },
        Case { id: "query/from-accepted-by-changes", requires: r(&[Changes]), run: from_accepted_by_changes },
        Case {
            id: "query/changes-records-put",
            requires: r(&[Put]).any_of(&[Changes, Pull]),
            run: changes_records_put,
        },
        Case {
            id: "query/changes-ordinals-monotonic",
            requires: r(&[Put]).any_of(&[Changes, Pull]),
            run: changes_ordinals_monotonic,
        },
        Case {
            id: "query/list-walks-to-exhaustion",
            requires: r(&[List, Put]),
            run: list_walks_to_exhaustion,
        },
        Case {
            id: "query/list-returns-representations",
            requires: r(&[List, Put]),
            run: list_returns_representations,
        },
        Case {
            id: "query/list-refuses-an-unadvertised-selector",
            requires: r(&[List, Put]),
            run: list_refuses_an_unadvertised_selector,
        },
        Case {
            id: "query/changes-refuses-unadvertised-options",
            requires: r(&[Put]).any_of(&[Changes, Pull]),
            run: changes_refuses_unadvertised_options,
        },
        Case { id: "query/resolve-matches-get", requires: r(&[Resolve, Put, Get]), run: resolve_matches_get },
    ]
}
