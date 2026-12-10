//! stdlib `query` — the Core-vocabulary read evaluated by the binding over a drained snapshot
//! (gastownhall/bdp#806, #804 §2.7 channel substrate).
//!
//! This is a straight port of the reference stand-in `playtest/rc4/queryproxy.py` — its `matches`,
//! `holds` and `order` — onto `serde_json::Value`, so the reference client (`bd`) sees the same
//! answers from this binding that it already accepts from the stand-in. The binding drains every
//! current resource through `list`, evaluates a `QueryExpr` over each serialized representation,
//! orders the survivors, keeps the first page as `initial`, and seeds the remainder into a `source`
//! channel the caller walks with `pull`.
//!
//! WHY HERE, NOT IN A SCOPE. `query` is a BINDING operation (like `reflect`): it works over the
//! `rep<any>` JSON a scope already produces, so it needs no per-backend code and no new trait read.
//! The one thing it cannot do generically is PARK the tail — that rides [`p::BdpScope::seed_query_channel`],
//! which a scope with a channel substrate answers and others decline.
//!
//! THE LEAVES ARE BOUND BY `ListCaps.conditions` (Lydia's rule): a `cond` whose condition kind the
//! scope does not advertise is refused, because `query`'s leaf grammar is `list`'s advertised one.

use serde_json::Value;

/// A fault raised while parsing or evaluating a query. `malformed` picks `malformed-request`;
/// otherwise the binding answers `invalid-parameter`. (The two client-visible refusals the
/// conformance check exercises — an expression with `--cursor`, and an unknown field — are refused
/// by `bd` itself before a request is sent, so these server-side faults are the untested tail.)
#[derive(Debug)]
pub struct QueryError {
    pub malformed: bool,
    pub detail: String,
}

impl QueryError {
    fn malformed(detail: impl Into<String>) -> Self {
        Self { malformed: true, detail: detail.into() }
    }
    fn invalid(detail: impl Into<String>) -> Self {
        Self { malformed: false, detail: detail.into() }
    }
}

/// One `--sort` term: a field path and whether it reverses.
#[derive(Debug)]
pub struct SortKey {
    pub field: Vec<String>,
    pub desc: bool,
}

/// The parsed call arguments. `select`/`scope` are accepted and ignored (the stand-in does the
/// same): `query` here evaluates the whole current state and projects nothing.
#[derive(Debug)]
pub struct QueryArgs {
    pub where_expr: Value,
    pub sort: Vec<SortKey>,
    pub limit: usize,
}

/// The default page size when `limit` is absent — the stand-in's `given.get("limit", 50)`.
pub const DEFAULT_LIMIT: usize = 50;

/// Parse the `Request.arguments` of a `query` call. `where` is required; `limit`, when present,
/// must be a whole number `>= 1`; `sort` is a list of `{field, order}`.
pub fn parse_args(request_body: &[u8]) -> Result<QueryArgs, QueryError> {
    let body: Value = serde_json::from_slice(request_body)
        .map_err(|e| QueryError::malformed(format!("call body is not JSON: {e}")))?;
    let args = body.get("arguments").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut given: std::collections::BTreeMap<String, Value> = std::collections::BTreeMap::new();
    for a in &args {
        let name = a.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
        let value = a.get("value").cloned().unwrap_or(Value::Null);
        given.insert(name, value);
    }
    for name in given.keys() {
        if !matches!(name.as_str(), "scope" | "where" | "sort" | "select" | "limit") {
            return Err(QueryError::invalid(format!("query takes no argument {name:?}")));
        }
    }
    let where_expr = given
        .get("where")
        .cloned()
        .ok_or_else(|| QueryError::malformed("query needs a where"))?;

    // `limit` defaults to 50, and a present value must be a whole number 1 or more (a JSON bool is
    // not a number here, matching the stand-in's `isinstance(limit, bool)` guard).
    let limit = match given.get("limit") {
        None | Some(Value::Null) => DEFAULT_LIMIT,
        Some(Value::Number(n)) => {
            let as_u = n.as_u64().filter(|v| *v >= 1);
            match as_u {
                Some(v) => v as usize,
                None => return Err(QueryError::invalid("limit is a whole number, 1 or more")),
            }
        }
        Some(_) => return Err(QueryError::invalid("limit is a whole number, 1 or more")),
    };

    let mut sort = Vec::new();
    if let Some(s) = given.get("sort") {
        if let Some(arr) = s.as_array() {
            for term in arr {
                let field = term
                    .get("field")
                    .and_then(Value::as_array)
                    .map(|segs| segs.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                    .unwrap_or_default();
                let desc = term.get("order").and_then(Value::as_str) == Some("desc");
                sort.push(SortKey { field, desc });
            }
        } else if !s.is_null() {
            return Err(QueryError::invalid("sort is a list of {field, order}"));
        }
    }

    Ok(QueryArgs { where_expr, sort, limit })
}

/// Parse the `Request.arguments` of a `count` call. `where` is OPTIONAL (absent ⇒ count the whole
/// state), evaluated by [`matches`] exactly as `query`'s is. `scope`/`select` are accepted and
/// ignored, as in `query`. `groupBy` is REFUSED: grouped counts are a proposed trial (bd's
/// `BD_BDP_COUNT_GROUPBY`, gastownhall/bdp gap 1) that this build does not implement, so a grouped
/// request is refused outright rather than silently answered with an ungrouped total — an
/// advertised capability governs behaviour (core.lumen:1654). Any other argument is also refused.
pub fn parse_count_args(request_body: &[u8]) -> Result<Option<Value>, QueryError> {
    let body: Value = serde_json::from_slice(request_body)
        .map_err(|e| QueryError::malformed(format!("call body is not JSON: {e}")))?;
    let args = body.get("arguments").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut where_expr: Option<Value> = None;
    for a in &args {
        let name = a.get("name").and_then(Value::as_str).unwrap_or_default();
        let value = a.get("value").cloned().unwrap_or(Value::Null);
        match name {
            "where" => {
                if !value.is_null() {
                    where_expr = Some(value);
                }
            }
            "scope" | "select" => {}
            "groupBy" => {
                return Err(QueryError::invalid(
                    "this build does not implement `groupBy`; it answers an ungrouped total only",
                ))
            }
            other => return Err(QueryError::invalid(format!("count takes no argument {other:?}"))),
        }
    }
    Ok(where_expr)
}

/// `at(resource, path)` — walk a field path. A segment that is absent, or lands on a JSON `null`,
/// reads as "missing" (`None`), exactly as the stand-in treats `MISSING`/`None` alike.
fn lookup<'a>(resource: &'a Value, path: &[String]) -> Option<&'a Value> {
    let mut cur = resource;
    for seg in path {
        cur = cur.as_object()?.get(seg)?;
        if cur.is_null() {
            return None;
        }
    }
    Some(cur)
}

/// The wire condition kinds (`WireCondition`'s tags) a scope advertises, derived from
/// `ListCaps.conditions`, so a `cond` leaf of any other kind is refused.
pub fn allowed_condition_kinds(advertised: &[bdp_primitives::ConditionKind]) -> Vec<&'static str> {
    use bdp_primitives::ConditionKind as K;
    advertised
        .iter()
        .flat_map(|k| match k {
            K::Compare => ["compare"].as_slice(),
            K::Matches => ["matches"].as_slice(),
            K::Has => ["has"].as_slice(),
            K::Missing => ["missing"].as_slice(),
            K::Contains => ["contains"].as_slice(),
            K::ContainsAny => ["containsAny"].as_slice(),
            K::Excludes => ["excludes"].as_slice(),
            // Both spellings the stand-in accepts for the type test.
            K::IsType => ["isType", "is-type"].as_slice(),
        })
        .copied()
        .collect()
}

/// Can `a` and `b` be compared with `<`/`<=`/`>`/`>=`/`==` without a type clash? The stand-in
/// refuses a bool-vs-nonbool or str-vs-nonstr comparison (`isinstance(v,bool) != isinstance(w,bool)
/// or isinstance(v,str) != isinstance(w,str)`).
fn comparable(a: &Value, b: &Value) -> bool {
    a.is_boolean() == b.is_boolean() && a.is_string() == b.is_string()
}

/// Order two comparable scalars the way Python's `<` would, for `lt`/`le`/`gt`/`ge`.
fn cmp_scalar(a: &Value, b: &Value) -> Option<std::cmp::Ordering> {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            x.as_f64().and_then(|xf| y.as_f64().map(|yf| xf.partial_cmp(&yf)))?
        }
        (Value::String(x), Value::String(y)) => Some(x.cmp(y)),
        (Value::Bool(x), Value::Bool(y)) => Some(x.cmp(y)),
        _ => None,
    }
}

/// One Core `listCondition` against one resource — the stand-in's `holds`.
fn holds(cond: &Value, resource: &Value, allowed: &[&str]) -> Result<bool, QueryError> {
    let kind = cond.get("kind").and_then(Value::as_str).unwrap_or_default();
    if !allowed.contains(&kind) {
        return Err(QueryError::invalid(format!(
            "condition kind {kind:?} is not in this scope's advertised `ListCaps.conditions`"
        )));
    }

    if kind == "isType" || kind == "is-type" {
        let want = match cond.get("type") {
            Some(Value::Object(o)) => o.get("type").and_then(Value::as_str).unwrap_or_default(),
            Some(Value::String(s)) => s.as_str(),
            _ => "",
        };
        let got = resource.get("type").and_then(Value::as_str).unwrap_or_default();
        let is_a = cond.get("match").and_then(Value::as_str).unwrap_or("is-a") == "is-a";
        return Ok(got == want || (is_a && got.starts_with(&format!("{want}/"))));
    }

    let field: Vec<String> = cond
        .get("field")
        .and_then(Value::as_array)
        .map(|segs| segs.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    let v = lookup(resource, &field);

    match kind {
        "has" => return Ok(v.is_some()),
        "missing" => return Ok(v.is_none()),
        _ => {}
    }

    // Every remaining kind reads a present value; an absent member is a non-match (so `ne` of an
    // absent member is false here, and `NOT eq` — which is how `!=` arrives — is true).
    let Some(v) = v else { return Ok(false) };

    match kind {
        "compare" => {
            let op = cond.get("op").and_then(Value::as_str).unwrap_or_default();
            let w = cond.get("value").cloned().unwrap_or(Value::Null);
            if op == "in" {
                let found = w.as_array().is_some_and(|arr| arr.iter().any(|e| e == v));
                return Ok(found);
            }
            if !comparable(v, &w) {
                return Ok(false);
            }
            Ok(match op {
                "eq" => *v == w,
                "ne" => *v != w,
                "lt" => cmp_scalar(v, &w) == Some(std::cmp::Ordering::Less),
                "le" => matches!(cmp_scalar(v, &w), Some(std::cmp::Ordering::Less | std::cmp::Ordering::Equal)),
                "gt" => cmp_scalar(v, &w) == Some(std::cmp::Ordering::Greater),
                "ge" => matches!(cmp_scalar(v, &w), Some(std::cmp::Ordering::Greater | std::cmp::Ordering::Equal)),
                other => return Err(QueryError::malformed(format!("no compare op {other:?}"))),
            })
        }
        "matches" => {
            let Some(s) = v.as_str() else { return Ok(false) };
            let pattern = cond.get("pattern").and_then(Value::as_str).unwrap_or_default();
            match cond.get("using").and_then(Value::as_str) {
                Some("substring") => Ok(s.to_lowercase().contains(&pattern.to_lowercase())),
                Some("glob") => Ok(glob_match(pattern, s)),
                _ => Err(QueryError::invalid("the binding matches by substring or glob only")),
            }
        }
        "contains" | "excludes" => {
            let w = cond.get("value").cloned().unwrap_or(Value::Null);
            let has = v.as_array().is_some_and(|arr| arr.iter().any(|e| *e == w));
            Ok(if kind == "contains" { has } else { !has })
        }
        other => Err(QueryError::malformed(format!("no condition kind {other:?}"))),
    }
}

/// Case-sensitive shell glob (`*`, `?`, `[...]`), matching Python's `fnmatch.fnmatchcase`
/// closely enough for the character classes a filter uses. Implemented directly to avoid a crate
/// dependency for one leaf kind.
fn glob_match(pattern: &str, text: &str) -> bool {
    fn inner(p: &[char], t: &[char]) -> bool {
        match p.first() {
            None => t.is_empty(),
            Some('*') => inner(&p[1..], t) || (!t.is_empty() && inner(p, &t[1..])),
            Some('?') => !t.is_empty() && inner(&p[1..], &t[1..]),
            Some('[') => {
                // A character class `[...]`, optionally negated with `!`.
                if t.is_empty() {
                    return false;
                }
                let mut i = 1;
                let negate = p.get(i) == Some(&'!');
                if negate {
                    i += 1;
                }
                let mut set = Vec::new();
                while i < p.len() && p[i] != ']' {
                    // A range `a-z`.
                    if p.get(i + 1) == Some(&'-') && p.get(i + 2).is_some_and(|c| *c != ']') {
                        for c in (p[i] as u32)..=(p[i + 2] as u32) {
                            if let Some(ch) = char::from_u32(c) {
                                set.push(ch);
                            }
                        }
                        i += 3;
                    } else {
                        set.push(p[i]);
                        i += 1;
                    }
                }
                if i >= p.len() {
                    // Unterminated class: treat `[` literally.
                    return t[0] == '[' && inner(&p[1..], &t[1..]);
                }
                let hit = set.contains(&t[0]);
                if hit != negate {
                    inner(&p[i + 1..], &t[1..])
                } else {
                    false
                }
            }
            Some(c) => !t.is_empty() && *c == t[0] && inner(&p[1..], &t[1..]),
        }
    }
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    inner(&p, &t)
}

/// One `QueryExpr` against one resource — the stand-in's `matches`. `all`/`any`/`not`/`cond`;
/// `via` (traversal) is refused, as the stand-in refuses it.
pub fn matches(expr: &Value, resource: &Value, allowed: &[&str]) -> Result<bool, QueryError> {
    let kind = expr.get("kind").and_then(Value::as_str).unwrap_or_default();
    match kind {
        "all" => {
            for sub in expr.get("of").and_then(Value::as_array).into_iter().flatten() {
                if !matches(sub, resource, allowed)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        "any" => {
            for sub in expr.get("of").and_then(Value::as_array).into_iter().flatten() {
                if matches(sub, resource, allowed)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        "not" => {
            let inner = expr.get("expr").cloned().unwrap_or(Value::Null);
            Ok(!matches(&inner, resource, allowed)?)
        }
        "cond" => {
            let c = expr.get("condition").cloned().unwrap_or(Value::Object(Default::default()));
            holds(&c, resource, allowed)
        }
        "via" => Err(QueryError::invalid("the binding does not traverse (`via`)")),
        other => Err(QueryError::malformed(format!("no expression kind {other:?}"))),
    }
}

/// A sort position for one scalar: absent (and non-scalar) values sort FIRST, as the stand-in's
/// `(0, 0)` vs `(1, v)` key does; among present scalars, ordering is by kind then value.
#[derive(PartialEq)]
enum SortPos {
    Absent,
    Bool(bool),
    Num(f64),
    Str(String),
}

impl SortPos {
    fn of(v: Option<&Value>) -> Self {
        match v {
            Some(Value::Bool(b)) => SortPos::Bool(*b),
            Some(Value::Number(n)) => n.as_f64().map(SortPos::Num).unwrap_or(SortPos::Absent),
            Some(Value::String(s)) => SortPos::Str(s.clone()),
            // Absent, null, object or array — the stand-in's "absent" bucket.
            _ => SortPos::Absent,
        }
    }
    fn rank(&self) -> u8 {
        match self {
            SortPos::Absent => 0,
            SortPos::Bool(_) => 1,
            SortPos::Num(_) => 2,
            SortPos::Str(_) => 3,
        }
    }
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match (self, other) {
            (SortPos::Bool(a), SortPos::Bool(b)) => a.cmp(b),
            (SortPos::Num(a), SortPos::Num(b)) => a.partial_cmp(b).unwrap_or(Ordering::Equal),
            (SortPos::Str(a), SortPos::Str(b)) => a.cmp(b),
            _ => self.rank().cmp(&other.rank()),
        }
    }
}

/// Order rows in place by the sort keys — the stand-in's `order`: a STABLE sort per key, applied
/// from the LAST key to the first, so the first key is primary. `desc` reverses that key.
pub fn order(rows: &mut [Value], sort: &[SortKey]) {
    for key in sort.iter().rev() {
        // `sort_by` is stable, which is what makes applying keys back-to-front compose into a
        // multi-key order.
        rows.sort_by(|a, b| {
            let ord = SortPos::of(lookup(a, &key.field)).cmp(&SortPos::of(lookup(b, &key.field)));
            if key.desc {
                ord.reverse()
            } else {
                ord
            }
        });
    }
}

/// The DEFAULT order when no `sort` is given: by `id.id`, the same order a plain `list` returns.
/// `query` is a stdlib operation over ANY type, so the reference does NOT bake in bd's
/// issue-specific `body.priority` ordering — #806 states no default order for `query`. bd always
/// sends an explicit `sort` (its own default is body.priority then id.id), so a bd client is
/// unaffected; a client that sends no `sort` gets a stable, total id order. (Lydia, #806, 12-10.)
pub fn default_sort() -> Vec<SortKey> {
    vec![SortKey { field: vec!["id".into(), "id".into()], desc: false }]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rep(id: &str, priority: i64, title: &str, assignee: Option<&str>) -> Value {
        let mut body = serde_json::Map::new();
        body.insert("priority".into(), json!(priority));
        body.insert("title".into(), json!(title));
        if let Some(a) = assignee {
            body.insert("assignee".into(), json!(a));
        }
        json!({ "id": { "id": id }, "type": "issue/bug", "body": Value::Object(body) })
    }

    const ALL: &[&str] = &["compare", "matches", "has", "missing", "isType", "is-type"];

    #[test]
    fn compare_le_matches_only_in_range() {
        let r = rep("a", 1, "t", None);
        let e = json!({"kind":"cond","condition":{"kind":"compare","field":["body","priority"],"op":"le","value":1}});
        assert!(matches(&e, &r, ALL).unwrap());
        let r2 = rep("b", 2, "t", None);
        assert!(!matches(&e, &r2, ALL).unwrap());
    }

    #[test]
    fn not_eq_returns_rows_lacking_the_member() {
        // `assignee != nobody` arrives as not(eq); a row with no assignee is a non-match for eq,
        // so NOT makes it a match.
        let e = json!({"kind":"not","expr":{"kind":"cond","condition":{"kind":"compare","field":["body","assignee"],"op":"eq","value":"nobody"}}});
        let without = rep("a", 1, "t", None);
        let with = rep("b", 1, "t", Some("sam"));
        assert!(matches(&e, &without, ALL).unwrap());
        assert!(matches(&e, &with, ALL).unwrap());
    }

    #[test]
    fn or_and_not() {
        let e = json!({"kind":"all","of":[
            {"kind":"any","of":[
                {"kind":"cond","condition":{"kind":"compare","field":["body","priority"],"op":"eq","value":0}},
                {"kind":"cond","condition":{"kind":"compare","field":["body","priority"],"op":"eq","value":3}}
            ]},
            {"kind":"not","expr":{"kind":"cond","condition":{"kind":"compare","field":["body","priority"],"op":"eq","value":3}}}
        ]});
        assert!(matches(&e, &rep("a", 0, "t", None), ALL).unwrap());
        assert!(!matches(&e, &rep("b", 3, "t", None), ALL).unwrap());
        assert!(!matches(&e, &rep("c", 1, "t", None), ALL).unwrap());
    }

    #[test]
    fn default_order_is_by_id() {
        let mut rows = vec![rep("c", 2, "c", None), rep("a", 0, "a", None), rep("b", 1, "b", None)];
        order(&mut rows, &default_sort());
        let ids: Vec<&str> = rows.iter().map(|r| r["id"]["id"].as_str().unwrap()).collect();
        assert_eq!(ids, vec!["a", "b", "c"]);
    }

    #[test]
    fn sort_title_reverse() {
        let mut rows = vec![rep("a", 0, "alpha", None), rep("b", 0, "gamma", None), rep("c", 0, "beta", None)];
        order(&mut rows, &[SortKey { field: vec!["body".into(), "title".into()], desc: true }]);
        let titles: Vec<&str> = rows.iter().map(|r| r["body"]["title"].as_str().unwrap()).collect();
        assert_eq!(titles, vec!["gamma", "beta", "alpha"]);
    }

    #[test]
    fn unadvertised_leaf_is_refused() {
        let e = json!({"kind":"cond","condition":{"kind":"matches","field":["body","title"],"pattern":"x","using":"substring"}});
        assert!(matches(&e, &rep("a", 0, "t", None), &["compare"]).is_err());
    }

    #[test]
    fn missing_where_is_malformed() {
        let err = parse_args(br#"{"arguments":[],"idempotencyKey":"k"}"#).unwrap_err();
        assert!(err.malformed);
    }

    #[test]
    fn limit_must_be_a_positive_whole_number() {
        let bad = br#"{"arguments":[{"name":"where","value":{"kind":"all","of":[]}},{"name":"limit","value":0}],"idempotencyKey":"k"}"#;
        assert!(parse_args(bad).is_err());
        let ok = br#"{"arguments":[{"name":"where","value":{"kind":"all","of":[]}},{"name":"limit","value":2}],"idempotencyKey":"k"}"#;
        assert_eq!(parse_args(ok).unwrap().limit, 2);
        let def = br#"{"arguments":[{"name":"where","value":{"kind":"all","of":[]}}],"idempotencyKey":"k"}"#;
        assert_eq!(parse_args(def).unwrap().limit, DEFAULT_LIMIT);
    }

    #[test]
    fn count_where_is_optional() {
        let none = br#"{"arguments":[],"idempotencyKey":"k"}"#;
        assert!(parse_count_args(none).unwrap().is_none());
        let some = br#"{"arguments":[{"name":"where","value":{"kind":"all","of":[]}}],"idempotencyKey":"k"}"#;
        assert!(parse_count_args(some).unwrap().is_some());
        // A null `where` reads as absent, not as an expression.
        let null = br#"{"arguments":[{"name":"where","value":null}],"idempotencyKey":"k"}"#;
        assert!(parse_count_args(null).unwrap().is_none());
    }

    #[test]
    fn count_refuses_group_by_and_unknown_args() {
        let grouped = br#"{"arguments":[{"name":"groupBy","value":["body","priority"]}],"idempotencyKey":"k"}"#;
        let e = parse_count_args(grouped).unwrap_err();
        assert!(!e.malformed, "groupBy is a refusal, not malformed");
        let unknown = br#"{"arguments":[{"name":"bogus","value":1}],"idempotencyKey":"k"}"#;
        assert!(parse_count_args(unknown).is_err());
        // `scope`/`select` are accepted and ignored.
        let ignored = br#"{"arguments":[{"name":"select","value":{}},{"name":"scope","value":"x"}],"idempotencyKey":"k"}"#;
        assert!(parse_count_args(ignored).unwrap().is_none());
    }
}
