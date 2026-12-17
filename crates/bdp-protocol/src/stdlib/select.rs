//! Core's `selector`, applied by the service to each resource a stdlib read answers (asdesired
//! "How a service answers stdlib", bdp#871 ea6b500f: the service applies it itself, and MAY push it
//! down where the scope offers one).
//!
//! core.lumen#selector: `include` applies first and `omit` subtracts from what it kept; an array
//! projection compacts (survivors keep their order and reindex from 0); a pointer that does not
//! resolve contributes nothing and never faults; `id` and `type` are never dropped. `expand`
//! inlines a reference's target in place of the reference; a name no type the scope hosts declares
//! as a reference (nor `authority`, `source`, `target`) faults `400`.

use serde_json::{Map, Value};

use super::Fault;

#[derive(Debug, Clone, Default)]
pub struct Selector {
    include: Option<Vec<Vec<String>>>,
    omit: Vec<Vec<String>>,
    pub expand: Vec<String>,
}

/// One JSON Pointer as its reference tokens; the leading `/` is optional (core.lumen#selector).
fn tokens(ptr: &str) -> Vec<String> {
    let p = ptr.strip_prefix('/').unwrap_or(ptr);
    if p.is_empty() {
        return Vec::new();
    }
    p.split('/').map(|t| t.replace("~1", "/").replace("~0", "~")).collect()
}

impl Selector {
    /// `None` for an absent or null `select`.
    pub fn parse(v: &Option<Value>) -> Result<Option<Selector>, Fault> {
        let Some(v) = v.as_ref().filter(|v| !v.is_null()) else { return Ok(None) };
        let o = v.as_object().ok_or_else(|| Fault::param("select", "a selector is an object"))?;
        let ptrs = |k: &str| -> Result<Option<Vec<Vec<String>>>, Fault> {
            match o.get(k) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::Array(a)) => a
                    .iter()
                    .map(|p| p.as_str().map(tokens).ok_or_else(|| Fault::param("select", format!("`{k}` holds JSON Pointer strings"))))
                    .collect::<Result<Vec<_>, _>>()
                    .map(Some),
                Some(_) => Err(Fault::param("select", format!("`{k}` is an array"))),
            }
        };
        for k in o.keys() {
            if !matches!(k.as_str(), "include" | "omit" | "expand") {
                return Err(Fault::param("select", format!("a selector has no `{k}`")));
            }
        }
        let expand = match o.get("expand") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(a)) => a
                .iter()
                .map(|n| n.as_str().map(str::to_string).ok_or_else(|| Fault::param("select", "`expand` holds names")))
                .collect::<Result<_, _>>()?,
            Some(_) => return Err(Fault::param("select", "`expand` is an array")),
        };
        Ok(Some(Selector { include: ptrs("include")?, omit: ptrs("omit")?.unwrap_or_default(), expand }))
    }

    /// The projection of one resource in wire form (after any `expand`).
    pub fn project(&self, rep: &Value) -> Value {
        let mut out = match &self.include {
            Some(ps) => keep(rep, ps).unwrap_or_else(|| Value::Object(Map::new())),
            None => rep.clone(),
        };
        if !self.omit.is_empty() {
            out = drop(&out, &self.omit).unwrap_or_else(|| Value::Object(Map::new()));
        }
        // `id` and `type` are never dropped.
        if let (Value::Object(o), Value::Object(src)) = (&mut out, rep) {
            for k in ["id", "type"] {
                if let Some(v) = src.get(k) {
                    o.insert(k.to_string(), v.clone());
                }
            }
        }
        out
    }
}

/// Only the subtrees the pointers name; `None` when none resolves.
fn keep(v: &Value, ptrs: &[Vec<String>]) -> Option<Value> {
    if ptrs.iter().any(Vec::is_empty) {
        return Some(v.clone());
    }
    match v {
        Value::Object(o) => {
            let mut out = Map::new();
            for (k, child) in o {
                let rest: Vec<Vec<String>> = ptrs.iter().filter(|p| &p[0] == k).map(|p| p[1..].to_vec()).collect();
                if !rest.is_empty() {
                    if let Some(c) = keep(child, &rest) {
                        out.insert(k.clone(), c);
                    }
                }
            }
            (!out.is_empty()).then_some(Value::Object(out))
        }
        Value::Array(a) => {
            let out: Vec<Value> = a
                .iter()
                .enumerate()
                .filter_map(|(i, child)| {
                    let rest: Vec<Vec<String>> =
                        ptrs.iter().filter(|p| p[0] == i.to_string()).map(|p| p[1..].to_vec()).collect();
                    if rest.is_empty() { None } else { keep(child, &rest) }
                })
                .collect();
            (!out.is_empty()).then_some(Value::Array(out))
        }
        _ => None,
    }
}

/// Everything but the subtrees the pointers name; `None` when the value itself is dropped.
fn drop(v: &Value, ptrs: &[Vec<String>]) -> Option<Value> {
    if ptrs.iter().any(Vec::is_empty) {
        return None;
    }
    Some(match v {
        Value::Object(o) => {
            let mut out = Map::new();
            for (k, child) in o {
                let rest: Vec<Vec<String>> = ptrs.iter().filter(|p| &p[0] == k).map(|p| p[1..].to_vec()).collect();
                if rest.is_empty() {
                    out.insert(k.clone(), child.clone());
                } else if let Some(c) = drop(child, &rest) {
                    out.insert(k.clone(), c);
                }
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(
            a.iter()
                .enumerate()
                .filter_map(|(i, child)| {
                    let rest: Vec<Vec<String>> =
                        ptrs.iter().filter(|p| p[0] == i.to_string()).map(|p| p[1..].to_vec()).collect();
                    if rest.is_empty() { Some(child.clone()) } else { drop(child, &rest) }
                })
                .collect(),
        ),
        other => other.clone(),
    })
}

/// The names a scope can expand: `authority`, `source`, `target`, and every member some hosted
/// type's `bodySchema` declares as a reference, at any depth.
pub fn expandable(type_schemas: &[Value]) -> Vec<String> {
    fn walk(s: &Value, name: Option<&str>, out: &mut Vec<String>) {
        match s {
            Value::Object(o) => {
                if o.get("kind").and_then(Value::as_str) == Some("ref") {
                    if let Some(n) = name {
                        out.push(n.to_string());
                    }
                }
                if let Some(props) = o.get("properties").and_then(Value::as_array) {
                    for p in props {
                        if let (Some(n), Some(t)) = (p.get("name").and_then(Value::as_str), p.get("type")) {
                            walk(t, Some(n), out);
                        }
                    }
                }
                for k in ["element", "of", "value"] {
                    if let Some(inner) = o.get(k) {
                        walk(inner, name, out);
                    }
                }
                if let Some(opts) = o.get("options").and_then(Value::as_array) {
                    for opt in opts {
                        walk(opt, name, out);
                    }
                }
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, name, out)),
            _ => {}
        }
    }
    let mut out: Vec<String> = ["authority", "source", "target"].iter().map(|s| s.to_string()).collect();
    for s in type_schemas {
        walk(s, None, &mut out);
    }
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sel(v: Value) -> Selector {
        Selector::parse(&Some(v)).unwrap().unwrap()
    }

    #[test]
    fn include_then_omit_keeps_id_and_type_and_compacts_arrays() {
        let rep = json!({"id": {"id": "a"}, "type": "t", "body": {"x": 1, "y": {"z": 2, "w": 3}, "tags": ["p", "q", "r"]}, "metadata": {"m": 1}});
        assert_eq!(
            sel(json!({"include": ["/body/y", "body/tags/2", "/nope"]})).project(&rep),
            json!({"id": {"id": "a"}, "type": "t", "body": {"y": {"z": 2, "w": 3}, "tags": ["r"]}})
        );
        assert_eq!(
            sel(json!({"include": ["/body"], "omit": ["/body/y/w", "/body/tags/0", "/id"]})).project(&rep),
            json!({"id": {"id": "a"}, "type": "t", "body": {"x": 1, "y": {"z": 2}, "tags": ["q", "r"]}})
        );
        assert_eq!(sel(json!({"omit": ["/metadata", "/body"]})).project(&rep), json!({"id": {"id": "a"}, "type": "t"}));
        assert!(Selector::parse(&Some(json!({"pick": []}))).is_err());
    }

    #[test]
    fn expandable_names_come_from_ref_members() {
        let schema = json!({"kind": "record", "properties": [
            {"name": "parent", "type": {"kind": "ref", "to": {"type": "issue/Issue"}}},
            {"name": "deps", "type": {"kind": "array", "element": {"kind": "ref"}}},
            {"name": "title", "type": {"kind": "scalar", "of": "string"}}
        ]});
        assert_eq!(expandable(&[schema]), ["authority", "deps", "parent", "source", "target"]);
    }
}
