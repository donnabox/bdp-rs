//! stdlib `QueryExpr` (stdlib.lumen): `all`, `any`, `not`, `cond` and `via`, internally tagged by
//! `kind` like every protocol union. It is evaluated here against each resource's wire form, and
//! the part of it a Core `Filter` can say (the conditions ANDed at its top) is also pushed down to
//! the scope's own `list`, so a backend that indexes narrows the scan.

use bdp_primitives as p;
use serde_json::Value;

use super::cond::{self, Hierarchy};
use super::Fault;

#[derive(Debug, Clone)]
pub enum QueryExpr {
    All(Vec<QueryExpr>),
    Any(Vec<QueryExpr>),
    Not(Box<QueryExpr>),
    Cond(p::ListCondition),
}

/// One `listCondition` in wire form.
pub fn condition(v: &Value, param: &str) -> Result<p::ListCondition, Fault> {
    let one = crate::wire::filter_from_json(&format!("[{v}]")).map_err(|e| Fault::param(param, e))?;
    one.0.into_iter().next().ok_or_else(|| Fault::param(param, "an empty condition"))
}

/// A Core `Filter` in wire form: an array of `listCondition`s, ANDed.
pub fn filter(v: &Value, param: &str) -> Result<p::Filter, Fault> {
    crate::wire::filter_from_json(&v.to_string()).map_err(|e| Fault::param(param, e))
}

impl QueryExpr {
    pub fn parse(v: &Value, param: &str) -> Result<Self, Fault> {
        let list = |k: &str| -> Result<Vec<QueryExpr>, Fault> {
            v.get(k)
                .and_then(Value::as_array)
                .ok_or_else(|| Fault::param(param, format!("`{}` needs `{k}`, an array", v["kind"])))?
                .iter()
                .map(|e| QueryExpr::parse(e, param))
                .collect()
        };
        match v.get("kind").and_then(Value::as_str) {
            Some("all") => Ok(QueryExpr::All(list("of")?)),
            Some("any") => Ok(QueryExpr::Any(list("of")?)),
            Some("not") => {
                let inner = v.get("expr").ok_or_else(|| Fault::param(param, "`not` needs `expr`"))?;
                Ok(QueryExpr::Not(Box::new(QueryExpr::parse(inner, param)?)))
            }
            Some("cond") => {
                let c = v.get("condition").ok_or_else(|| Fault::param(param, "`cond` needs `condition`"))?;
                Ok(QueryExpr::Cond(condition(c, param)?))
            }
            // `via` walks a relationship. Which resources are a type's edges is the dependency
            // pass's open question (asdesired "Open design work"), so nothing here can walk one.
            Some("via") => Err(Fault::param(param, "`via` is not supported here yet: edges are not settled")),
            other => Err(Fault::param(param, format!("not a QueryExpr kind: {other:?}"))),
        }
    }

    pub fn eval(&self, doc: &Value, types: &Hierarchy) -> Result<bool, Fault> {
        Ok(match self {
            QueryExpr::All(es) => {
                for e in es {
                    if !e.eval(doc, types)? {
                        return Ok(false);
                    }
                }
                true
            }
            QueryExpr::Any(es) => {
                for e in es {
                    if e.eval(doc, types)? {
                        return Ok(true);
                    }
                }
                false
            }
            QueryExpr::Not(e) => !e.eval(doc, types)?,
            QueryExpr::Cond(c) => cond::eval(doc, c, types).map_err(Fault::unprocessable)?,
        })
    }

    /// The conditions ANDed at the top, which a Core `Filter` can carry as it is. An `is-type` IS-A
    /// is kept here: Core reads it through `supertypes`, and a backend that scans type-path
    /// prefixes instead (bdp-rs's own, today) would drop every subtype before it is evaluated.
    pub fn pushdown(&self) -> p::Filter {
        let ok = |c: &p::ListCondition| {
            !matches!(c.innermost(), p::ListCondition::IsType { r#match: p::TypeMatch::IsA, .. })
        };
        match self {
            QueryExpr::Cond(c) if ok(c) => p::Filter(vec![c.clone()]),
            QueryExpr::All(es) => p::Filter(
                es.iter()
                    .filter_map(|e| match e {
                        QueryExpr::Cond(c) if ok(c) => Some(c.clone()),
                        _ => None,
                    })
                    .collect(),
            ),
            _ => p::Filter::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn raw(v: Value) -> p::RawJson {
        p::RawJson(bytes::Bytes::from(serde_json::to_vec(&v).unwrap()))
    }

    fn decl(name: &str, refines: Option<&str>) -> p::TypeDecl {
        p::TypeDecl {
            package_authority: None,
            member_name: name.into(),
            about: None,
            refines: refines.map(|r| raw(json!({ "type": r }))),
            is_abstract: None,
            body_schema: raw(json!({ "kind": "record", "properties": [] })),
            metadata: None,
            address: None,
        }
    }

    /// core.lumen#listCondition `isType`: IS-A reads `supertypes`, not a type-path prefix.
    #[test]
    fn is_a_follows_refines_not_path_prefixes() {
        let types = Hierarchy::of(&[decl("issue/Issue", None), decl("issue/Task", Some("issue/Issue")), decl("issue/SubTask", Some("issue/Task"))]);
        assert_eq!(types.supertypes("issue/sub-task"), ["issue/task", "issue/issue"]);
        let is = |want: &str, m: &str| {
            QueryExpr::parse(&json!({ "kind": "cond", "condition": { "kind": "is-type", "type": { "type": want }, "match": m } }), "where").unwrap()
        };
        let task = json!({ "id": { "id": "a" }, "type": "issue/task", "authority": { "id": "x" }, "body": {} });
        assert!(is("issue/issue", "is-a").eval(&task, &types).unwrap(), "a task is an issue through refines");
        assert!(!is("issue/issue", "exact").eval(&task, &types).unwrap());
        assert!(!is("issue", "is-a").eval(&task, &types).unwrap(), "no path-prefix match");
        assert!(is("issue/issue", "is-a").pushdown().0.is_empty(), "IS-A is never pushed down");
        assert_eq!(is("issue/issue", "exact").pushdown().0.len(), 1);
    }
}
