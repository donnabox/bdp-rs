//! The per-subject runner: the advertised ⟹ implemented capability checks, then every gated case.

use bdp_primitives::{
    BdpError, BdpResult, CreateBody, Id, ListFilter, Page, RawJson, ResourceId, Scope, Write,
};
use bytes::Bytes;

use crate::caps::{gate, CapKind, CapSet};
use crate::case::{Case, Ctx, Outcome};
use crate::report::SubjectReport;
use crate::subject::Subject;

/// Run the full conformance pass against one subject: capability checks + all gated cases.
pub async fn run_subject(name: impl Into<String>, s: &dyn Subject, cases: &[Case]) -> SubjectReport {
    let name = name.into();
    let caps = CapSet::from_caps(&s.capabilities());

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

/// One benign probe per advertised primitive, checking it does not answer `not_implemented`.
async fn capability_checks(s: &dyn Subject, caps: &CapSet, ctx: &Ctx) -> Vec<(String, Outcome)> {
    let mut out = Vec::new();
    for k in caps.advertised() {
        let label = format!("advertised ⟹ implemented: {k:?}");
        let outcome = match k {
            CapKind::Get => {
                let rid = ctx.rid("p");
                // Missing id: NotFound (implemented) is fine; only not_implemented is a breach.
                implemented(&s.get(&rid, None).await)
            }
            CapKind::Resolve => {
                let rid = ctx.rid("p");
                implemented(&s.resolve(std::slice::from_ref(&rid), None).await)
            }
            CapKind::List => implemented(&s.list(&ListFilter::default(), Page::default()).await),
            CapKind::Changes => implemented(&s.changes(Page::default(), None, None).await),
            CapKind::Create => {
                let id = if caps.create_server_id { None } else { Some(ctx.id("p")) };
                implemented(&s.create(id, body("pc")).await)
            }
            CapKind::Put => {
                let rid = ctx.rid("p");
                implemented(&s.put(rid, body("pp")).await)
            }
            CapKind::Patch => {
                let rid = ctx.rid("p");
                let empty = bdp_primitives::JsonPatch(RawJson(Bytes::from_static(b"[]")));
                implemented(&s.patch(rid, empty, None).await)
            }
            CapKind::Delete => {
                let rid = ctx.rid("p");
                implemented(&s.delete(rid, None).await)
            }
            CapKind::Apply => {
                let rid = ctx.rid("p");
                let w = vec![Write::Put { target: rid, body: body("pa") }];
                implemented(&s.apply(&w).await)
            }
            // Families without a dedicated probe here are not capability-checked (yet).
            _ => continue,
        };
        out.push((label, outcome));
    }
    out
}

fn body(hint: &str) -> CreateBody {
    CreateBody {
        kind: bdp_primitives::Kind("probe".into()),
        r#type: ResourceId::head(Scope::This, Id(format!("BeadType:{hint}").into())),
        properties: RawJson(Bytes::from_static(b"{}")),
        metadata: RawJson(Bytes::from_static(b"{}")),
    }
}
