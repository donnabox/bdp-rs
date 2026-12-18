//! Portable read implementations over a complete visible inventory.
use super::{args, ops::Ctx, Fault};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::{HashSet, VecDeque};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Search {
    text: String,
    #[serde(rename = "where")]
    predicate: Option<Value>,
    mode: Option<String>,
    limit: Option<usize>,
}
fn score(v: &Value, q: &str) -> usize {
    match v {
        Value::String(s) => s.to_lowercase().matches(q).count(),
        Value::Array(a) => a.iter().map(|v| score(v, q)).sum(),
        Value::Object(o) => o.values().map(|v| score(v, q)).sum(),
        _ => 0,
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Graph {
    roots: Vec<Value>,
    edge_types: Option<Vec<String>>,
    direction: Option<String>,
    depth: Option<usize>,
}
fn graph(g: Graph, docs: &[Value], base: &str) -> Result<Value, Fault> {
    let direction = g.direction.as_deref().unwrap_or("out");
    if !matches!(direction, "out" | "in" | "both") {
        return Err(Fault::param("direction", "expected out, in or both"));
    }
    let local = |r: &Value| r["scope"].is_null() || r["scope"] == base;
    let mut pending = VecDeque::new();
    for root in g.roots {
        if !local(&root) || root.get("rev").is_some() {
            return Err(Fault::param("roots", "expected current local references"));
        }
        pending.push_back((
            root["id"]
                .as_str()
                .ok_or_else(|| Fault::param("roots", "missing id"))?
                .to_owned(),
            0,
        ));
    }
    let mut seen = HashSet::new();
    let mut emitted = HashSet::new();
    let mut nodes = vec![];
    let mut edges = vec![];
    while let Some((id, depth)) = pending.pop_front() {
        if !seen.insert(id.clone()) {
            continue;
        }
        let Some(doc) = docs.iter().find(|d| d["id"]["id"] == id) else {
            continue;
        };
        nodes.push(json!({"resource":doc["id"],"depth":depth}));
        if depth >= g.depth.unwrap_or(1) {
            continue;
        }
        for d in docs {
            let ty = d["type"].as_str().unwrap_or_default();
            if !(matches!(ty, "rel" | "core/rel")
                || ty.starts_with("rel/")
                || ty.starts_with("core/rel/"))
            {
                continue;
            }
            if g.edge_types.as_ref().is_some_and(|ts| {
                !ts.iter()
                    .any(|t| ty == t || ty.starts_with(&format!("{t}/")))
            }) {
                continue;
            }
            let (s, t) = (&d["body"]["source"], &d["body"]["target"]);
            if !local(s) || !local(t) {
                continue;
            }
            let next = if direction != "in" && s["id"] == id {
                t
            } else if direction != "out" && t["id"] == id {
                s
            } else {
                continue;
            };
            if let Some(dest) = next["id"].as_str() {
                if emitted.insert(d["id"]["id"].as_str()) {
                    edges.push(json!({"edge":d["id"],"type":ty,"source":s,"target":t}));
                    pending.push_back((dest.into(), depth + 1));
                }
            }
        }
    }
    Ok(json!({"nodes":nodes,"edges":edges}))
}
pub(super) async fn read<S: bdp_primitives::BdpScope>(
    ctx: &Ctx<'_, S>,
    member: &str,
    a: Map<String, Value>,
) -> Result<Value, Fault> {
    if a.contains_key("select") {
        return Err(Fault::param(
            "select",
            "this provider returns references only",
        ));
    }
    if member == "stdlib/graph" {
        let g = args::parse(a)?;
        return graph(g, &ctx.select_where(&None).await?, ctx.base);
    }
    let s: Search = args::parse(a)?;
    if s.mode.as_deref().unwrap_or("lexical") != "lexical" {
        return Err(Fault::param("mode", "only lexical search is available"));
    }
    if s.limit == Some(0) {
        return Err(Fault::param("limit", "expected positive limit"));
    }
    let q = s.text.trim().to_lowercase();
    if q.is_empty() {
        return Err(Fault::param("text", "empty search"));
    }
    let mut hits = vec![];
    for d in ctx.select_where(&s.predicate).await? {
        let n = score(&d["body"], &q);
        if n > 0 {
            hits.push((std::cmp::Reverse(n), json!({"resource":d["id"],"score":n})))
        }
    }
    hits.sort_by_key(|h| h.0);
    Ok(Value::Array(
        hits.into_iter()
            .take(s.limit.unwrap_or(usize::MAX))
            .map(|h| h.1)
            .collect(),
    ))
}
