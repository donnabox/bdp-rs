//! The per-subject runner: the advertised ⟹ implemented capability checks, then every gated case.

use bdp_primitives::{
    Guards,
    BdpError, BdpResult, CreateBody, Cursor, ExportBegin, ExportEnd, ExportRecord, Id, Filter,
    ImportStrategy, Page, RawJson, ResourceId, Scope, Write,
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
            Resolve => {
                let rid = ctx.rid("p");
                pick(adv, &s.resolve(std::slice::from_ref(&rid), None).await)
            }
            List => pick(adv, &s.list(&Filter::default(), Page::default()).await),
            Changes => pick(adv, &s.changes(Page::default(), None, None).await),
            Create => {
                let id = if caps.create_server_id() { None } else { Some(ctx.id("p")) };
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
                    ExportRecord::Begin(ExportBegin { cursor: Cursor(Bytes::from_static(b"probe")) }),
                    ExportRecord::End(ExportEnd { count: 0 }),
                ];
                pick(adv, &s.import(&framed, ImportStrategy::SetCurrent).await)
            }
            // THE CAPABILITY VOCABULARY IS STILL WIDER THAN THE TESTABLE SURFACE. `CapKind` carries
            // all 14 families and `gate` will honour a case that requires any of them, but
            // `Subject` has no method for these three, so nothing here can reach them — not a
            // probe, and not a case either.
            //
            // Reported as a Skip carrying the reason, not swallowed by a `_ => continue`. A Skip
            // lands in the grid's own counts, so the hole is something a reader can see rather than
            // something they have to go looking for. Export and Import were in this bucket until
            // `Subject` grew them; these three wait because their surface is still moving — import
            // gaining resume re-types `pull`'s `source` framing alongside it.
            Pull | Evaluate | Call => {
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
