//! Query-family conformance cases: list (filter + paging), changes (changefeed), resolve.
//!
//! These run against a SHARED live store (one backend per column, many cases), so each case tags its
//! beads with a unique `marker` property (from a fresh id) and filters on it — isolating its own data
//! from every other case's without needing a private scope.

use bdp_primitives::{
    Guards,
    ChangeOp, CompareOp, FieldPath, Id, ListCondition, Filter, Page, PrimitiveCapabilities, RawJson,
    ResolvedResource, Resource, ResourceId, Scope, Selector, CHANGEFEED_ID,
};
use bytes::Bytes;
use serde_json::{json, Value};

use crate::caps::{CapKind::*, Requirements};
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
        let ids = tri!(need(s.list(&filter, Page::default()).await, "list"));
        let mut got: Vec<String> = ids.iter().map(|r| r.id.0.to_string()).collect();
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
        let ids = tri!(need(s.list(&filter, Page::default()).await, "list"));
        match ids.as_slice() {
            [only] if only.id == open.id => Outcome::Pass,
            other => Outcome::Fail(format!("conjunction filter returned {:?}, expected [{:?}]", other, open.id)),
        }
    })
}

/// Every root member core.lumen L1243 names is addressable by a filter.
///
/// L1243 is normative and already on main: "Field paths are root-addressed `FieldPath` ARRAYS
/// (`["body","status"]`, `["metadata","x"]`, `["type"]`) — ... the first segment selects the root
/// member (`body`/`metadata`/`type`/`authority`)". Only `body` and `metadata` were ever exercised,
/// by this module and by every precondition case, so on two of three backends `["type"]` and
/// `["authority","id"]` matched NOTHING and a green grid said otherwise. Each root is conjoined
/// with the marker so the filter is isolated to this case's own resource.
///
/// WHAT THIS CASE DOES NOT PIN, and deliberately:
///   * a first segment that is NOT a root member (`["status"]`) — fs no-matches, inmem and postgres
///     fall back to body-relative, and which is correct is an open ruling;
///   * whether the root set is CLOSED to these four or extends to the representation's other
///     top-level members (`id`, `createdAt`, which fs allows) — the same ruling's second half.
/// Asserting either would freeze an answer nobody has given yet.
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

        let marker_cond =
            ListCondition::Compare { field: fp(&["body", "marker"]), op: CompareOp::Eq, value: raw(json!(marker)) };

        for (label, field, want) in [
            ("body", fp(&["body", "status"]), json!("open")),
            ("metadata", fp(&["metadata", "marker"]), json!(marker.clone())),
            ("type", fp(&["type"]), json!("issue")),
            ("authority", fp(&["authority", "id"]), json!("BeadType:issue")),
        ] {
            let filter = Filter(vec![
                marker_cond.clone(),
                ListCondition::Compare { field, op: CompareOp::Eq, value: raw(want.clone()) },
            ]);
            let ids = tri!(need(s.list(&filter, Page::default()).await, &format!("list(root {label})")));
            if !ids.iter().any(|i| i.id == rid.id) {
                return Outcome::Fail(format!(
                    "a filter on the `{label}` root did not reach the resource; L1243 names it a root \
                     member, so `{want}` must match (got {ids:?})"
                ));
            }
        }
        Outcome::Pass
    })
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
        let page1 = tri!(need(s.list(&filter, Page { after: None, from: None, limit: Some(1) }).await, "list limit=1"));
        if page1.len() != 1 {
            return Outcome::Fail(format!("limit=1 returned {} ids, expected 1", page1.len()));
        }
        let got = page1[0].id.0.to_string();
        if got == a.id.0.to_string() || got == b.id.0.to_string() {
            Outcome::Pass
        } else {
            Outcome::Fail(format!("paged id {got} is not one of this case's beads"))
        }
    })
}

// ---- changes -----------------------------------------------------------------

/// the changefeed records a put as a create/update event for that subject.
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
        Case { id: "query/filter-addresses-named-roots", requires: r(&[List, Put]), run: filter_addresses_named_roots },
        Case { id: "query/list-paging-limit", requires: r(&[List, Put]), run: list_paging_limit },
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
            id: "query/changes-refuses-unadvertised-options",
            requires: r(&[Put]).any_of(&[Changes, Pull]),
            run: changes_refuses_unadvertised_options,
        },
        Case { id: "query/resolve-matches-get", requires: r(&[Resolve, Put, Get]), run: resolve_matches_get },
    ]
}
