//! The **stdlib pack** — the pack-agnostic standard library over any `InMemScope`: `query`/`count`
//! (filter the corpus by a `QueryExpr`), `search` (a lexical floor), `graph` (cycle-safe BFS over
//! reified relationship resources), and `batch` (non-atomic fan-out of other ops).
//!
//! **Wire shapes (Lydia pin, commit 24/N).**
//!   - `FieldPath` is a root-addressed **segment ARRAY**, not a dotted string: `["body","status"]`,
//!     `["metadata","x"]`, `["type"]`. The first segment selects the root member (body→properties,
//!     metadata, type, id); the array disambiguates a key that itself contains a dot. This is the
//!     same language `list`'s `where` uses, so query and list share one filter vocabulary.
//!   - Every discriminated union is **internally tagged** by a `kind` field whose value is the arm
//!     name (kebab-case) — the Outcome/ChangeEvent convention, made general:
//!       `ListCondition` = `{"kind":"compare","field":["body","status"],"op":"eq","value":…}`,
//!       `{"kind":"isType","type":"issue/bug","match":"prefix"}`, `{"kind":"matches",…}`, …
//!       `QueryExpr`     = `{"kind":"all","of":[…]}` · `{"kind":"any","of":[…]}` ·
//!       `{"kind":"not","expr":…}` · `{"kind":"cond","condition":<ListCondition>}` ·
//!       `{"kind":"via","edge":…,"direction":"out"|"in"}` (via is OFF first-cut).
//!     A degenerate flat `where` — a bare JSON array of conditions — is read as
//!     `all-of(cond(c) …)`.
//!   - `isType` carries `match: "exact" | "prefix"` (default `"prefix"`).
//!
//! **Decoupling.** `dispatch` serves the four read ops directly on the scope and returns a JSON
//! outcome (`{"kind":"success",…}`) or a [`StdFault`] (an RFC 9457 Problem). `batch` must invoke
//! arbitrary *other* pack ops, whose router lives in the server, so this crate exposes only the
//! batch SEMANTICS — [`parse_batch`] (shape + `maxBatch` + the `atomic:true` forward-fault) and
//! [`batch_reply`] (per-item Outcome assembly) — and the server drives the fan-out loop.

use serde_json::{json, Map, Value};

use bdp_inmem::InMemScope;
use bdp_primitives as p;
use bdp_primitives::BdpScope;
use bdp_protocol::wire::{WireProvenance, WireResourceId};

// ---- service bounds (advertised in `stdlib_pack().limits`) -----------------------

/// Max graph traversal depth (`graph-depth-exceeded` beyond it).
pub const MAX_GRAPH_DEPTH: u32 = 32;
/// Max items in one `batch` (`limit-exceeded` beyond it).
pub const MAX_BATCH: usize = 100;
/// The service page bound for `source<T>` reads (`query`/`list`) — shared with the advertised
/// `ListCaps.maxLimit` so the server's windowing and discovery agree (pin 26/N).
pub const MAX_LIMIT: usize = bdp_primitives::DEFAULT_MAX_LIMIT as usize;

/// The intrinsic stdlib operation paths, addressed by `call`-by-path (mirrors `issue/*`).
pub const OP_PATHS: &[&str] = &[
    "stdlib/query", "stdlib/count", "stdlib/search", "stdlib/graph", "stdlib/batch",
];

/// The READ ops `dispatch` serves (everything in [`OP_PATHS`] except the `batch` fan-out).
pub const READ_OPS: &[&str] = &["stdlib/query", "stdlib/count", "stdlib/search", "stdlib/graph"];

// ---- dispatch result ------------------------------------------------------------

/// A faulted call — an RFC 9457 Problem with the HTTP status its code maps to (the operation did
/// not run, or hit a service bound).
#[derive(Debug, Clone)]
pub struct StdFault {
    pub status: u16,
    pub problem: Value,
}

impl StdFault {
    fn new(status: u16, code: &str, detail: impl Into<String>) -> Self {
        let detail = detail.into();
        StdFault {
            status,
            problem: json!({
                "type": format!("https://bdp.dev/problems/{code}"),
                "title": detail, "status": status, "code": code, "retry": "never", "detail": detail,
            }),
        }
    }
}

/// The settled result of a stdlib read op: a `Reply.outcome` (already `{"kind":…}`-tagged) plus the
/// HTTP status, or a pre-/in-dispatch [`StdFault`]. The server wraps `outcome` into the `Reply`
/// envelope (threading `causedBy`), exactly as it does for the issue pack.
#[derive(Debug, Clone)]
pub enum StdResult {
    Reply { status: u16, outcome: Value },
    Fault(StdFault),
}

impl From<StdFault> for StdResult {
    fn from(f: StdFault) -> Self {
        StdResult::Fault(f)
    }
}

fn success(value: Value) -> StdResult {
    StdResult::Reply { status: 200, outcome: json!({ "kind": "success", "value": value }) }
}

// ---- dispatch -------------------------------------------------------------------

/// Dispatch a stdlib READ op (`stdlib/query|count|search|graph`) over `scope`. `args` is the
/// `{argName: value}` map lowered from `Request.arguments`. `stdlib/batch` is NOT handled here (it
/// needs the server's cross-pack router — see [`parse_batch`]); an unknown path faults.
pub async fn dispatch(scope: &InMemScope, op: &str, args: &Map<String, Value>) -> StdResult {
    match op {
        "stdlib/query" => op_query(scope, args).await,
        "stdlib/count" => op_count(scope, args).await,
        "stdlib/search" => op_search(scope, args).await,
        "stdlib/graph" => op_graph(scope, args).await,
        "stdlib/batch" => StdFault::new(400, "bad-request",
            "stdlib/batch is a fan-out op — route it through the server's batch runner, not dispatch").into(),
        other => StdFault::new(404, "operation-not-found", format!("unknown stdlib operation '{other}'")).into(),
    }
}

// ---- the corpus -----------------------------------------------------------------

/// One current resource, loaded for evaluation + rep-building.
struct Res {
    id: String,
    kind: String,
    props: Value,
    meta: Value,
    rep: p::Representation,
}

/// Load every current (live, head-not-tombstone) resource in the scope. A scan — fine for play.
/// Uses `get` (not the sync `current_resource`) so `metadata` and the full envelope are available
/// for `["metadata",…]` predicates and faithful `rep<Resource>` output.
async fn load_corpus(scope: &InMemScope) -> Vec<Res> {
    let mut out = Vec::new();
    for id in scope.current_ids() {
        let rid = p::ResourceId::head(p::Scope::This, p::Id(std::sync::Arc::from(id.as_str())));
        if let Ok(res) = scope.get(&rid, None).await {
            if let Some(rep) = res.value {
                if let p::Representation::Bead { kind, properties, metadata, .. } = &rep {
                    out.push(Res {
                        id: id.clone(),
                        kind: kind.0.to_string(),
                        props: parse_obj(&properties.0),
                        meta: parse_obj(&metadata.0),
                        rep,
                    });
                }
            }
        }
    }
    out
}

fn parse_obj(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap_or_else(|_| json!({}))
}

/// Build a `rep<Resource>` JSON envelope from a backend `Representation` (the pack-agnostic floor —
/// no issue computed fields folded in; `list`/`query` parity is the same floor Lydia pinned).
fn rep_json(rep: &p::Representation) -> Value {
    match rep {
        p::Representation::Bead { id, kind, r#type, created_at, properties, metadata, provenance } => {
            let mut o = Map::new();
            o.insert("id".into(), serde_json::to_value(WireResourceId::from_trait(id)).unwrap());
            if !r#type.id.0.is_empty() {
                o.insert("authority".into(), serde_json::to_value(WireResourceId::from_trait(r#type)).unwrap());
            }
            o.insert("type".into(), json!(kind.0.to_string()));
            o.insert("body".into(), parse_obj(&properties.0));
            o.insert("metadata".into(), parse_obj(&metadata.0));
            o.insert("provenance".into(), serde_json::to_value(WireProvenance::from_trait(provenance)).unwrap());
            o.insert("createdAt".into(), json!(created_at.0.to_string()));
            o.insert("storageClass".into(), json!({ "ephemeral": {} }));
            Value::Object(o)
        }
        other => json!({
            "id": serde_json::to_value(WireResourceId::from_trait(other.id())).unwrap(),
            "type": "unknown", "body": Value::Null,
        }),
    }
}

// ---- query / count --------------------------------------------------------------

async fn op_query(scope: &InMemScope, args: &Map<String, Value>) -> StdResult {
    let type_filter = args.get("type").and_then(Value::as_str);
    let limit = args.get("limit").and_then(as_usize);
    let cursor = args.get("cursor").and_then(Value::as_str);
    let where_ = args.get("where");
    // corpus is id-sorted (current_ids sorts), so matches are too — stable cursor order.
    let corpus = load_corpus(scope).await;
    let mut matches: Vec<(String, Value)> = Vec::new();
    for r in &corpus {
        if let Some(t) = type_filter {
            if !kind_prefix(&r.kind, t, false) { continue; }
        }
        let keep = match where_ {
            Some(w) => match eval_where(w, r) { Ok(b) => b, Err(f) => return f.into() },
            None => true,
        };
        if keep {
            matches.push((r.id.clone(), rep_json(&r.rep)));
        }
    }
    success(page_window(matches, cursor, limit, MAX_LIMIT))
}

/// Window a sorted `(id, rep)` sequence into a `Page` — the canonical read envelope (pin 26/N; core's
/// `Page { items:[rep<T>], cursor, head? }`). `cursor` resumes strictly AFTER its value (exclusive,
/// opaque = the last emitted id, stable because ids sort). With `limit` absent, up to `max_limit`
/// items; present → `min(limit, max_limit)`. `head` is true when the window reaches the end.
pub fn page_window(sorted: Vec<(String, Value)>, cursor: Option<&str>, limit: Option<usize>, max_limit: usize) -> Value {
    let eff = limit.map(|n| n.min(max_limit)).unwrap_or(max_limit);
    let start = match cursor {
        Some(c) => sorted.iter().position(|(id, _)| id.as_str() > c).unwrap_or(sorted.len()),
        None => 0,
    };
    let rest = &sorted[start..];
    let take = eff.min(rest.len());
    let items: Vec<Value> = rest[..take].iter().map(|(_, rep)| rep.clone()).collect();
    let has_more = rest.len() > take;
    // next cursor = the LAST EMITTED id (resume strictly after it); null once caught up.
    let next = if has_more && take > 0 { Some(rest[take - 1].0.clone()) } else { None };
    json!({ "items": items, "cursor": next, "head": !has_more })
}

async fn op_count(scope: &InMemScope, args: &Map<String, Value>) -> StdResult {
    let type_filter = args.get("type").and_then(Value::as_str);
    let where_ = args.get("where");
    let corpus = load_corpus(scope).await;
    let mut n: u64 = 0;
    for r in &corpus {
        if let Some(t) = type_filter {
            if !kind_prefix(&r.kind, t, false) { continue; }
        }
        let keep = match where_ {
            Some(w) => match eval_where(w, r) { Ok(b) => b, Err(f) => return f.into() },
            None => true,
        };
        if keep { n += 1; }
    }
    // count → a small Resource `{count}` (the `[rep<Resource>]`/scalar floor; cursor-count later).
    success(json!({ "count": n }))
}

// ---- search (lexical floor) -----------------------------------------------------

async fn op_search(scope: &InMemScope, args: &Map<String, Value>) -> StdResult {
    let mode = args.get("mode").and_then(Value::as_str).unwrap_or("lexical");
    if mode != "lexical" {
        return StdFault::new(422, "search-mode-unsupported",
            format!("search mode '{mode}' is not supported (searchModes: [\"lexical\"])")).into();
    }
    let query = args.get("query").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let type_filter = args.get("type").and_then(Value::as_str);
    let limit = args.get("limit").and_then(as_usize);
    if query.is_empty() {
        return success(Value::Array(vec![]));
    }
    let needle = query.to_lowercase();
    let corpus = load_corpus(scope).await;
    let mut hits: Vec<(f64, Value)> = Vec::new();
    for r in &corpus {
        if let Some(t) = type_filter {
            if !kind_prefix(&r.kind, t, false) { continue; }
        }
        let text = searchable_text(r);
        let score = count_occurrences(&text.to_lowercase(), &needle) as f64;
        if score > 0.0 {
            let hit = json!({
                "resource": rep_json(&r.rep),
                "score": score,
                "snippet": snippet_around(&text, &needle),
            });
            hits.push((score, hit));
        }
    }
    // rank by score desc, then stable by id (corpus is id-sorted).
    hits.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut out: Vec<Value> = hits.into_iter().map(|(_, h)| h).collect();
    if let Some(n) = limit { out.truncate(n); }
    success(Value::Array(out))
}

/// The searchable text of a resource: id + kind + every string leaf in its body (space-joined),
/// giving readable snippets and a simple term-frequency score.
fn searchable_text(r: &Res) -> String {
    let mut parts = vec![r.id.clone(), r.kind.clone()];
    collect_strings(&r.props, &mut parts);
    parts.join(" ")
}

fn collect_strings(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Array(a) => a.iter().for_each(|e| collect_strings(e, out)),
        Value::Object(m) => m.values().for_each(|e| collect_strings(e, out)),
        _ => {}
    }
}

fn count_occurrences(hay: &str, needle: &str) -> usize {
    if needle.is_empty() { return 0; }
    let mut n = 0;
    let mut i = 0;
    while let Some(pos) = hay[i..].find(needle) {
        n += 1;
        i += pos + needle.len();
    }
    n
}

/// A readable window around the first match (case-insensitive), ~30 chars either side on char
/// boundaries.
fn snippet_around(text: &str, needle: &str) -> String {
    let lower = text.to_lowercase();
    let Some(byte_pos) = lower.find(needle) else { return String::new() };
    let chars: Vec<char> = text.chars().collect();
    // map the byte position in `lower` to a char index (lowercasing is 1:1 for ascii; close enough).
    let char_at = text[..byte_pos.min(text.len())].chars().count();
    let start = char_at.saturating_sub(30);
    let end = (char_at + needle.chars().count() + 30).min(chars.len());
    let mut s: String = chars[start..end].iter().collect();
    if start > 0 { s.insert_str(0, "…"); }
    if end < chars.len() { s.push('…'); }
    s
}

// ---- graph (cycle-safe BFS over reified relationship resources) -----------------

async fn op_graph(scope: &InMemScope, args: &Map<String, Value>) -> StdResult {
    let Some(root) = args.get("root").and_then(ref_id) else {
        return StdFault::new(400, "bad-request", "graph requires a `root` ref").into();
    };
    let edge_filter = args.get("edge").and_then(Value::as_str);
    let direction = args.get("direction").and_then(Value::as_str).unwrap_or("out");
    if !matches!(direction, "out" | "in" | "both") {
        return StdFault::new(400, "bad-request",
            format!("graph `direction` must be out|in|both, got '{direction}'")).into();
    }
    let requested_depth = args.get("depth").and_then(as_u32);
    if let Some(d) = requested_depth {
        if d > MAX_GRAPH_DEPTH {
            return StdFault::new(422, "graph-depth-exceeded",
                format!("requested depth {d} exceeds maxGraphDepth {MAX_GRAPH_DEPTH}")).into();
        }
    }
    let max_depth = requested_depth.unwrap_or(MAX_GRAPH_DEPTH);

    let corpus = load_corpus(scope).await;
    // reps by id (for node output) and the reified edges: any resource with body.source.id AND
    // body.target.id is an edge source→target, typed by its kind, carrying its own id as `edge`.
    let mut reps: std::collections::HashMap<&str, &p::Representation> = std::collections::HashMap::new();
    let mut edges: Vec<GEdge> = Vec::new();
    for r in &corpus {
        reps.insert(r.id.as_str(), &r.rep);
        if let (Some(s), Some(t)) = (ref_at(&r.props, "source"), ref_at(&r.props, "target")) {
            if edge_filter.map(|f| kind_prefix(&r.kind, f, false)).unwrap_or(true) {
                edges.push(GEdge { id: r.id.clone(), kind: r.kind.clone(), source: s, target: t });
            }
        }
    }
    if !reps.contains_key(root.as_str()) {
        return StdFault::new(404, "not-found", format!("graph root '{root}' not found")).into();
    }

    // BFS with a per-node first-discovery depth; cycle-safe via the visited map.
    let mut depth_of: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    depth_of.insert(root.clone(), 0);
    let mut used_edges: Vec<&GEdge> = Vec::new();
    let mut seen_edge: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut frontier = vec![root.clone()];
    let mut d = 0u32;
    while !frontier.is_empty() && d < max_depth {
        let mut next = Vec::new();
        for node in &frontier {
            for e in &edges {
                for nbr in e.neighbors(node, direction) {
                    if seen_edge.insert(e.id.as_str()) {
                        used_edges.push(e);
                    }
                    if !depth_of.contains_key(nbr) {
                        depth_of.insert(nbr.to_string(), d + 1);
                        next.push(nbr.to_string());
                    }
                }
            }
        }
        frontier = next;
        d += 1;
    }

    // nodes: every discovered id that resolves to a resource, with its depth (id-sorted, stable).
    let mut node_ids: Vec<(&String, &u32)> = depth_of.iter().collect();
    node_ids.sort_by(|a, b| a.0.cmp(b.0));
    let nodes: Vec<Value> = node_ids.iter()
        .filter_map(|(id, depth)| reps.get(id.as_str()).map(|rep| json!({
            "resource": rep_json(rep), "depth": **depth,
        })))
        .collect();
    let mut edge_vals: Vec<Value> = used_edges.iter()
        .map(|e| json!({ "edge": e.id, "type": e.kind, "source": e.source, "target": e.target }))
        .collect();
    edge_vals.sort_by(|a, b| a["edge"].as_str().cmp(&b["edge"].as_str()));

    success(json!({ "root": root, "nodes": nodes, "edges": edge_vals }))
}

struct GEdge {
    id: String,
    kind: String,
    source: String,
    target: String,
}

impl GEdge {
    /// The neighbor(s) this edge yields when expanding `node` in `direction`.
    fn neighbors(&self, node: &str, direction: &str) -> Vec<&str> {
        let mut out = Vec::new();
        if (direction == "out" || direction == "both") && self.source == node {
            out.push(self.target.as_str());
        }
        if (direction == "in" || direction == "both") && self.target == node {
            out.push(self.source.as_str());
        }
        out
    }
}

/// A ref property's id: `body.<name>` is `{"id":…}` → the id string.
fn ref_at(props: &Value, name: &str) -> Option<String> {
    props.get(name).and_then(|v| v.get("id")).and_then(Value::as_str).map(str::to_string)
}

// ---- batch (parsed + assembled here; the server drives the fan-out) -------------

/// One parsed batch item: an op path + its `{argName: value}` map. The subject/target resource
/// rides in `arguments` as a named value (uniform with `call`'s `Request.arguments`) — pin 25/N
/// dropped a separate `target` field, so the router needs no "which arg is the target" knowledge.
#[derive(Debug, Clone)]
pub struct BatchCall {
    pub id: String,
    pub op: String,
    pub args: Map<String, Value>,
}

/// Validate + parse a `stdlib/batch` request. Enforces the `maxBatch` bound and the `atomic:true`
/// forward-fault (`atomic-unsupported`), and lowers `items[*].arguments` (`[{name,value}]`) into
/// per-item arg maps. The server runs each `BatchCall` through its own cross-pack router and
/// assembles the reply with [`batch_reply`] — non-atomic: a per-item failure does not abort the
/// rest.
pub fn parse_batch(args: &Map<String, Value>) -> Result<Vec<BatchCall>, StdFault> {
    if args.get("atomic").and_then(Value::as_bool).unwrap_or(false) {
        return Err(StdFault::new(422, "atomic-unsupported",
            "atomic batch is not supported yet — submit atomic:false (per-item outcomes)"));
    }
    let items = args.get("items").and_then(Value::as_array)
        .ok_or_else(|| StdFault::new(400, "bad-request", "batch requires an `items` array"))?;
    if items.len() > MAX_BATCH {
        // core's `limit-exceeded` (422) is THE code for exceeding a static capability bound,
        // explicitly naming maxBatch (pin 25/N) — reuse it, don't mint a batch-specific variant.
        return Err(StdFault::new(422, "limit-exceeded",
            format!("batch of {} items exceeds maxBatch {MAX_BATCH}", items.len())));
    }
    let mut out = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let id = item.get("id").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| i.to_string());
        let op = item.get("op").and_then(Value::as_str)
            .ok_or_else(|| StdFault::new(400, "bad-request", format!("batch item {i} is missing `op`")))?
            .to_string();
        let mut amap = Map::new();
        if let Some(arr) = item.get("arguments").and_then(Value::as_array) {
            for a in arr {
                if let (Some(name), Some(val)) = (a.get("name").and_then(Value::as_str), a.get("value")) {
                    amap.insert(name.to_string(), val.clone());
                }
            }
        }
        out.push(BatchCall { id, op, args: amap });
    }
    Ok(out)
}

/// Assemble the `batch` success outcome from each item's `(id, outcome)` — `outcome` is the
/// `{"kind":…}`-tagged Outcome the server's router produced for that item.
pub fn batch_reply(results: Vec<(String, Value)>) -> Value {
    let arr: Vec<Value> = results.into_iter()
        .map(|(id, outcome)| json!({ "id": id, "outcome": outcome }))
        .collect();
    json!({ "kind": "success", "value": arr })
}

// ---- QueryExpr / ListCondition evaluation ---------------------------------------

/// Evaluate a `where` argument against a resource. Accepts a `QueryExpr` object (internally tagged
/// by `kind`) OR a degenerate flat array of `ListCondition`s (read as `all-of(cond …)`).
fn eval_where(where_: &Value, r: &Res) -> Result<bool, StdFault> {
    match where_ {
        Value::Array(conds) => {
            for c in conds {
                if !eval_cond(c, r)? { return Ok(false); }
            }
            Ok(true)
        }
        Value::Object(_) => eval_query(where_, r),
        _ => Err(StdFault::new(400, "bad-request", "`where` must be a QueryExpr object or a condition array")),
    }
}

fn eval_query(expr: &Value, r: &Res) -> Result<bool, StdFault> {
    let kind = expr.get("kind").and_then(Value::as_str)
        .ok_or_else(|| StdFault::new(400, "bad-request", "QueryExpr is missing its `kind` discriminator"))?;
    match kind {
        "all" => {
            for e in query_of(expr)? {
                if !eval_query(e, r)? { return Ok(false); }
            }
            Ok(true)
        }
        "any" => {
            for e in query_of(expr)? {
                if eval_query(e, r)? { return Ok(true); }
            }
            Ok(false)
        }
        "not" => {
            let inner = expr.get("expr")
                .ok_or_else(|| StdFault::new(400, "bad-request", "`not` requires an `expr`"))?;
            Ok(!eval_query(inner, r)?)
        }
        "cond" => {
            let c = expr.get("condition")
                .ok_or_else(|| StdFault::new(400, "bad-request", "`cond` requires a `condition`"))?;
            eval_cond(c, r)
        }
        "via" => Err(StdFault::new(422, "query-capability-unsupported",
            "`via` edge-dereference is not supported first-cut (via:false)")),
        other => Err(StdFault::new(400, "bad-request", format!("unknown QueryExpr kind '{other}'"))),
    }
}

fn query_of(expr: &Value) -> Result<&Vec<Value>, StdFault> {
    expr.get("of").and_then(Value::as_array)
        .ok_or_else(|| StdFault::new(400, "bad-request", "`all`/`any` require an `of` array"))
}

fn eval_cond(c: &Value, r: &Res) -> Result<bool, StdFault> {
    let kind = c.get("kind").and_then(Value::as_str)
        .ok_or_else(|| StdFault::new(400, "bad-request", "ListCondition is missing its `kind` discriminator"))?;
    match kind {
        "compare" => {
            let field = field_path(c)?;
            let op = c.get("op").and_then(Value::as_str).unwrap_or("eq");
            let lhs = match field_value(r, &field).and_then(|v| text_of(&v)) {
                Some(t) => t,
                None => return Ok(false), // null/absent LHS → unmatched (SQL-null semantics, as list)
            };
            let value = c.get("value").unwrap_or(&Value::Null);
            Ok(match op {
                "eq" => lhs == text_of(value).unwrap_or_default(),
                "ne" => lhs != text_of(value).unwrap_or_default(),
                "lt" => lhs < text_of(value).unwrap_or_default(),
                "le" => lhs <= text_of(value).unwrap_or_default(),
                "gt" => lhs > text_of(value).unwrap_or_default(),
                "ge" => lhs >= text_of(value).unwrap_or_default(),
                "in" => value.as_array().map(|a| a.iter().any(|e| text_of(e).as_deref() == Some(lhs.as_str()))).unwrap_or(false),
                other => return Err(StdFault::new(400, "bad-request", format!("unknown compare op '{other}'"))),
            })
        }
        "matches" => {
            let field = field_path(c)?;
            let pattern = c.get("pattern").and_then(Value::as_str).unwrap_or("");
            let using = c.get("using").and_then(Value::as_str).unwrap_or("substring");
            let lhs = match field_value(r, &field).and_then(|v| text_of(&v)) {
                Some(t) => t,
                None => return Ok(false),
            };
            match using {
                "substring" => Ok(lhs.to_lowercase().contains(&pattern.to_lowercase())),
                "glob" => Ok(glob_match(&pattern.to_lowercase(), &lhs.to_lowercase())),
                "regex" => match regex::Regex::new(pattern) {
                    Ok(re) => Ok(re.is_match(&lhs)), // case-sensitive; callers use (?i) to fold
                    Err(e) => Err(StdFault::new(400, "bad-request", format!("invalid regex pattern: {e}"))),
                },
                other => Err(StdFault::new(422, "match-mode-unsupported",
                    format!("match mode '{other}' is not offered (matchModes: substring|glob|regex)"))),
            }
        }
        "has" => {
            let field = field_path(c)?;
            Ok(matches!(field_value(r, &field).and_then(|v| text_of(&v)), Some(t) if !t.is_empty()))
        }
        "missing" => {
            let field = field_path(c)?;
            Ok(field_value(r, &field).and_then(|v| text_of(&v)).is_none())
        }
        "contains" => {
            let field = field_path(c)?;
            let value = c.get("value").unwrap_or(&Value::Null);
            Ok(array_at(r, &field).map(|a| a.iter().any(|e| e == value)).unwrap_or(false))
        }
        "containsAny" => {
            let field = field_path(c)?;
            let wanted = c.get("value").and_then(Value::as_array).cloned().unwrap_or_default();
            Ok(array_at(r, &field).map(|a| a.iter().any(|e| wanted.contains(e))).unwrap_or(false))
        }
        "excludes" => {
            let field = field_path(c)?;
            let value = c.get("value").unwrap_or(&Value::Null);
            // excludes holds vacuously when the field is absent / not an array.
            Ok(array_at(r, &field).map(|a| !a.iter().any(|e| e == value)).unwrap_or(true))
        }
        "isType" => {
            let t = c.get("type").and_then(Value::as_str)
                .ok_or_else(|| StdFault::new(400, "bad-request", "`isType` requires a `type`"))?;
            let exact = c.get("match").and_then(Value::as_str).unwrap_or("prefix") == "exact";
            Ok(kind_prefix(&r.kind, t, exact))
        }
        other => Err(StdFault::new(400, "bad-request", format!("unknown ListCondition kind '{other}'"))),
    }
}

/// Pull a `ListCondition`'s `field` (a FieldPath — a JSON array of string segments).
fn field_path(c: &Value) -> Result<Vec<String>, StdFault> {
    let arr = c.get("field").and_then(Value::as_array)
        .ok_or_else(|| StdFault::new(400, "bad-request", "condition `field` must be a segment array, e.g. [\"body\",\"status\"]"))?;
    arr.iter()
        .map(|s| s.as_str().map(str::to_string)
            .ok_or_else(|| StdFault::new(400, "bad-request", "FieldPath segments must be strings")))
        .collect()
}

/// Resolve a root-addressed FieldPath against a resource. First segment selects the root member:
/// `body`→properties, `metadata`, `type`→the kind string, `id`→the id. The rest walks object keys /
/// array indices. (`authority` and other roots are not resolved first-cut → `None`.)
fn field_value(r: &Res, field: &[String]) -> Option<Value> {
    let (doc, rest): (&Value, &[String]) = match field.first().map(String::as_str) {
        Some("body") => (&r.props, &field[1..]),
        Some("metadata") => (&r.meta, &field[1..]),
        Some("type") => return Some(json!(r.kind)),
        Some("id") => return Some(json!(r.id)),
        _ => return None,
    };
    let mut cur = doc;
    for s in rest {
        cur = match cur {
            Value::Object(m) => m.get(s)?,
            Value::Array(a) => a.get(s.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cur.clone())
}

/// The array at a FieldPath, if the resolved value is a JSON array.
fn array_at(r: &Res, field: &[String]) -> Option<Vec<Value>> {
    match field_value(r, field) {
        Some(Value::Array(a)) => Some(a),
        _ => None,
    }
}

/// Text form (mirrors `list`'s `#>>`): string → unquoted; null → None; else compact JSON.
fn text_of(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

/// Segment-bounded kind-path prefix test (core §2.1): `prefix` matches the whole path or at a `/`
/// boundary (so `issue` matches `issue/bug` but NOT `issuecomment`). `exact` demands equality.
fn kind_prefix(kind: &str, prefix: &str, exact: bool) -> bool {
    if exact { kind == prefix } else { kind == prefix || kind.starts_with(&format!("{prefix}/")) }
}

/// A minimal `*`/`?` glob matcher (no character classes), case folding done by the caller.
fn glob_match(pat: &str, s: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pat.chars().collect(), s.chars().collect());
    // classic DP: dp[i][j] = pat[i..] matches s[j..].
    let (n, m) = (p.len(), t.len());
    let mut dp = vec![vec![false; m + 1]; n + 1];
    dp[n][m] = true;
    for i in (0..n).rev() {
        for j in (0..=m).rev() {
            dp[i][j] = match p[i] {
                '*' => dp[i + 1][j] || (j < m && dp[i][j + 1]),
                '?' => j < m && dp[i + 1][j + 1],
                c => j < m && t[j] == c && dp[i + 1][j + 1],
            };
        }
    }
    dp[0][0]
}

// ---- arg coercion ---------------------------------------------------------------

fn ref_id(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Object(m) => m.get("id").and_then(Value::as_str).map(str::to_string),
        _ => None,
    }
}

fn as_usize(v: &Value) -> Option<usize> {
    v.as_u64().map(|n| n as usize).or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

fn as_u32(v: &Value) -> Option<u32> {
    v.as_u64().map(|n| n as u32).or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

// ---- discovery: the stdlib pack -------------------------------------------------

/// The stdlib pack's discovery entry, as a JSON object the server pushes into `packs`. Carries the
/// op signatures a generic CLI renders typed commands from, plus the service `limits` Lydia pinned
/// (searchModes, via, maxGraphDepth, maxBatch). Mounts flat (`cli.mount:"/"`) → `bdp query …`.
pub fn stdlib_pack() -> Value {
    json!({
        "name": "stdlib",
        "version": "0.2.3",
        "cli": { "mount": "/" },
        "limits": {
            "searchModes": ["lexical"],
            "matchModes": ["substring", "glob", "regex"],
            "via": false,
            "maxGraphDepth": MAX_GRAPH_DEPTH,
            "maxBatch": MAX_BATCH,
            "maxLimit": MAX_LIMIT,
        },
        "types": [],
        "operations": [
            op("stdlib/query", "query", "Filter the corpus by a QueryExpr.", "fn", json!([
                p_("where", "QueryExpr", false), p_("type", "PathString", false),
                p_("limit", "integer", false), p_("cursor", "string", false),
            ]), "source<Resource>"),
            op("stdlib/count", "count", "Count resources matching a QueryExpr.", "fn", json!([
                p_("where", "QueryExpr", false), p_("type", "PathString", false),
            ]), "Resource"),
            op("stdlib/search", "search", "Lexical search over resource text.", "fn", json!([
                p_("query", "string", true), p_("mode", "string", false),
                p_("type", "PathString", false), p_("limit", "integer", false),
            ]), "[SearchHit]"),
            op("stdlib/graph", "graph", "Cycle-safe BFS over reified relationship edges.", "fn", json!([
                p_("root", "ref<resource>", true), p_("edge", "PathString", false),
                p_("direction", "string", false), p_("depth", "integer", false),
            ]), "Subgraph"),
            op("stdlib/batch", "batch", "Non-atomic fan-out of other operations.", "command", json!([
                p_("items", "[BatchItem]", true), p_("atomic", "bool", false),
            ]), "[BatchResult]"),
        ],
    })
}

fn op(path: &str, name: &str, summary: &str, kind: &str, parameters: Value, returns: &str) -> Value {
    json!({
        "path": path, "cli": { "name": name }, "summary": summary,
        "kind": kind, "parameters": parameters, "errors": [], "returns": returns,
    })
}

fn p_(name: &str, ty: &str, required: bool) -> Value {
    json!({ "name": name, "type": ty, "required": required })
}

#[cfg(test)]
mod tests;
