//! The per-subject runner: the advertised ⟹ implemented capability checks, then every gated case.

use bdp_primitives::{
    Guards, CHANGEFEED_ID,
    BdpError, BdpResult, CreateBody, Cursor, ExportBegin, ExportEnd, ExportRecord, Id, Filter,
    ImportStrategy, Page, PushEvent, RawJson, Request, ResourceId, Scope, Write,
    RequestedId,
};
use bytes::Bytes;

use crate::caps::{gate, CapKind, CapSet};
use crate::case::{Case, Ctx, Outcome};
use crate::report::SubjectReport;
use crate::subject::Subject;

/// Run the full conformance pass against one subject: capability checks + all gated cases.
pub async fn run_subject(name: impl Into<String>, s: &dyn Subject, cases: &[Case]) -> SubjectReport {
    let name = name.into();
    let caps = CapSet::from_caps(&s.capabilities(), &s.scope_capabilities());

    let probe_ctx = Ctx::new(format!("probe-{name}"));
    let cap_checks = capability_checks(s, &caps, &probe_ctx).await;

    let ctx = Ctx::new(name.clone());
    let mut rows = Vec::with_capacity(cases.len());
    for c in cases {
        let o = match gate(&c.requires, &caps) {
            Some(reason) => Outcome::Skip(reason),
            None => (c.run)(s, &ctx).await,
        };
        rows.push((c.id.to_string(), o));
    }

    SubjectReport { name, cap_checks, cases: rows }
}

/// `Ok(not_implemented)` from an advertised op is the breach; a `BdpError` means the op ran (it did
/// something), so it is NOT a breach here — only the explicit not-implemented signal is.
fn implemented<T>(r: &Result<BdpResult<T>, BdpError>) -> Outcome {
    match r {
        Ok(br) if br.not_implemented => Outcome::Fail("advertised but returned not_implemented".into()),
        _ => Outcome::Pass,
    }
}

/// Q2 (Donna): an UNSUPPORTED primitive must answer `not_implemented` specifically — a value or a
/// different rejection is itself non-conformant. (The probe uses an in-limits request, so the only
/// legal `not_implemented` here is the "absent" signal, never "limits exceeded" — that distinction
/// gets its own code, see `cases/errors.rs`.)
fn absent<T>(r: &Result<BdpResult<T>, BdpError>) -> Outcome {
    match r {
        Ok(br) if br.not_implemented => Outcome::Pass,
        Ok(_) => Outcome::Fail("unsupported op answered with a value instead of not_implemented".into()),
        Err(e) => Outcome::Fail(format!("unsupported op rejected as {e:?}, not not_implemented (absent)")),
    }
}

/// Classify a probe by whether the op is advertised: advertised ⟹ must be implemented (Q1);
/// unadvertised ⟹ must answer not_implemented (Q2).
fn pick<T>(advertised: bool, r: &Result<BdpResult<T>, BdpError>) -> Outcome {
    if advertised {
        implemented(r)
    } else {
        absent(r)
    }
}

/// Per primitive: a benign IN-LIMITS probe, checked both ways — advertised ops must honour it (Q1),
/// unadvertised ops must answer not_implemented (Q2). `get` is the floor (always advertised).
async fn capability_checks(s: &dyn Subject, caps: &CapSet, ctx: &Ctx) -> Vec<(String, Outcome)> {
    use CapKind::*;
    let mut out = Vec::new();

    // get — the universal floor; positive check only.
    {
        let rid = ctx.rid("p");
        out.push(("advertised ⟹ implemented: Get".into(), implemented(&s.get(&rid, None).await)));
    }

    // EXHAUSTIVE over CapKind, deliberately. This loop used to walk a literal array of eight and
    // end in `_ => continue`, so Pull/Export/Import/Evaluate/Call were probed in NEITHER direction
    // while two backends advertised and implemented Export and Import. A catch-all arm cannot
    // report what it swallowed; now a new family fails the build until someone gives it a probe.
    for k in CapKind::ALL {
        let adv = caps.has(k);
        let label = if adv {
            format!("advertised ⟹ implemented: {k:?}")
        } else {
            format!("unadvertised ⟹ not_implemented: {k:?}")
        };
        let outcome = match k {
            // OFF THE CORE BOARD, and for a reason that is NOT yet stated. `resolve` is not among
            // core.lumen §3.3's thirteen primitives, so core conformance does not own it — but
            // Donna's rationale for dropping it was about ALIAS resolution ("the sys/aliases prefix
            // to work with an alias explicitly rather than having it autoresolve"), and this
            // `resolve` is a BATCH GET: all three backends implement it as a loop over `get`
            // returning present/absent/erased, with nothing alias-related in it. What her reason
            // killed was `resolve_alias`, a separate method, since retired in `d743c0c`.
            //
            // RULED (Donna, confirmed by Lydia, 2026-11-24): it becomes an OPERATION IN STDLIB.
            // So `resolve` lands in the same status as `apply` (= `batch`) and `evaluate`
            // (= `eval = query`) after all -- not a primitive at all, absent from the §3.3 index,
            // off the core board for one shared reason rather than held for a missing one. Three
            // families, one rationale.
            //
            // This comment said "held pending Donna's word" for about an hour, which is how long
            // the question stayed open. It is left visible rather than silently rewritten because
            // the reason the hold existed -- her rationale was about ALIAS resolution and this is a
            // batch get -- is what produced the answer.
            //
            // Probe retained: removing it would drop the rows silently, which is the opposite of
            // recording why they came off.
            Resolve => {
                let rid = ctx.rid("p");
                pick(adv, &s.resolve(std::slice::from_ref(&rid), None).await)
            }
            List => pick(adv, &s.list(&Filter::default(), None, Page::default()).await),
            Changes => pick(adv, &s.changes(Page::default(), None, None).await),
            Create => {
                let id = if caps.create_server_id() { None } else { Some(RequestedId::Exact(ctx.id("p"))) };
                pick(adv, &s.create(id, body("pc")).await)
            }
            Put => {
                let rid = ctx.rid("p");
                pick(adv, &s.put(rid, body("pp"), Guards::default()).await)
            }
            Patch => {
                let rid = ctx.rid("p");
                let empty = bdp_primitives::JsonPatch(RawJson(Bytes::from_static(b"[]")));
                pick(adv, &s.patch(rid, empty, Guards::default()).await)
            }
            Delete => {
                let rid = ctx.rid("p");
                pick(adv, &s.delete(rid, Guards::default()).await)
            }
            // OFF THE CORE BOARD. `apply` is the deferred `batch` pack: core.lumen §3.3 indexes
            // thirteen primitives and `apply` is not among them — Donna's ruling is that it
            // resurfaces in stdlib, so its cases are DEFERRED rather than wrong, and they measure a
            // feature core does not define.
            //
            // THE MECHANISM DIFFERS FROM `evaluate`'s, and the distinction matters to anyone reading
            // the skip counts. `apply` and `resolve` skip as "not advertised" — the backends simply
            // do not offer them, so the probe runs and classifies. `evaluate` skips as "no method",
            // because `Subject` deliberately does not mirror it. Same board decision, two different
            // causes, so a reader must not conclude that all of these rows were waiting on a trait.
            Apply => {
                let rid = ctx.rid("p");
                let w = vec![Write::Put { target: rid, body: body("pa"), guards: Guards::default() }];
                pick(adv, &s.apply(&w).await)
            }
            // `revisions: false` keeps this a current-state read, so the probe does not depend on
            // the scope's revision model.
            Export => pick(adv, &s.export(&Filter::default(), None, false, Page::default()).await),
            // NO records. `import` is a bulk WRITE, so the benign probe is the recordless one — a
            // probe that imported a record would mutate the subject before any case ran.
            //
            // FRAMED, not bare. A reader must refuse a stream that does not end with `ExportEnd`
            // (see `ExportRecord::check_terminated`), so a bare `&[]` now reads as "import is
            // broken" and would gate every import case off. The probe therefore sends the
            // shortest LEGAL export: begin, no records, a terminator declaring none.
            Import => {
                let framed = [
                    ExportRecord::Begin(ExportBegin { cursor: Cursor(Bytes::from_static(b"probe")), partial: false }),
                    ExportRecord::End(ExportEnd { count: 0 }),
                ];
                pick(adv, &s.import(&framed, ImportStrategy::default()).await)
            }
            // THE CHANGEFEED, because it is the only channel any scope in this lane has.
            //
            // THIS PROBE USED TO TARGET `ctx.rid("p")` AND COULD NEVER PASS. Its own comment called
            // that "benign" -- "`pull` on an id that is not a channel cannot stream anything" -- and
            // that is precisely the defect: a CONFORMANT `pull` must answer `not_implemented` for a
            // non-channel, so the advertised ⟹ implemented direction was unsatisfiable by
            // construction. The row would have failed against any correct implementation. The
            // comment is why nobody looked: it documented the choice confidently enough to close
            // the question. Found by Shelly, 2026-11-25.
            //
            // Still read-only, so still benign in the sense that mattered; `CHANGEFEED_ID` is a
            // well-known id (core.lumen#pull names it) rather than a resource this probe mints.
            Pull => {
                let channel = ResourceId::head(Scope::This, Id(CHANGEFEED_ID.into()));
                pick(adv, &s.pull(&channel, Page::default(), None, None).await)
            }
            // `call` INVOKES, so the benign probe is the one that cannot dispatch: the id is a
            // probe resource, not an operation, so resolution fails PRE-dispatch and nothing runs.
            // That is the read-only equivalent for an op whose whole purpose is a side effect —
            // a probe pointed at a real operation would execute it before any case ran.
            //
            // Both classifications hold on that: an advertised `call` answers the unresolvable
            // operation with a bare Problem (`Err`), which `implemented` accepts, while an
            // unadvertised one reaches `BdpScope::call`'s default and answers `not_implemented`,
            // which is what `absent` requires.
            Call => {
                let operation = ctx.rid("p");
                let request = Request(RawJson(Bytes::from_static(b"{}")));
                pick(adv, &s.call(&operation, request).await)
            }
            // CORE FAMILIES, both among `CoreCapabilities`' eleven, so each gates on a core
            // capability record rather than a packaged one.
            //
            // `revisions` is READ-ONLY and id-targeted, so a probe resource is benign.
            Revisions => {
                let rid = ctx.rid("p");
                pick(adv, &s.revisions(&rid, None, Page::default()).await)
            }
            // `push` APPENDS, so the benign probe is the recordless one -- the same reasoning as
            // `import` above. A probe that pushed an event would mutate the channel before any
            // case ran, and unlike `call` there is no unresolvable target to lean on: a channel id
            // that does not resolve tests routing rather than the op.
            Push => {
                let channel = ctx.rid("p");
                let none: [PushEvent; 0] = [];
                pick(adv, &s.push(&channel, &none).await)
            }
            // THE CAPABILITY VOCABULARY IS STILL WIDER THAN THE TESTABLE SURFACE, and for
            // `evaluate` that is now a RULING rather than a gap. `CapKind` carries all 16 families
            // and `gate` will honour a case that requires any of them, but `evaluate` is the
            // deferred `eval = query` stdlib pack — core.lumen §3.3 indexes thirteen primitives and
            // `evaluate` is not among them. So mirroring it into `Subject` would author CORE
            // conformance coverage for a feature core does not define (Lydia, 2026-11-24). It comes
            // off the core board with `apply` and `resolve`, not into it.
            //
            // Reported as a Skip carrying the reason, not swallowed by a `_ => continue`. A Skip
            // lands in the grid's own counts, so the hole is something a reader can see rather than
            // something they have to go looking for. Export and Import were in this bucket until
            // `Subject` grew them, and `Pull` and `Call` left it the same way, just above.
            Evaluate => {
                let state = if adv { "advertised" } else { "not advertised" };
                Outcome::Skip(format!(
                    "not probeable: {k:?} is {state} by the subject, but the Subject trait exposes \
                     no {} method, so this suite cannot exercise it in either direction",
                    format!("{k:?}").to_lowercase()
                ))
            }
            // The floor, probed above with a positive check only.
            Get => continue,
        };
        out.push((label, outcome));
    }
    out
}

fn body(hint: &str) -> CreateBody {
    CreateBody {
        authority: Some(ResourceId::head(Scope::This, Id(format!("BeadType:{hint}").into()))),
        r#type: bdp_primitives::Kind("probe".into()),
        body: RawJson(Bytes::from_static(b"{}")),
        metadata: Some(RawJson(Bytes::from_static(b"{}"))),
    }
}
