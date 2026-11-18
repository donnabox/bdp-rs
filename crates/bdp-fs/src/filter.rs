//! Evaluate a flat `ListFilter` (a conjunction of `ListCondition`s) against a resource's query
//! document. The document is `{ id, kind, type, created_at, rev, properties, metadata }`, so a
//! `FieldPath` like `["properties","status"]` navigates from the root. Each condition maps to one
//! predicate; this is the low-bar `list`/`changes` surface (the full `filter`/AST is `evaluate`'s).

use std::cmp::Ordering;

use bdp_primitives::{
    CompareOp, FieldPath, ListCondition, ListFilter, MatchKind, RelativeId,
};
use serde_json::Value;

/// `true` iff every condition holds (empty filter => everything matches). `Err` for a condition we
/// recognize but cannot evaluate (e.g. regex, which this backend does not implement).
pub fn matches(doc: &Value, filter: &ListFilter) -> Result<bool, String> {
    for cond in &filter.0 {
        if !eval(doc, cond)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Scan `filter` for a condition that exceeds the fs backend's ADVERTISED `list` limits. fs
/// advertises every condition KIND (see `FsScope::capabilities`); its one unadvertised sub-case is
/// the Regex matcher — it advertises `Matches` = Substring + Glob only. Such a request is OVER-LIMIT
/// (advertised op, request beyond advertised limits — Donna's capability ruling), which the caller
/// maps to `BdpError::LimitExceeded`, never a payload error or not_implemented. Returns a detail
/// string for the first offending condition, else `None`. Checked up front so the verdict does not
/// depend on whether any stored resource happens to match the field.
pub fn over_limit(filter: &ListFilter) -> Option<String> {
    for cond in &filter.0 {
        if let ListCondition::Matches { using: MatchKind::Regex, .. } = cond {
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
        ListCondition::Has { field } => Ok(matches!(lookup(doc, field), Some(v) if !v.is_null())),
        ListCondition::Missing { field } => Ok(matches!(lookup(doc, field), None | Some(Value::Null))),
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
        ListCondition::Excludes { field, value } => {
            let needle = parse_raw(value)?;
            Ok(!contains(lookup(doc, field), &needle))
        }
        ListCondition::IsType { r#type, exact } => Ok(is_type(doc, r#type, *exact)),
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
        CompareOp::Eq => lhs == Some(rhs),
        CompareOp::Ne => lhs != Some(rhs),
        CompareOp::In => match rhs {
            Value::Array(items) => lhs.map_or(false, |l| items.iter().any(|i| i == l)),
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
        (Value::Number(x), Value::Number(y)) => x.as_f64()?.partial_cmp(&y.as_f64()?),
        (Value::String(x), Value::String(y)) => Some(x.cmp(y)),
        (Value::Bool(x), Value::Bool(y)) => Some(x.cmp(y)),
        _ => None,
    }
}

/// `contains`: array membership (deep-eq), or substring when both field and needle are strings.
fn contains(field: Option<&Value>, needle: &Value) -> bool {
    match field {
        Some(Value::Array(items)) => items.iter().any(|i| i == needle),
        Some(Value::String(s)) => needle.as_str().map_or(false, |n| s.contains(n)),
        _ => false,
    }
}

/// Match the resource's `kind` (or `type.id`) against a relative type id. Without the Type layer
/// wired, `exact` and non-exact both resolve to equality (no family/supertype widening yet).
fn is_type(doc: &Value, want: &RelativeId, _exact: bool) -> bool {
    let kind_hit = doc.get("kind").and_then(Value::as_str) == Some(want.0.as_str());
    let type_hit = doc
        .get("type")
        .and_then(|t| t.get("id"))
        .and_then(Value::as_str)
        == Some(want.0.as_str());
    kind_hit || type_hit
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
        let doc = json!({"kind":"issue","properties":{"status":"open","prio":3,"tags":["a","b"]}});
        let f = ListFilter(vec![
            ListCondition::Compare { field: fp(&["properties","status"]), op: CompareOp::Eq, value: raw(json!("open")) },
            ListCondition::Compare { field: fp(&["properties","prio"]), op: CompareOp::Ge, value: raw(json!(2)) },
            ListCondition::Contains { field: fp(&["properties","tags"]), value: raw(json!("b")) },
            ListCondition::Matches { field: fp(&["properties","status"]), pattern: "op*".into(), using: MatchKind::Glob },
        ]);
        assert!(matches(&doc, &f).unwrap());

        let no = ListFilter(vec![ListCondition::Compare {
            field: fp(&["properties","status"]), op: CompareOp::Eq, value: raw(json!("closed")),
        }]);
        assert!(!matches(&doc, &no).unwrap());
    }

    #[test]
    fn has_missing_istype() {
        let doc = json!({"kind":"issue","type":{"id":"issue"},"properties":{"a":1}});
        assert!(matches(&doc, &ListFilter(vec![ListCondition::Has { field: fp(&["properties","a"]) }])).unwrap());
        assert!(matches(&doc, &ListFilter(vec![ListCondition::Missing { field: fp(&["properties","z"]) }])).unwrap());
        assert!(matches(&doc, &ListFilter(vec![ListCondition::IsType { r#type: RelativeId("issue".into()), exact: true }])).unwrap());
    }
}
