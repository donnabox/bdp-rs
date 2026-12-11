//! Evaluate a flat `Filter` (a conjunction of `ListCondition`s) against a resource's query
//! document. v0.2.3 is ROOT-ADDRESSED: the document is the representation —
//! `{ id, type, authority, createdAt, body, metadata }` — so a `FieldPath` like `["body","status"]`
//! navigates from the root exactly as the JSON Pointer `/body/status` would. Each condition maps to
//! one predicate; this is the low-bar `list`/`changes` surface (the full `filter`/AST is
//! `evaluate`'s), and (0.2.3) the same grammar a `precondition` write guard is expressed in.

use std::cmp::Ordering;

use bdp_primitives::{
    served_scope,
    CompareOp, FieldPath, ListCondition, Filter, MatchKind, Scope, TypeMatch, TypeRef,
};
use crate::util::scope_key;
use bdp_jsonpatch::json_equal;
use serde_json::Value;

/// `true` iff every condition holds (empty filter => everything matches). `Err` for a condition we
/// recognize but cannot evaluate (e.g. regex, which this backend does not implement).
pub fn matches(doc: &Value, filter: &Filter) -> Result<bool, String> {
    for cond in &filter.0 {
        if !eval(doc, cond)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Scan `filter` for a condition that exceeds the fs backend's ADVERTISED `list` limits. fs
/// advertises every condition KIND (see `FsScope::capabilities`); its one unadvertised sub-case is
/// the Regex matcher — it advertises `Matches` = Substring + Glob only. Such a request is OUTSIDE
/// THE ADVERTISED VOCABULARY rather than past a bound — no smaller request succeeds — which the
/// caller maps to `BdpError::InvalidParameter` (400 `invalid-parameter`, ea2495c6 + ae703386), never a payload
/// error and never not_implemented. Renamed from `over_limit`, which named the old register.
/// Returns a detail
/// string for the first offending condition, else `None`. Checked up front so the verdict does not
/// depend on whether any stored resource happens to match the field.
pub fn unsupported_condition(filter: &Filter) -> Option<String> {
    for cond in &filter.0 {
        if let ListCondition::Matches { using: MatchKind::Regex, .. } = cond.innermost() {
            return Some(
                "list condition `Matches` uses the Regex matcher, which is not in the advertised \
                 set (fs advertises Substring + Glob)"
                    .into(),
            );
        }
    }
    None
}

fn eval(doc: &Value, cond: &ListCondition) -> Result<bool, String> {
    match cond {
        ListCondition::Compare { field, op, value } => {
            let lhs = lookup(doc, field);
            let rhs = parse_raw(value)?;
            Ok(compare(lhs, *op, &rhs))
        }
        ListCondition::Matches { field, pattern, using } => {
            let Some(Value::String(s)) = lookup(doc, field) else { return Ok(false) };
            match using {
                MatchKind::Substring => Ok(s.contains(pattern)),
                MatchKind::Glob => Ok(glob(pattern, s)),
                MatchKind::Regex => Err("regex matching is not supported by the fs backend".into()),
            }
        }
        // A member holding `null` is present.
        ListCondition::Has { field } => Ok(lookup(doc, field).is_some()),
        ListCondition::Missing { field } => Ok(lookup(doc, field).is_none()),
        ListCondition::Contains { field, value } => {
            let needle = parse_raw(value)?;
            Ok(contains(lookup(doc, field), &needle))
        }
        ListCondition::ContainsAny { field, values } => {
            let lhs = lookup(doc, field);
            for v in values {
                if contains(lhs, &parse_raw(v)?) {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        // An absent member excludes nothing: only `missing` matches absence.
        ListCondition::Excludes { field, value } => {
            let needle = parse_raw(value)?;
            Ok(lookup(doc, field).is_some_and(|found| !contains(Some(found), &needle)))
        }
        ListCondition::IsType { r#type, r#match } => Ok(is_type(doc, r#type, *r#match)),
        ListCondition::Not { condition } => Ok(!eval(doc, condition)?),
        ListCondition::ServedFrom { base, condition } => {
            let mut served = doc.clone();
            if let Some(a) = served.get_mut("authority").and_then(Value::as_object_mut) {
                let scope = served_scope(a.get("scope").and_then(Value::as_str), base).to_string();
                a.insert("scope".into(), Value::String(scope));
            }
            eval(&served, condition)
        }
    }
}

/// Navigate a `FieldPath` of literal segments. A numeric segment indexes into an array.
fn lookup<'a>(doc: &'a Value, path: &FieldPath) -> Option<&'a Value> {
    let mut cur = doc;
    for seg in &path.0 {
        cur = match cur {
            Value::Object(m) => m.get(seg)?,
            Value::Array(a) => a.get(seg.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cur)
}

fn parse_raw(raw: &bdp_primitives::RawJson) -> Result<Value, String> {
    if raw.0.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(raw.0.as_ref()).map_err(|e| format!("filter value is not valid JSON: {e}"))
}

fn compare(lhs: Option<&Value>, op: CompareOp, rhs: &Value) -> bool {
    match op {
        CompareOp::Eq => lhs.is_some_and(|l| json_equal(l, rhs)),
        CompareOp::Ne => lhs.is_some_and(|l| !json_equal(l, rhs)),
        CompareOp::In => match rhs {
            Value::Array(items) => lhs.is_some_and(|l| items.iter().any(|i| json_equal(i, l))),
            _ => false,
        },
        CompareOp::Lt | CompareOp::Le | CompareOp::Gt | CompareOp::Ge => {
            let Some(l) = lhs else { return false };
            let Some(ord) = json_cmp(l, rhs) else { return false };
            match op {
                CompareOp::Lt => ord == Ordering::Less,
                CompareOp::Le => ord != Ordering::Greater,
                CompareOp::Gt => ord == Ordering::Greater,
                CompareOp::Ge => ord != Ordering::Less,
                _ => unreachable!(),
            }
        }
    }
}

/// Order two JSON values when comparable: numbers numerically, strings lexicographically,
/// bools false<true. Mixed/!comparable => `None` (predicate is then false).
fn json_cmp(a: &Value, b: &Value) -> Option<Ordering> {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            // Integers compare exactly; going through f64 would merge neighbours past 2^53.
            let int = |n: &serde_json::Number| {
                n.as_i64().map(i128::from).or_else(|| n.as_u64().map(i128::from))
            };
            match (int(x), int(y)) {
                (Some(x), Some(y)) => Some(x.cmp(&y)),
                _ => x.as_f64()?.partial_cmp(&y.as_f64()?),
            }
        }
        (Value::String(x), Value::String(y)) => Some(x.cmp(y)),
        (Value::Bool(x), Value::Bool(y)) => Some(x.cmp(y)),
        _ => None,
    }
}

/// `contains`: array membership (deep-eq), or substring when both field and needle are strings.
fn contains(field: Option<&Value>, needle: &Value) -> bool {
    match field {
        Some(Value::Array(items)) => items.iter().any(|i| json_equal(i, needle)),
        Some(Value::String(s)) => needle.as_str().map_or(false, |n| s.contains(n)),
        _ => false,
    }
}

/// Match the resource's type against a `TypeRef`: its authority when the reference names one, then
/// its type path. Mirrors pg and inmem so the three backends cannot diverge.
fn is_type(doc: &Value, want: &TypeRef, mode: TypeMatch) -> bool {
    let Some(path) = doc.get("type").and_then(Value::as_str) else { return false };
    let authority = doc.get("authority").filter(|a| !a.is_null());
    let same_authority = want.authority.as_ref().map_or(true, |w| {
        let scope = match &w.scope {
            Scope::This => None,
            other => Some(scope_key(other)),
        };
        authority.is_some_and(|a| {
            a.get("id").and_then(Value::as_str) == Some(w.id.0.as_ref())
                && a.get("scope").and_then(Value::as_str) == scope.as_deref()
        })
    });
    same_authority && want.matches_path(path, authority.is_none(), mode)
}

/// A minimal glob: `*` = any run, `?` = any one char. No character classes.
fn glob(pat: &str, s: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pat.chars().collect(), s.chars().collect());
    glob_rec(&p, &t)
}

fn glob_rec(p: &[char], s: &[char]) -> bool {
    match p.first() {
        None => s.is_empty(),
        Some('*') => glob_rec(&p[1..], s) || (!s.is_empty() && glob_rec(p, &s[1..])),
        Some('?') => !s.is_empty() && glob_rec(&p[1..], &s[1..]),
        Some(&c) => !s.is_empty() && s[0] == c && glob_rec(&p[1..], &s[1..]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bdp_primitives::RawJson;
    use bytes::Bytes;
    use serde_json::json;

    fn raw(v: serde_json::Value) -> RawJson {
        RawJson(Bytes::from(serde_json::to_vec(&v).unwrap()))
    }
    fn fp(parts: &[&str]) -> FieldPath {
        FieldPath(parts.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn compare_and_matches() {
        let doc = json!({"type":"issue","body":{"status":"open","prio":3,"tags":["a","b"]}});
        let f = Filter(vec![
            ListCondition::Compare { field: fp(&["body","status"]), op: CompareOp::Eq, value: raw(json!("open")) },
            ListCondition::Compare { field: fp(&["body","prio"]), op: CompareOp::Ge, value: raw(json!(2)) },
            ListCondition::Contains { field: fp(&["body","tags"]), value: raw(json!("b")) },
            ListCondition::Matches { field: fp(&["body","status"]), pattern: "op*".into(), using: MatchKind::Glob },
        ]);
        assert!(matches(&doc, &f).unwrap());

        let no = Filter(vec![ListCondition::Compare {
            field: fp(&["body","status"]), op: CompareOp::Eq, value: raw(json!("closed")),
        }]);
        assert!(!matches(&doc, &no).unwrap());
    }

    #[test]
    fn has_missing_istype() {
        let doc = json!({"type":"issue","body":{"a":1}});
        assert!(matches(&doc, &Filter(vec![ListCondition::Has { field: fp(&["body","a"]) }])).unwrap());
        assert!(matches(&doc, &Filter(vec![ListCondition::Missing { field: fp(&["body","z"]) }])).unwrap());
        assert!(matches(&doc, &Filter(vec![ListCondition::IsType { r#type: TypeRef::bare("issue"), r#match: TypeMatch::Exact }])).unwrap());
    }
}
