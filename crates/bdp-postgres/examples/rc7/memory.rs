//! Local floating links over one consistent snapshot. No derived values are persisted.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

pub const URI: &str = "urn:fixture:memory:v1";
pub fn applies(doc: &Value) -> bool {
    doc["type"]["authority"] == URI && doc["type"]["type"] != "Bead"
}

fn target<'a>(link: &'a Value, docs: &BTreeMap<&str, &Value>, constraint: bool) -> Result<&'a str> {
    if !link
        .as_object()
        .is_some_and(|v| v.len() == 1 && v.contains_key("id"))
    {
        return Err("only local floating links supported".into());
    }
    let id = string(link, "id")?;
    let doc = docs.get(id).ok_or("unresolved target")?;
    if !applies(doc) || (constraint && doc["type"]["type"] == "Memory") {
        return Err("wrong target type".into());
    }
    Ok(id)
}

// A node already on this path is a cycle. A previously completed path
// contributes its cached terminal, including when several paths converge.
fn terminals<'a>(
    ids: impl Iterator<Item = &'a str>,
    edges: &BTreeMap<&'a str, &'a str>,
) -> Result<BTreeMap<&'a str, &'a str>> {
    let mut done = BTreeMap::new();
    for mut id in ids {
        let mut path = BTreeSet::new();
        let last = loop {
            if let Some(&end) = done.get(id) {
                break end;
            }
            if !path.insert(id) {
                return Err("cycle".into());
            }
            let Some(&next) = edges.get(id) else { break id };
            id = next;
        };
        for node in path {
            done.insert(node, last);
        }
    }
    Ok(done)
}

pub fn compute(rows: &[Value]) -> Result<BTreeMap<String, Value>> {
    let mut docs = BTreeMap::new();
    let mut result = BTreeMap::new();
    for doc in rows {
        let id = string(doc, "id")?;
        docs.insert(id, doc);
        if !applies(doc) {
            continue;
        }
        let mut view = json!({"supersedes":[]});
        match string(&doc["type"], "type")? {
            "Memory" => (),
            "Constraint" => return Err("abstract Constraint".into()),
            "Requirement" | "Policy" | "Scenario" | "Specification" => {
                view["requiredBy"] = json!([]);
                view["subrequirements"] = json!([]);
            }
            _ => return Err("unsupported Memory subtype".into()),
        }
        result.insert(id.to_owned(), view);
    }
    let mut successor = BTreeMap::new();
    let mut parent = BTreeMap::new();
    for (&id, doc) in &docs {
        if !applies(doc) {
            continue;
        }
        let constraint = doc["type"]["type"] != "Memory";
        let b = &doc["body"];
        if !b["body"].is_string()
            || b.get("title")
                .is_some_and(|t| !t.as_str().is_some_and(|s| !s.is_empty()))
            || b.get("status").is_some_and(|s| !s.is_string())
        {
            return Err("invalid Memory text".into());
        }
        for k in b.as_object().unwrap().keys() {
            match k.as_str() {
                "title" | "body" | "status" | "supersededBy" => (),
                "requirements" | "subrequirementOf" if constraint => (),
                _ => return Err("unsupported or computed Memory field".into()),
            }
        }
        let mut inverse = |to: &str, field: &str| {
            result.get_mut(to).unwrap()[field]
                .as_array_mut()
                .unwrap()
                .push(json!({"id":id}));
        };
        if let Some(link) = b.get("supersededBy") {
            let to = target(link, &docs, false)?;
            successor.insert(id, to);
            inverse(to, "supersedes");
        }
        if let Some(link) = b.get("subrequirementOf") {
            let to = target(link, &docs, true)?;
            parent.insert(id, to);
            inverse(to, "subrequirements");
        }
        if let Some(links) = b.get("requirements") {
            let mut unique = BTreeSet::new();
            for link in links.as_array().ok_or("expected requirements set")? {
                let to = target(link, &docs, true)?;
                if !unique.insert(to) {
                    return Err("duplicate requirement".into());
                }
                inverse(to, "requiredBy");
            }
        }
    }
    terminals(parent.keys().copied(), &parent)?;
    let current = terminals(docs.keys().copied(), &successor)?;
    for (id, view) in &mut result {
        view["current"] = json!({"id":current[id.as_str()]});
    }
    Ok(result)
}
