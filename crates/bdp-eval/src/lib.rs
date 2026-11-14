//! bdp-eval — the native Lumen query evaluator.
//!
//! This is the engine behind BDP's `eval(scope, expr)` (bdp.lumen §7 / `query-graph.md`): a pure,
//! read-only query over a collection of resources and their reference graph. It is **the first code
//! that evaluates Lumen natively** — no lowering to SQL, no backend lock-in.
//!
//! Architecture (so the engine is mine per §91 and reusable across every backend):
//!   - an internal AST (`Query` / `Pred` / `ValueExpr`) modelling the query-graph.md surface;
//!   - an evaluator over a backend-independent [`EvalSource`] — a backend (inmem first) implements
//!     `EvalSource` natively and delegates its `evaluate` op here;
//!   - a **parse seam**: the concrete wire `LumenAst` (Rachel's §66/67 lock-pass pin) parses into this
//!     internal AST later — the AST is stable now; only the parser binds to the frozen wire form.
//!
//! Implemented now = the pinned predicate layer (query-graph.md §2–3): scan, `where`, compare, `in`,
//! present/missing, matches(substring), contains/containsAny/excludes, `is`-kind (prefix & exact),
//! and/or/not, and the any/all quantifiers. **Deferred but dispatch-ready** (the seam is cut against
//! the real operators): set ops (§4 `|`/`&`/`-`), graph traversal (§5 `->`/`<-`/`#`/`graph(...)`) —
//! these return [`EvalError::NotImplemented`] today and slot in by shape, not reshape.

use serde_json::Value as Json;
use std::cmp::Ordering;

// ============================================================================
// Internal AST — models the query-graph.md surface. The wire `LumenAst` parses INTO this.
// ============================================================================

/// A query expression → a **set of resources** (by identity).
#[derive(Clone, Debug)]
pub enum Query {
    /// The collection — a scope's resources (the scan).
    Scan,
    /// Filter a sub-query by a predicate; each resource is the implicit subject.
    Where { source: Box<Query>, pred: Pred },
    // ---- deferred (§4 set operations), dispatch-ready ----
    Union(Box<Query>, Box<Query>),
    Intersect(Box<Query>, Box<Query>),
    Difference(Box<Query>, Box<Query>),
    // ---- deferred (§5 graph traversal), dispatch-ready ----
    Traverse { source: Box<Query>, edge: EdgeStep },
}

/// A predicate over the bound subject resource → bool.
#[derive(Clone, Debug)]
pub enum Pred {
    And(Box<Pred>, Box<Pred>),
    Or(Box<Pred>, Box<Pred>),
    Not(Box<Pred>),
    /// `field <op> value`.
    Compare { field: FieldPath, op: CompareOp, value: ValueExpr },
    /// `field in [..]`.
    In { field: FieldPath, set: Vec<ValueExpr> },
    Present(FieldPath),
    Missing(FieldPath),
    /// `field matches "pat"` (substring now; glob/regex deferred).
    Matches { field: FieldPath, pattern: String, mode: MatchMode },
    /// Collection membership on a set/array field.
    Contains { field: FieldPath, value: ValueExpr },
    ContainsAny { field: FieldPath, values: Vec<ValueExpr> },
    Excludes { field: FieldPath, value: ValueExpr },
    /// `x is <kind>` — prefix (subtype) by default, or `exactly`.
    IsKind { kind: KindPath, exact: bool },
    // ---- quantifiers (§4) — core ----
    /// `any <source> where <pred>` — ∃.
    Any { source: Box<Query>, pred: Box<Pred> },
    /// `all <source> where <pred>` — ∀.
    All { source: Box<Query>, pred: Box<Pred> },
}

/// A value: a literal, or a field read off the bound subject (`subject.field`, nested `a.b.c`).
#[derive(Clone, Debug)]
pub enum ValueExpr {
    Lit(Json),
    Field(FieldPath),
}

#[derive(Clone, Debug)]
pub struct FieldPath(pub Vec<String>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompareOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchMode {
    Substring,
    Glob,
    Regex,
}

/// A kind-path, e.g. `["bead","issue"]`.
#[derive(Clone, Debug)]
pub struct KindPath(pub Vec<String>);

/// A graph edge step (deferred; the dispatch seam carries its full shape from query-graph.md §5).
#[derive(Clone, Debug)]
pub struct EdgeStep {
    /// Edge property name(s) — `x->(a|b)` follows either.
    pub edges: Vec<String>,
    pub direction: Direction,
    pub depth: Depth,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// `->` follow the edge to its targets.
    Outbound,
    /// `<-` reverse: resources whose edge includes the subject.
    Inbound,
}

/// `#` depth: `#n` exact, `#m..n` range, `#m..` open (None upper). `#0..` includes the start node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Depth {
    Exactly(u32),
    Range(u32, Option<u32>),
}

// ============================================================================
// Data access — backend-independent. A backend implements this over its own store.
// ============================================================================

/// A resource id. Provisional `String`; binds to the real `ResourceId` at the inmem seam.
pub type ResId = String;

/// One resource as the evaluator sees it: identity, kind-path, and its properties.
#[derive(Clone, Debug)]
pub struct Resource {
    pub id: ResId,
    pub kind_path: Vec<String>,
    pub properties: Json,
}

/// The evaluator's view of a backend. inmem implements this natively (fast, over RAM); any scope can.
pub trait EvalSource {
    /// All resource ids in the collection (the scan).
    fn scan(&self) -> Vec<ResId>;
    /// A resource by id, if present.
    fn resource(&self, id: &ResId) -> Option<Resource>;
    /// Graph (deferred): targets of an outbound `edge` from `id`. Default empty until graph lands.
    fn outbound(&self, _id: &ResId, _edge: &str) -> Vec<ResId> {
        Vec::new()
    }
    /// Graph (deferred): holders whose `edge` includes `id`. Default empty until graph lands.
    fn inbound(&self, _id: &ResId, _edge: &str) -> Vec<ResId> {
        Vec::new()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum EvalError {
    /// A deferred operator (set ops / graph traversal / glob-regex match) — advertised-capability floor.
    NotImplemented(&'static str),
    /// A field read failed (absent on an open record — guard with `present`).
    BadField(String),
    /// A type mismatch (incomparable operands, `contains` on a non-array, `matches` on a non-string).
    TypeError(String),
}

// ============================================================================
// Evaluator.
// ============================================================================

/// Evaluate a query → the set of matching resource ids.
pub fn eval_query(q: &Query, src: &dyn EvalSource) -> Result<Vec<ResId>, EvalError> {
    match q {
        Query::Scan => Ok(src.scan()),
        Query::Where { source, pred } => {
            let ids = eval_query(source, src)?;
            let mut out = Vec::new();
            for id in ids {
                if let Some(r) = src.resource(&id) {
                    if eval_pred(pred, &r, src)? {
                        out.push(id);
                    }
                }
            }
            Ok(out)
        }
        Query::Union(..) | Query::Intersect(..) | Query::Difference(..) => {
            Err(EvalError::NotImplemented("set operations"))
        }
        Query::Traverse { .. } => Err(EvalError::NotImplemented("graph traversal")),
    }
}

/// Evaluate a predicate against the bound subject.
pub fn eval_pred(p: &Pred, subj: &Resource, src: &dyn EvalSource) -> Result<bool, EvalError> {
    Ok(match p {
        Pred::And(a, b) => eval_pred(a, subj, src)? && eval_pred(b, subj, src)?,
        Pred::Or(a, b) => eval_pred(a, subj, src)? || eval_pred(b, subj, src)?,
        Pred::Not(a) => !eval_pred(a, subj, src)?,
        Pred::Compare { field, op, value } => match resolve_field(&subj.properties, &field.0) {
            // SQL-like three-valued filtering: a missing SUBJECT field does not match (the
            // resource is excluded), rather than aborting the query. (A missing field in the
            // VALUE expression still errors — that is the value layer. Semantic flagged to Lydia.)
            None => false,
            Some(lhs) => compare(lhs, *op, &eval_value(value, subj)?)?,
        },
        Pred::In { field, set } => match resolve_field(&subj.properties, &field.0) {
            None => false,
            Some(lhs) => {
                let mut found = false;
                for item in set {
                    if json_eq(lhs, &eval_value(item, subj)?) {
                        found = true;
                        break;
                    }
                }
                found
            }
        },
        Pred::Present(f) => resolve_field(&subj.properties, &f.0).is_some(),
        Pred::Missing(f) => resolve_field(&subj.properties, &f.0).is_none(),
        Pred::Matches { field, pattern, mode } => match resolve_field(&subj.properties, &field.0) {
            None => false,
            Some(lhs) => {
                let s = lhs
                    .as_str()
                    .ok_or_else(|| EvalError::TypeError("matches on non-string".into()))?;
                match mode {
                    MatchMode::Substring => s.contains(pattern.as_str()),
                    MatchMode::Glob | MatchMode::Regex => {
                        return Err(EvalError::NotImplemented("matches glob/regex"))
                    }
                }
            }
        },
        Pred::Contains { field, value } => collection_contains(subj, field, &eval_value(value, subj)?)?,
        Pred::ContainsAny { field, values } => {
            let mut any = false;
            for v in values {
                if collection_contains(subj, field, &eval_value(v, subj)?)? {
                    any = true;
                    break;
                }
            }
            any
        }
        Pred::Excludes { field, value } => !collection_contains(subj, field, &eval_value(value, subj)?)?,
        Pred::IsKind { kind, exact } => kind_matches(&subj.kind_path, &kind.0, *exact),
        Pred::Any { source, pred } => {
            let mut any = false;
            for id in eval_query(source, src)? {
                if let Some(r) = src.resource(&id) {
                    if eval_pred(pred, &r, src)? {
                        any = true;
                        break;
                    }
                }
            }
            any
        }
        Pred::All { source, pred } => {
            let mut all = true;
            for id in eval_query(source, src)? {
                match src.resource(&id) {
                    Some(r) if eval_pred(pred, &r, src)? => {}
                    _ => {
                        all = false;
                        break;
                    }
                }
            }
            all
        }
    })
}

fn eval_value(v: &ValueExpr, subj: &Resource) -> Result<Json, EvalError> {
    match v {
        ValueExpr::Lit(j) => Ok(j.clone()),
        ValueExpr::Field(path) => resolve_field(&subj.properties, &path.0)
            .cloned()
            .ok_or_else(|| EvalError::BadField(path.0.join("."))),
    }
}

fn resolve_field<'a>(root: &'a Json, path: &[String]) -> Option<&'a Json> {
    let mut cur = root;
    for seg in path {
        cur = cur.as_object()?.get(seg)?;
    }
    Some(cur)
}

fn compare(a: &Json, op: CompareOp, b: &Json) -> Result<bool, EvalError> {
    Ok(match op {
        CompareOp::Eq => json_eq(a, b),
        CompareOp::Ne => !json_eq(a, b),
        _ => {
            let ord = cmp_values(a, b).ok_or_else(|| EvalError::TypeError("incomparable operands".into()))?;
            match op {
                CompareOp::Lt => ord == Ordering::Less,
                CompareOp::Le => ord != Ordering::Greater,
                CompareOp::Gt => ord == Ordering::Greater,
                CompareOp::Ge => ord != Ordering::Less,
                _ => unreachable!(),
            }
        }
    })
}

fn cmp_values(a: &Json, b: &Json) -> Option<Ordering> {
    if let (Some(x), Some(y)) = (a.as_f64(), b.as_f64()) {
        return x.partial_cmp(&y);
    }
    if let (Some(x), Some(y)) = (a.as_str(), b.as_str()) {
        return Some(x.cmp(y));
    }
    None
}

fn json_eq(a: &Json, b: &Json) -> bool {
    a == b
}

fn collection_contains(subj: &Resource, field: &FieldPath, val: &Json) -> Result<bool, EvalError> {
    match resolve_field(&subj.properties, &field.0) {
        None => Ok(false), // a missing collection contains nothing
        Some(f) => {
            let arr = f
                .as_array()
                .ok_or_else(|| EvalError::TypeError("contains on non-array field".into()))?;
            Ok(arr.iter().any(|e| json_eq(e, val)))
        }
    }
}

/// `is` kind test: prefix (subtype) by default, or exact. (`issue/bug` ⊑ `issue`.)
fn kind_matches(subject: &[String], kind: &[String], exact: bool) -> bool {
    if exact {
        subject == kind
    } else {
        subject.len() >= kind.len() && subject[..kind.len()] == *kind
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct TestSource {
        resources: Vec<Resource>,
    }
    impl EvalSource for TestSource {
        fn scan(&self) -> Vec<ResId> {
            self.resources.iter().map(|r| r.id.clone()).collect()
        }
        fn resource(&self, id: &ResId) -> Option<Resource> {
            self.resources.iter().find(|r| &r.id == id).cloned()
        }
    }

    fn res(id: &str, kind: &[&str], props: Json) -> Resource {
        Resource {
            id: id.into(),
            kind_path: kind.iter().map(|s| s.to_string()).collect(),
            properties: props,
        }
    }
    fn field(p: &str) -> FieldPath {
        FieldPath(p.split('.').map(|s| s.to_string()).collect())
    }
    fn kind(p: &str) -> KindPath {
        KindPath(p.split('/').map(|s| s.to_string()).collect())
    }

    fn sample() -> TestSource {
        TestSource {
            resources: vec![
                res("i1", &["bead", "issue"], json!({"status":"open","priority":0,"labels":["urgent","bug"]})),
                res("i2", &["bead", "issue", "bug"], json!({"status":"closed","priority":3,"labels":["bug"]})),
                res("i3", &["bead", "issue"], json!({"status":"open","priority":2,"owner":"alice","labels":[]})),
                res("m1", &["bead", "memory"], json!({"body":"a note"})),
            ],
        }
    }

    fn open() -> Query {
        Query::Where {
            source: Box::new(Query::Scan),
            pred: Pred::Compare { field: field("status"), op: CompareOp::Eq, value: ValueExpr::Lit(json!("open")) },
        }
    }

    #[test]
    fn scan_returns_all() {
        let s = sample();
        assert_eq!(eval_query(&Query::Scan, &s).unwrap().len(), 4);
    }

    #[test]
    fn where_equals_filters() {
        let s = sample();
        let mut got = eval_query(&open(), &s).unwrap();
        got.sort();
        assert_eq!(got, vec!["i1", "i3"]);
    }

    #[test]
    fn is_kind_prefix_vs_exact() {
        let s = sample();
        // prefix: issue + issue/bug both match "issue"
        let prefix = Query::Where {
            source: Box::new(Query::Scan),
            pred: Pred::IsKind { kind: kind("bead/issue"), exact: false },
        };
        assert_eq!(eval_query(&prefix, &s).unwrap().len(), 3);
        // exact: only the ones whose kind-path is exactly bead/issue (not bead/issue/bug)
        let exact = Query::Where {
            source: Box::new(Query::Scan),
            pred: Pred::IsKind { kind: kind("bead/issue"), exact: true },
        };
        let mut got = eval_query(&exact, &s).unwrap();
        got.sort();
        assert_eq!(got, vec!["i1", "i3"]);
    }

    #[test]
    fn boolean_and_range_with_present_guard() {
        let s = sample();
        // open AND priority <= 2 AND owner present  → only i3 (i1 has no owner)
        let q = Query::Where {
            source: Box::new(Query::Scan),
            pred: Pred::And(
                Box::new(Pred::And(
                    Box::new(Pred::Compare { field: field("status"), op: CompareOp::Eq, value: ValueExpr::Lit(json!("open")) }),
                    Box::new(Pred::Compare { field: field("priority"), op: CompareOp::Le, value: ValueExpr::Lit(json!(2)) }),
                )),
                Box::new(Pred::Present(field("owner"))),
            ),
        };
        assert_eq!(eval_query(&q, &s).unwrap(), vec!["i3"]);
    }

    #[test]
    fn contains_on_set_field() {
        let s = sample();
        let q = Query::Where {
            source: Box::new(Query::Scan),
            pred: Pred::Contains { field: field("labels"), value: ValueExpr::Lit(json!("bug")) },
        };
        let mut got = eval_query(&q, &s).unwrap();
        got.sort();
        assert_eq!(got, vec!["i1", "i2"]);
    }

    #[test]
    fn any_all_quantifiers() {
        let s = sample();
        // any issue is open?  → true
        let any_open = Pred::Any { source: Box::new(scan_issues()), pred: Box::new(is_open()) };
        assert!(eval_pred(&any_open, &s.resources[0], &s).unwrap());
        // all issues open?  → false (i2 is closed)
        let all_open = Pred::All { source: Box::new(scan_issues()), pred: Box::new(is_open()) };
        assert!(!eval_pred(&all_open, &s.resources[0], &s).unwrap());
    }

    fn scan_issues() -> Query {
        Query::Where {
            source: Box::new(Query::Scan),
            pred: Pred::IsKind { kind: kind("bead/issue"), exact: false },
        }
    }
    fn is_open() -> Pred {
        Pred::Compare { field: field("status"), op: CompareOp::Eq, value: ValueExpr::Lit(json!("open")) }
    }

    #[test]
    fn missing_subject_field_excludes_not_errors() {
        let s = sample();
        // `owner == "alice"` over a mixed collection: resources lacking `owner` are excluded
        // (SQL-like three-valued filtering), not errored. Only i3 has owner alice.
        let q = Query::Where {
            source: Box::new(Query::Scan),
            pred: Pred::Compare { field: field("owner"), op: CompareOp::Eq, value: ValueExpr::Lit(json!("alice")) },
        };
        assert_eq!(eval_query(&q, &s).unwrap(), vec!["i3"]);
    }

    #[test]
    fn deferred_ops_report_not_implemented() {
        let s = sample();
        let set_op = Query::Union(Box::new(Query::Scan), Box::new(Query::Scan));
        assert_eq!(eval_query(&set_op, &s), Err(EvalError::NotImplemented("set operations")));
        let traverse = Query::Traverse {
            source: Box::new(Query::Scan),
            edge: EdgeStep { edges: vec!["blocks".into()], direction: Direction::Outbound, depth: Depth::Exactly(1) },
        };
        assert_eq!(eval_query(&traverse, &s), Err(EvalError::NotImplemented("graph traversal")));
    }
}
