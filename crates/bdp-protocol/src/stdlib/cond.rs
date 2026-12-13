//! A flat `listCondition`, evaluated against a resource in its wire form (`{ id, type, authority,
//! body, metadata, ... }`), root-addressed as core.lumen says a `FieldPath` is.
//!
//! Copied from `bdp-fs`'s `filter.rs` (2026-12-13), which evaluates the same grammar over the same
//! document; the two should become one function in `bdp-primitives`. Here a regex is evaluated
//! as unsupported, and `is-type` compares the authority id only.

use std::cmp::Ordering;

use bdp_primitives::{ad_hoc_can_be_a, served_scope, CompareOp, FieldPath, Filter, ListCondition, MatchKind, TypeMatch, TypeRef};
use bdp_jsonpatch::json_equal;
use serde_json::Value;

/// `true` iff every condition holds (empty filter => everything matches). `Err` for a condition we
/// recognize but cannot evaluate (e.g. regex, which this backend does not implement).
pub fn matches(doc: &Value, filter: &Filter, types: &Hierarchy) -> Result<bool, String> {
    for cond in &filter.0 {
        if !eval(doc, cond, types)? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub fn eval(doc: &Value, cond: &ListCondition, types: &Hierarchy) -> Result<bool, String> {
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
                MatchKind::Regex => Err("regex matching is not supported by this service's stdlib".into()),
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
        ListCondition::IsType { r#type, r#match } => Ok(is_type(doc, r#type, *r#match, types)),
        ListCondition::Not { condition } => Ok(!eval(doc, condition, types)?),
        ListCondition::ServedFrom { base, condition } => {
            let mut served = doc.clone();
            if let Some(a) = served.get_mut("authority").and_then(Value::as_object_mut) {
                let scope = served_scope(a.get("scope").and_then(Value::as_str), base).to_string();
                a.insert("scope".into(), Value::String(scope));
            }
            eval(&served, condition, types)
        }
    }
}

/// Navigate a `FieldPath` of literal segments. A numeric segment indexes into an array.
pub fn lookup<'a>(doc: &'a Value, path: &FieldPath) -> Option<&'a Value> {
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
pub fn json_cmp(a: &Value, b: &Value) -> Option<Ordering> {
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
        Some(Value::String(s)) => needle.as_str().is_some_and(|n| s.contains(n)),
        _ => false,
    }
}

/// Match the resource's type against a `TypeRef`: its authority when the reference names one, then
/// its type path. Mirrors pg and inmem so the three backends cannot diverge.
/// core.lumen#listCondition `isType`: IS-A reads the resource type's frozen `supertypes` — the
/// type is the leaf or one of them — NOT a type-path prefix scan. A bare type matches under any
/// authority, except that an ad-hoc resource never matches a reserved core type path.
fn is_type(doc: &Value, want: &TypeRef, mode: TypeMatch, types: &Hierarchy) -> bool {
    let Some(path) = doc.get("type").and_then(Value::as_str) else { return false };
    let authority = doc.get("authority").filter(|a| !a.is_null());
    let same_authority = want.authority.as_ref().is_none_or(|w| {
        authority.is_some_and(|a| a.get("id").and_then(Value::as_str) == Some(w.id.0.as_ref()))
    });
    let want_path = want.r#type.0.as_str();
    let ty = match mode {
        TypeMatch::Exact => path == want_path,
        TypeMatch::IsA => {
            (authority.is_some() || ad_hoc_can_be_a(want_path))
                && (path == want_path || types.supertypes(path).iter().any(|s| s == want_path))
        }
    };
    same_authority && ty
}

/// Each type path the scope hosts, and its supertypes nearest first — from the scope's declared
/// types (`BdpScope::types`), each `refines` followed upward. Paths are wire type paths: Core §2.1
/// kebab-cases each segment of a declared name (`issue/Task` is `issue/task`).
#[derive(Debug, Default, Clone)]
pub struct Hierarchy(std::collections::HashMap<String, Vec<String>>);

/// A declared type name as its wire type path: each segment kebab-cased (Core §2.1).
pub fn wire_path(declared: &str) -> String {
    declared
        .split('/')
        .map(|seg| {
            let mut out = String::new();
            for (i, ch) in seg.chars().enumerate() {
                if ch.is_uppercase() {
                    if i > 0 && !out.ends_with('-') {
                        out.push('-');
                    }
                    out.extend(ch.to_lowercase());
                } else {
                    out.push(ch);
                }
            }
            out
        })
        .collect::<Vec<_>>()
        .join("/")
}

impl Hierarchy {
    pub fn of(types: &[bdp_primitives::TypeDecl]) -> Self {
        let parent: std::collections::HashMap<String, String> = types
            .iter()
            .filter_map(|t| {
                let r: Value = serde_json::from_slice(&t.refines.as_ref()?.0).ok()?;
                let to = r.get("type").and_then(Value::as_str).or(r.as_str())?;
                Some((wire_path(&t.member_name), wire_path(to)))
            })
            .collect();
        let mut out = std::collections::HashMap::new();
        for t in types {
            let path = wire_path(&t.member_name);
            let mut chain = Vec::new();
            let mut cur = path.clone();
            while let Some(p) = parent.get(&cur) {
                if p == &path || chain.contains(p) {
                    break;
                }
                chain.push(p.clone());
                cur = p.clone();
            }
            out.insert(path, chain);
        }
        Hierarchy(out)
    }

    pub fn supertypes(&self, path: &str) -> &[String] {
        self.0.get(path).map(Vec::as_slice).unwrap_or(&[])
    }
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

