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
    /// The wire `LumenAst` JSON did not parse into the internal AST. (The ratified `LumenAst` wire
    /// form is Rachel's §66/67 lock-pass pin; until then [`parse_query`] reads a canonical internal
    /// JSON encoding — this is a malformed such encoding.)
    Parse(String),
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

// ============================================================================
// Parse seam — wire `LumenAst` JSON → internal AST.
//
// PROVISIONAL. The ratified `LumenAst` wire form is Rachel's §66/67 lock-pass pin; it is not
// frozen yet. Until it lands, [`parse_query`] reads a **canonical internal JSON** encoding of the
// AST above — self-describing, exactly one tag key per node — so eval runs end-to-end NOW. When
// the frozen node set arrives, only THIS function changes; the AST, the evaluator, and every
// `EvalSource` stay put.
//
// A backend's `evaluate(LumenAst)` delegates here:
//   let ast: serde_json::Value = serde_json::from_slice(&lumen_ast.0.0)?;  // RawJson bytes
//   let q = bdp_eval::parse_query(&ast)?;
//   let ids = bdp_eval::eval_query(&q, &self /* : EvalSource */)?;
//
// Encoding (one tag per object):
//   Query  = {"scan":{}} | {"where":{"source":Q,"pred":P}}
//          | {"union":[Q,Q]} | {"intersect":[Q,Q]} | {"difference":[Q,Q]}
//          | {"traverse":{"source":Q,"edge":E}}
//   Pred   = {"and":[P,P]} | {"or":[P,P]} | {"not":P}
//          | {"compare":{"field":F,"op":OP,"value":V}} | {"in":{"field":F,"set":[V,..]}}
//          | {"present":F} | {"missing":F}
//          | {"matches":{"field":F,"pattern":"..","mode":"substring"?}}
//          | {"contains":{"field":F,"value":V}} | {"containsAny":{"field":F,"values":[V,..]}}
//          | {"excludes":{"field":F,"value":V}} | {"isKind":{"kind":K,"exact":bool?}}
//          | {"any":{"source":Q,"pred":P}} | {"all":{"source":Q,"pred":P}}
//   V      = {"lit":<any json>} | {"field":F}
//   F      = "a.b.c" (dotted) | ["a","b","c"]        K = "bead/issue" | ["bead","issue"]
//   OP     = "eq"|"ne"|"lt"|"le"|"gt"|"ge"
//   E      = {"edges":["blocks",..],"direction":"outbound"|"inbound","depth":D}
//   D      = {"exactly":n} | {"range":[lo, hi|null]}
// ============================================================================

use serde_json::Map;

/// Parse the (decoded) wire `LumenAst` JSON into the internal [`Query`]. See the module note above:
/// PROVISIONAL canonical-internal encoding until Rachel's §66/67 wire pin; swap only this body then.
pub fn parse_query(v: &Json) -> Result<Query, EvalError> {
    let m = as_obj(v, "query")?;
    let (tag, body) = single_entry(m, "query")?;
    Ok(match tag.as_str() {
        "scan" => Query::Scan,
        "where" => {
            let b = as_obj(body, "where")?;
            Query::Where {
                source: Box::new(parse_query(field(b, "source", "where")?)?),
                pred: parse_pred(field(b, "pred", "where")?)?,
            }
        }
        "union" => {
            let (a, b) = parse_query_pair(body, "union")?;
            Query::Union(Box::new(a), Box::new(b))
        }
        "intersect" => {
            let (a, b) = parse_query_pair(body, "intersect")?;
            Query::Intersect(Box::new(a), Box::new(b))
        }
        "difference" => {
            let (a, b) = parse_query_pair(body, "difference")?;
            Query::Difference(Box::new(a), Box::new(b))
        }
        "traverse" => {
            let b = as_obj(body, "traverse")?;
            Query::Traverse {
                source: Box::new(parse_query(field(b, "source", "traverse")?)?),
                edge: parse_edge(field(b, "edge", "traverse")?)?,
            }
        }
        other => return Err(EvalError::Parse(format!("unknown query node '{other}'"))),
    })
}

fn parse_pred(v: &Json) -> Result<Pred, EvalError> {
    let m = as_obj(v, "pred")?;
    let (tag, body) = single_entry(m, "pred")?;
    Ok(match tag.as_str() {
        "and" => {
            let (a, b) = parse_pred_pair(body, "and")?;
            Pred::And(Box::new(a), Box::new(b))
        }
        "or" => {
            let (a, b) = parse_pred_pair(body, "or")?;
            Pred::Or(Box::new(a), Box::new(b))
        }
        "not" => Pred::Not(Box::new(parse_pred(body)?)),
        "compare" => {
            let b = as_obj(body, "compare")?;
            Pred::Compare {
                field: parse_field_path(field(b, "field", "compare")?)?,
                op: parse_op(field(b, "op", "compare")?)?,
                value: parse_value(field(b, "value", "compare")?)?,
            }
        }
        "in" => {
            let b = as_obj(body, "in")?;
            Pred::In {
                field: parse_field_path(field(b, "field", "in")?)?,
                set: parse_value_list(field(b, "set", "in")?)?,
            }
        }
        "present" => Pred::Present(parse_field_path(body)?),
        "missing" => Pred::Missing(parse_field_path(body)?),
        "matches" => {
            let b = as_obj(body, "matches")?;
            Pred::Matches {
                field: parse_field_path(field(b, "field", "matches")?)?,
                pattern: as_string(field(b, "pattern", "matches")?, "matches.pattern")?,
                mode: parse_mode(b.get("mode"))?,
            }
        }
        "contains" => {
            let b = as_obj(body, "contains")?;
            Pred::Contains {
                field: parse_field_path(field(b, "field", "contains")?)?,
                value: parse_value(field(b, "value", "contains")?)?,
            }
        }
        "containsAny" => {
            let b = as_obj(body, "containsAny")?;
            Pred::ContainsAny {
                field: parse_field_path(field(b, "field", "containsAny")?)?,
                values: parse_value_list(field(b, "values", "containsAny")?)?,
            }
        }
        "excludes" => {
            let b = as_obj(body, "excludes")?;
            Pred::Excludes {
                field: parse_field_path(field(b, "field", "excludes")?)?,
                value: parse_value(field(b, "value", "excludes")?)?,
            }
        }
        "isKind" => {
            let b = as_obj(body, "isKind")?;
            Pred::IsKind {
                kind: parse_kind_path(field(b, "kind", "isKind")?)?,
                exact: b.get("exact").and_then(Json::as_bool).unwrap_or(false),
            }
        }
        "any" => {
            let b = as_obj(body, "any")?;
            Pred::Any {
                source: Box::new(parse_query(field(b, "source", "any")?)?),
                pred: Box::new(parse_pred(field(b, "pred", "any")?)?),
            }
        }
        "all" => {
            let b = as_obj(body, "all")?;
            Pred::All {
                source: Box::new(parse_query(field(b, "source", "all")?)?),
                pred: Box::new(parse_pred(field(b, "pred", "all")?)?),
            }
        }
        other => return Err(EvalError::Parse(format!("unknown pred node '{other}'"))),
    })
}

fn parse_value(v: &Json) -> Result<ValueExpr, EvalError> {
    let m = as_obj(v, "value")?;
    let (tag, body) = single_entry(m, "value")?;
    Ok(match tag.as_str() {
        "lit" => ValueExpr::Lit(body.clone()),
        "field" => ValueExpr::Field(parse_field_path(body)?),
        other => return Err(EvalError::Parse(format!("value: unknown '{other}'"))),
    })
}

fn parse_value_list(v: &Json) -> Result<Vec<ValueExpr>, EvalError> {
    v.as_array()
        .ok_or_else(|| EvalError::Parse("expected an array of values".into()))?
        .iter()
        .map(parse_value)
        .collect()
}

fn parse_query_pair(v: &Json, what: &str) -> Result<(Query, Query), EvalError> {
    let a = v.as_array().ok_or_else(|| EvalError::Parse(format!("{what}: expected [left, right]")))?;
    if a.len() != 2 {
        return Err(EvalError::Parse(format!("{what}: expected 2 elements")));
    }
    Ok((parse_query(&a[0])?, parse_query(&a[1])?))
}

fn parse_pred_pair(v: &Json, what: &str) -> Result<(Pred, Pred), EvalError> {
    let a = v.as_array().ok_or_else(|| EvalError::Parse(format!("{what}: expected [a, b]")))?;
    if a.len() != 2 {
        return Err(EvalError::Parse(format!("{what}: expected 2 elements")));
    }
    Ok((parse_pred(&a[0])?, parse_pred(&a[1])?))
}

fn parse_field_path(v: &Json) -> Result<FieldPath, EvalError> {
    Ok(FieldPath(parse_path(v, '.', "field")?))
}

fn parse_kind_path(v: &Json) -> Result<KindPath, EvalError> {
    Ok(KindPath(parse_path(v, '/', "kind")?))
}

/// A path is a `sep`-joined string or an array of string segments.
fn parse_path(v: &Json, sep: char, what: &str) -> Result<Vec<String>, EvalError> {
    if let Some(s) = v.as_str() {
        return Ok(s.split(sep).map(str::to_string).collect());
    }
    if let Some(a) = v.as_array() {
        return a.iter().map(|e| as_string(e, what)).collect();
    }
    Err(EvalError::Parse(format!("{what}: expected a string or array")))
}

fn parse_op(v: &Json) -> Result<CompareOp, EvalError> {
    Ok(match as_string(v, "op")?.as_str() {
        "eq" => CompareOp::Eq,
        "ne" => CompareOp::Ne,
        "lt" => CompareOp::Lt,
        "le" => CompareOp::Le,
        "gt" => CompareOp::Gt,
        "ge" => CompareOp::Ge,
        other => return Err(EvalError::Parse(format!("unknown op '{other}'"))),
    })
}

fn parse_mode(v: Option<&Json>) -> Result<MatchMode, EvalError> {
    match v {
        None => Ok(MatchMode::Substring),
        Some(j) => Ok(match as_string(j, "mode")?.as_str() {
            "substring" => MatchMode::Substring,
            "glob" => MatchMode::Glob,
            "regex" => MatchMode::Regex,
            other => return Err(EvalError::Parse(format!("unknown match mode '{other}'"))),
        }),
    }
}

fn parse_edge(v: &Json) -> Result<EdgeStep, EvalError> {
    let m = as_obj(v, "edge")?;
    let edges = field(m, "edges", "edge")?
        .as_array()
        .ok_or_else(|| EvalError::Parse("edge.edges: expected an array".into()))?
        .iter()
        .map(|e| as_string(e, "edge.edges[]"))
        .collect::<Result<Vec<_>, _>>()?;
    let direction = match as_string(field(m, "direction", "edge")?, "edge.direction")?.as_str() {
        "outbound" => Direction::Outbound,
        "inbound" => Direction::Inbound,
        other => return Err(EvalError::Parse(format!("edge.direction '{other}'"))),
    };
    let dm = as_obj(field(m, "depth", "edge")?, "edge.depth")?;
    let (dtag, dbody) = single_entry(dm, "edge.depth")?;
    let depth = match dtag.as_str() {
        "exactly" => Depth::Exactly(as_u32(dbody, "depth.exactly")?),
        "range" => {
            let a = dbody
                .as_array()
                .ok_or_else(|| EvalError::Parse("depth.range: expected [lo, hi|null]".into()))?;
            if a.len() != 2 {
                return Err(EvalError::Parse("depth.range: expected 2 elements".into()));
            }
            let lo = as_u32(&a[0], "depth.range.lo")?;
            let hi = if a[1].is_null() { None } else { Some(as_u32(&a[1], "depth.range.hi")?) };
            Depth::Range(lo, hi)
        }
        other => return Err(EvalError::Parse(format!("depth '{other}'"))),
    };
    Ok(EdgeStep { edges, direction, depth })
}

// ---- small decode helpers ----

fn as_obj<'a>(v: &'a Json, what: &str) -> Result<&'a Map<String, Json>, EvalError> {
    v.as_object().ok_or_else(|| EvalError::Parse(format!("{what}: expected an object")))
}

fn single_entry<'a>(m: &'a Map<String, Json>, what: &str) -> Result<(&'a String, &'a Json), EvalError> {
    if m.len() != 1 {
        return Err(EvalError::Parse(format!("{what}: expected exactly one tag, got {}", m.len())));
    }
    Ok(m.iter().next().unwrap())
}

fn field<'a>(m: &'a Map<String, Json>, key: &str, what: &str) -> Result<&'a Json, EvalError> {
    m.get(key).ok_or_else(|| EvalError::Parse(format!("{what}: missing '{key}'")))
}

fn as_string(v: &Json, what: &str) -> Result<String, EvalError> {
    v.as_str().map(str::to_string).ok_or_else(|| EvalError::Parse(format!("{what}: expected a string")))
}

fn as_u32(v: &Json, what: &str) -> Result<u32, EvalError> {
    v.as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| EvalError::Parse(format!("{what}: expected a u32")))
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

    // ---- parse seam (provisional canonical-internal wire) ----

    #[test]
    fn parse_then_eval_end_to_end() {
        // The wire form a backend's `evaluate(LumenAst)` would receive, parsed then run.
        let wire = json!({
            "where": {
                "source": {"scan": {}},
                "pred": {"compare": {"field": "status", "op": "eq", "value": {"lit": "open"}}}
            }
        });
        let q = parse_query(&wire).unwrap();
        let mut got = eval_query(&q, &sample()).unwrap();
        got.sort();
        assert_eq!(got, vec!["i1", "i3"]);
    }

    #[test]
    fn parse_nested_boolean_kind_and_quantifier() {
        // isKind(prefix) AND (priority <= 2 OR NOT present owner), over dotted + array paths.
        let wire = json!({
            "where": {
                "source": {"scan": {}},
                "pred": {"and": [
                    {"isKind": {"kind": "bead/issue", "exact": false}},
                    {"or": [
                        {"compare": {"field": ["priority"], "op": "le", "value": {"lit": 2}}},
                        {"not": {"present": "owner"}}
                    ]}
                ]}
            }
        });
        let q = parse_query(&wire).unwrap();
        let mut got = eval_query(&q, &sample()).unwrap();
        got.sort();
        // i1 (prio 0), i2 is bug⊑issue but prio 3 and no owner → matches via NOT present owner,
        // i3 (prio 2). m1 is not an issue.
        assert_eq!(got, vec!["i1", "i2", "i3"]);
    }

    #[test]
    fn parse_contains_and_in() {
        let contains = parse_query(&json!({
            "where": {"source": {"scan": {}},
                      "pred": {"contains": {"field": "labels", "value": {"lit": "bug"}}}}
        }))
        .unwrap();
        let mut got = eval_query(&contains, &sample()).unwrap();
        got.sort();
        assert_eq!(got, vec!["i1", "i2"]);

        let in_set = parse_query(&json!({
            "where": {"source": {"scan": {}},
                      "pred": {"in": {"field": "status", "set": [{"lit": "closed"}]}}}
        }))
        .unwrap();
        assert_eq!(eval_query(&in_set, &sample()).unwrap(), vec!["i2"]);
    }

    #[test]
    fn parse_rejects_malformed() {
        assert!(matches!(parse_query(&json!("scan")), Err(EvalError::Parse(_))));
        assert!(matches!(parse_query(&json!({})), Err(EvalError::Parse(_))));
        assert!(matches!(
            parse_query(&json!({"scan": {}, "where": {}})),
            Err(EvalError::Parse(_))
        ));
        assert!(matches!(parse_query(&json!({"frobnicate": {}})), Err(EvalError::Parse(_))));
        assert!(matches!(
            parse_query(&json!({"where": {"source": {"scan": {}},
                "pred": {"compare": {"field": "x", "op": "WAT", "value": {"lit": 1}}}}})),
            Err(EvalError::Parse(_))
        ));
    }

    #[test]
    fn parse_graph_traverse_shape() {
        // The deferred graph node still parses (so it reaches eval's NotImplemented, not a parse error).
        let q = parse_query(&json!({
            "traverse": {
                "source": {"scan": {}},
                "edge": {"edges": ["blocks"], "direction": "outbound", "depth": {"range": [1, null]}}
            }
        }))
        .unwrap();
        assert_eq!(eval_query(&q, &sample()), Err(EvalError::NotImplemented("graph traversal")));
    }
}
