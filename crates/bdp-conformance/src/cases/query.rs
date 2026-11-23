//! Query-family conformance cases: list (filter + paging), changes (changefeed), resolve.
//!
//! These run against a SHARED live store (one backend per column, many cases), so each case tags its
//! beads with a unique `marker` property (from a fresh id) and filters on it — isolating its own data
//! from every other case's without needing a private scope.

use bdp_primitives::{
    Guards,
    ChangeOp, CompareOp, FieldPath, ListCondition, Filter, Page, RawJson, ResolvedResource,
    Resource,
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
            field: fp(&["properties", "marker"]),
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
            ListCondition::Compare { field: fp(&["properties", "marker"]), op: CompareOp::Eq, value: raw(json!(marker)) },
            ListCondition::Compare { field: fp(&["properties", "status"]), op: CompareOp::Eq, value: raw(json!("open")) },
        ]);
        let ids = tri!(need(s.list(&filter, Page::default()).await, "list"));
        match ids.as_slice() {
            [only] if only.id == open.id => Outcome::Pass,
            other => Outcome::Fail(format!("conjunction filter returned {:?}, expected [{:?}]", other, open.id)),
        }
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
            field: fp(&["properties", "marker"]),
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
fn changes_records_put<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let x = ctx.rid("cfput");
        tri!(need(s.put(x.clone(), ctx.body("issue", json!({"n": 1}), json!({})), Guards::default()).await, "put"));
        let evs = tri!(need(s.changes(Page::default(), None, None).await, "changes"));
        let found = evs
            .iter()
            .find(|e| e.subject.id == x.id)
            .map(|e| e.op);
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
        let evs = tri!(need(s.changes(Page::default(), None, None).await, "changes"));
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
        Case { id: "query/list-paging-limit", requires: r(&[List, Put]), run: list_paging_limit },
        Case { id: "query/changes-records-put", requires: r(&[Changes, Put]), run: changes_records_put },
        Case { id: "query/changes-ordinals-monotonic", requires: r(&[Changes, Put]), run: changes_ordinals_monotonic },
        Case { id: "query/resolve-matches-get", requires: r(&[Resolve, Put, Get]), run: resolve_matches_get },
    ]
}
