//! stdlib `QueryExpr` (stdlib.lumen): `all`, `any`, `not`, `cond` and `via`, internally tagged by
//! `kind` like every protocol union. It is evaluated here against each resource's wire form, and
//! the part of it a Core `Filter` can say (the conditions ANDed at its top) is also pushed down to
//! the scope's own `list`, so a backend that indexes narrows the scan.

use bdp_primitives as p;
use serde_json::Value;

use super::cond;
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

    pub fn eval(&self, doc: &Value) -> Result<bool, Fault> {
        Ok(match self {
            QueryExpr::All(es) => {
                for e in es {
                    if !e.eval(doc)? {
                        return Ok(false);
                    }
                }
                true
            }
            QueryExpr::Any(es) => {
                for e in es {
                    if e.eval(doc)? {
                        return Ok(true);
                    }
                }
                false
            }
            QueryExpr::Not(e) => !e.eval(doc)?,
            QueryExpr::Cond(c) => cond::eval(doc, c).map_err(Fault::unprocessable)?,
        })
    }

    /// The conditions ANDed at the top, which a Core `Filter` can carry as it is.
    pub fn pushdown(&self) -> p::Filter {
        match self {
            QueryExpr::Cond(c) => p::Filter(vec![c.clone()]),
            QueryExpr::All(es) => p::Filter(
                es.iter()
                    .filter_map(|e| match e {
                        QueryExpr::Cond(c) => Some(c.clone()),
                        _ => None,
                    })
                    .collect(),
            ),
            _ => p::Filter::default(),
        }
    }
}
