//! The single shared RFC 6902 (JSON Patch) applier, over `serde_json::Value`,
//! with the RFC 6901 (JSON Pointer) resolution it needs. Supports `add`, `remove`, `replace`,
//! `move`, `copy`, and `test`.
//!
//! At the BDP layer a 0.2.3 `patch` is a delta over the ROOT-ADDRESSED representation
//! `{ "body": .., "metadata": .., "type": .., "authority": .. }` — the four [`PATCHABLE_ROOTS`].
//! Pre-0.2.3 the document was `{ "properties": .., "metadata": .. }` and `type`/`authority` were
//! unreachable. Backends on the 0.2.3 shape call [`apply_representation_patch`], never
//! [`apply_patch`] directly, so the read-only envelope is enforced in ONE place.
//!
//! Factored out of the fs backend's pointer module so that fs/pg/terminus share ONE applier
//! with identical semantics — divergent per-backend patch behavior is precisely what the
//! conformance suite flags. Keep this the only copy; backends depend on it rather than reimplement.
//! Change semantics here deliberately, since every backend inherits the change at once.

use serde_json::{Number, Value};

/// Whether two documents are equal AS JSON VALUES, which decides whether a write changed anything
/// (core.lumen#Rev, bdp#816): member order and whitespace do not count, numbers compare by numeric
/// value, strings by their characters.
pub fn json_equal(a: &Value, b: &Value) -> bool {
    json_equal_by(a, b, numbers_equal)
}

/// Compare JSON trees with a caller-selected numeric policy. Callers must
/// establish lossless numeric admission before discarding the raw tokens.
pub fn json_equal_by(a: &Value, b: &Value, numbers: fn(&Number, &Number) -> bool) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => numbers(a, b),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| json_equal_by(a, b, numbers))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|w| json_equal_by(v, w, numbers)))
        }
        _ => a == b,
    }
}

/// [`json_equal`] over JSON text. Text that does not parse equals nothing.
pub fn json_text_equal(a: &str, b: &str) -> bool {
    match (serde_json::from_str::<Value>(a), serde_json::from_str::<Value>(b)) {
        (Ok(a), Ok(b)) => json_equal(&a, &b),
        _ => false,
    }
}

/// `1`, `1.0` and `1e0` are one number. `serde_json`'s own equality says otherwise.
fn numbers_equal(a: &Number, b: &Number) -> bool {
    let int = |n: &Number| n.as_i64().map(i128::from).or_else(|| n.as_u64().map(i128::from));
    let float_is = |n: &Number, i: i128| n.as_f64().is_some_and(|f| f.fract() == 0.0 && f as i128 == i);
    match (int(a), int(b)) {
        (Some(a), Some(b)) => a == b,
        (Some(i), None) => float_is(b, i),
        (None, Some(i)) => float_is(a, i),
        (None, None) => a.as_f64() == b.as_f64(),
    }
}

/// The four roots of a 0.2.3 BDP resource representation that a `patch` may address. Everything
/// else about a resource — the immutable envelope `/id`, `/provenance`, `/createdAt`, the computed
/// `/rev` — is read-only and is not part of the patch document at all.
pub const PATCHABLE_ROOTS: [&str; 4] = ["body", "metadata", "type", "authority"];

/// Apply a patch to a BDP resource representation, refusing any op that addresses outside
/// [`PATCHABLE_ROOTS`] BEFORE any op is applied.
///
/// NOT guarded here: a property declared `computed` or `serviceManaged` that lives INSIDE one of
/// the four roots, e.g. `/body/wordCount`.
///
/// Settled 2026-11-24. The access modes were ruled to narrow to `{computed, serviceManaged}` for
/// 0.2.3, dropping `initOnly` and `readOnly` and deferring any rename; `core.lumen`'s `patch`
/// obligation then reads "a patch whose path names an envelope member, the whole-document root,
/// or a property declared `computed` or `serviceManaged` faults — for ANY JSON Patch operation,
/// and for the `from` pointer of `move`/`copy`", while the access-mode rule's ignored-never-
/// faulted sentence now covers `create`/`put` only. So: FAULTS under `patch`, IGNORED on
/// `create`/`put`, both modes alike.
///
/// That resolved a normative-vs-normative contradiction without overturning either sentence —
/// the round-trip rationale ("so a `get` → `put` round-trip of a whole representation is safe")
/// reaches `create`/`put` and not `patch`, which names its path deliberately.
///
/// Merged to `gastownhall/bdp` main at `32850ad3` (#439 then #440), verified there: the narrowed
/// ignore clause, the widened `patch` obligation, and `PropertyDeclaration` carrying `computed` and
/// `serviceManaged` alone. The scoping of the ignore clause to `create`/`put` was a separate
/// addition on top of the ruling, ratified explicitly in `issuecomment-7138292108` (#439's approval
/// is `-7138291524`) on the grounds that reverting it would govern `patch` twice in opposite
/// directions.
///
/// This applier implements none of it: it is handed a document and a patch, and nothing here
/// models a type's access modes, so it cannot tell a declared property from an ordinary one.
/// Closing the gap means threading the type's property declarations in, not changing the pointer
/// check — the pointer check is about which roots exist in the representation, a different
/// question.
///
/// Not-in-the-document is NOT the same as not-writable, which is the trap this function closes.
/// `replace /id` fails on its own, because RFC 6902 `replace` requires an existing target — but
/// RFC 6902 `add` CREATES its target, so `add /id` used to apply cleanly to the scratch document,
/// get silently dropped by the writeback (which reads only the four roots), and still mint a
/// revision reporting success. Whether the envelope was protected depended on which op a client
/// chose. A whole-document `add ""` was worse: it replaced the root, so the writeback found none
/// of the four roots and nulled the resource out.
pub fn apply_representation_patch(doc: &mut Value, patch: &Value) -> Result<(), String> {
    let ops = patch.as_array().ok_or_else(|| "patch must be a JSON array".to_string())?;
    for (i, op) in ops.iter().enumerate() {
        // A missing "path"/"from" is apply_one's error to report, not ours.
        for key in ["path", "from"] {
            if let Some(p) = op.get(key).and_then(Value::as_str) {
                check_patchable(p).map_err(|e| format!("patch op {i}: {e}"))?;
            }
        }
    }
    apply_patch(doc, patch)
}

/// `Ok` only if the pointer's first token is one of [`PATCHABLE_ROOTS`]. The whole-document
/// pointer `""` has no first token, so it is refused too.
fn check_patchable(pointer: &str) -> Result<(), String> {
    let tokens = parse_pointer(pointer)?;
    match tokens.first() {
        Some(root) if PATCHABLE_ROOTS.contains(&root.as_str()) => Ok(()),
        _ => Err(format!(
            "pointer \"{pointer}\" is outside the patchable representation; patch addresses one of \
             {PATCHABLE_ROOTS:?} — the immutable envelope (/id, /provenance, /createdAt) and the \
             computed /rev are read-only"
        )),
    }
}

/// Apply a JSON Patch document (a JSON array of ops) to `doc` in place. All-or-nothing is the
/// caller's job (we mutate a scratch clone); a bad op returns `Err` with a human reason.
///
/// This is the raw RFC 6902 applier, with no notion of a read-only envelope. A backend on the
/// 0.2.3 representation wants [`apply_representation_patch`] instead.
pub fn apply_patch(doc: &mut Value, patch: &Value) -> Result<(), String> {
    apply_patch_with_test(doc, patch, Value::eq)
}

/// Use the same patch engine, supplying equality for the test operation only.
pub fn apply_patch_with_test(
    doc: &mut Value,
    patch: &Value,
    equal: fn(&Value, &Value) -> bool,
) -> Result<(), String> {
    let ops = patch.as_array().ok_or_else(|| "patch must be a JSON array".to_string())?;
    for (i, op) in ops.iter().enumerate() {
        apply_one(doc, op, equal).map_err(|e| format!("patch op {i}: {e}"))?;
    }
    Ok(())
}

fn apply_one(doc: &mut Value, op: &Value, equal: fn(&Value, &Value) -> bool) -> Result<(), String> {
    let kind = op.get("op").and_then(Value::as_str).ok_or("missing \"op\"")?;
    let path = op.get("path").and_then(Value::as_str).ok_or("missing \"path\"")?;
    match kind {
        "add" => {
            let value = op.get("value").cloned().ok_or("\"add\" missing \"value\"")?;
            add(doc, &parse_pointer(path)?, value)
        }
        "remove" => remove(doc, &parse_pointer(path)?).map(|_| ()),
        "replace" => {
            let value = op.get("value").cloned().ok_or("\"replace\" missing \"value\"")?;
            // Replace requires the target to exist.
            get(doc, &parse_pointer(path)?).ok_or("\"replace\" target does not exist")?;
            remove(doc, &parse_pointer(path)?)?;
            add(doc, &parse_pointer(path)?, value)
        }
        "test" => {
            let want = op.get("value").ok_or("\"test\" missing \"value\"")?;
            let got = get(doc, &parse_pointer(path)?).ok_or("\"test\" target does not exist")?;
            if equal(got, want) {
                Ok(())
            } else {
                Err("\"test\" failed".to_string())
            }
        }
        "move" => {
            let from = op.get("from").and_then(Value::as_str).ok_or("\"move\" missing \"from\"")?;
            let val = remove(doc, &parse_pointer(from)?)?;
            add(doc, &parse_pointer(path)?, val)
        }
        "copy" => {
            let from = op.get("from").and_then(Value::as_str).ok_or("\"copy\" missing \"from\"")?;
            let val = get(doc, &parse_pointer(from)?).ok_or("\"copy\" source does not exist")?.clone();
            add(doc, &parse_pointer(path)?, val)
        }
        other => Err(format!("unsupported op \"{other}\"")),
    }
}

/// Parse an RFC 6901 pointer into unescaped tokens. `""` => the whole document (empty token list).
fn parse_pointer(p: &str) -> Result<Vec<String>, String> {
    if p.is_empty() {
        return Ok(vec![]);
    }
    if !p.starts_with('/') {
        return Err(format!("pointer \"{p}\" must start with '/'"));
    }
    Ok(p[1..]
        .split('/')
        .map(|t| t.replace("~1", "/").replace("~0", "~"))
        .collect())
}

/// Resolve a pointer to a shared reference.
fn get<'a>(doc: &'a Value, tokens: &[String]) -> Option<&'a Value> {
    let mut cur = doc;
    for t in tokens {
        cur = match cur {
            Value::Object(m) => m.get(t)?,
            Value::Array(a) => a.get(t.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cur)
}

/// Resolve the parent of the final token, mutably.
fn parent_mut<'a>(doc: &'a mut Value, tokens: &[String]) -> Option<&'a mut Value> {
    let mut cur = doc;
    for t in &tokens[..tokens.len() - 1] {
        cur = match cur {
            Value::Object(m) => m.get_mut(t)?,
            Value::Array(a) => a.get_mut(t.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cur)
}

/// RFC 6902 `add`: into an object this is insert/replace-by-key; into an array it inserts at the
/// index (or appends for `-`). The whole-document target replaces the root.
fn add(doc: &mut Value, tokens: &[String], value: Value) -> Result<(), String> {
    if tokens.is_empty() {
        *doc = value;
        return Ok(());
    }
    let last = &tokens[tokens.len() - 1];
    let parent = parent_mut(doc, tokens).ok_or("add: parent path does not exist")?;
    match parent {
        Value::Object(m) => {
            m.insert(last.clone(), value);
            Ok(())
        }
        Value::Array(a) => {
            if last == "-" {
                a.push(value);
                Ok(())
            } else {
                let idx = last.parse::<usize>().map_err(|_| "add: bad array index")?;
                if idx > a.len() {
                    return Err("add: array index out of bounds".to_string());
                }
                a.insert(idx, value);
                Ok(())
            }
        }
        _ => Err("add: parent is not an object or array".to_string()),
    }
}

/// RFC 6902 `remove`: returns the removed value (used by `move`).
fn remove(doc: &mut Value, tokens: &[String]) -> Result<Value, String> {
    if tokens.is_empty() {
        let old = std::mem::replace(doc, Value::Null);
        return Ok(old);
    }
    let last = &tokens[tokens.len() - 1];
    let parent = parent_mut(doc, tokens).ok_or("remove: parent path does not exist")?;
    match parent {
        Value::Object(m) => m.remove(last).ok_or_else(|| "remove: key not found".to_string()),
        Value::Array(a) => {
            let idx = last.parse::<usize>().map_err(|_| "remove: bad array index")?;
            if idx >= a.len() {
                return Err("remove: array index out of bounds".to_string());
            }
            Ok(a.remove(idx))
        }
        _ => Err("remove: parent is not an object or array".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn add_replace_remove() {
        let mut doc = json!({"properties": {"status": "open"}, "metadata": {}});
        apply_patch(&mut doc, &json!([{"op":"replace","path":"/properties/status","value":"closed"}])).unwrap();
        apply_patch(&mut doc, &json!([{"op":"add","path":"/properties/assignee","value":"ada"}])).unwrap();
        apply_patch(&mut doc, &json!([{"op":"add","path":"/metadata/tags","value":["x"]}])).unwrap();
        apply_patch(&mut doc, &json!([{"op":"add","path":"/metadata/tags/-","value":"y"}])).unwrap();
        apply_patch(&mut doc, &json!([{"op":"remove","path":"/properties/status"}])).unwrap();
        assert_eq!(doc, json!({
            "properties": {"assignee": "ada"},
            "metadata": {"tags": ["x", "y"]}
        }));
    }

    #[test]
    fn test_op_and_failures() {
        let mut doc = json!({"properties": {"n": 1}, "metadata": {}});
        assert!(apply_patch(&mut doc.clone(), &json!([{"op":"test","path":"/properties/n","value":1}])).is_ok());
        assert!(apply_patch(&mut doc, &json!([{"op":"test","path":"/properties/n","value":2}])).is_err());
        // replace on a missing target fails
        assert!(apply_patch(&mut json!({"properties":{},"metadata":{}}),
            &json!([{"op":"replace","path":"/properties/x","value":1}])).is_err());
    }

    fn rep() -> Value {
        json!({"body": {"n": 1}, "metadata": {}, "type": "Task", "authority": null})
    }

    /// Every patchable root is reachable, so the guard refuses the envelope and nothing else.
    #[test]
    fn representation_patch_allows_every_patchable_root() {
        for (path, value) in [
            ("/body/n", json!(2)),
            ("/metadata/tag", json!("x")),
            ("/type", json!("issue/bug")),
            ("/authority", json!({"scope": "types", "id": "Task"})),
        ] {
            let mut doc = rep();
            apply_representation_patch(&mut doc, &json!([{"op":"add","path":path,"value":value}]))
                .unwrap_or_else(|e| panic!("{path} should be patchable: {e}"));
        }
    }

    /// The asymmetry the guard exists to kill: `add` CREATES its target, so before the guard
    /// `add /id` applied cleanly while `replace /id` failed. Both must fault, and for the same
    /// reason rather than by accident.
    #[test]
    fn representation_patch_refuses_the_immutable_envelope() {
        for path in ["/id", "/provenance", "/createdAt", "/rev", "/createdAt/year"] {
            for op in ["add", "replace", "test"] {
                let mut doc = rep();
                let err = apply_representation_patch(
                    &mut doc,
                    &json!([{"op":op,"path":path,"value":"evil"}]),
                )
                .expect_err("{op} {path} must fault");
                assert!(err.contains("outside the patchable representation"), "{op} {path}: {err}");
                assert_eq!(doc, rep(), "{op} {path} must not touch the document");
            }
        }
    }

    /// `remove` takes no value, and `move`/`copy` carry a second pointer in `from` — an escape
    /// hatch if only `path` were checked.
    #[test]
    fn representation_patch_checks_remove_and_the_from_pointer() {
        let cases = [
            json!([{"op":"remove","path":"/id"}]),
            json!([{"op":"move","from":"/id","path":"/body/stolen"}]),
            json!([{"op":"copy","from":"/provenance","path":"/body/stolen"}]),
            json!([{"op":"move","from":"/body/n","path":"/id"}]),
        ];
        for patch in cases {
            let mut doc = rep();
            assert!(
                apply_representation_patch(&mut doc, &patch).is_err(),
                "must fault: {patch}"
            );
            assert_eq!(doc, rep(), "must not touch the document: {patch}");
        }
    }

    /// The whole-document pointer has no first token. Left open it was the worst case of all:
    /// `add ""` replaced the root, so a writeback reading the four roots found none of them.
    #[test]
    fn representation_patch_refuses_the_whole_document_root() {
        let mut doc = rep();
        assert!(apply_representation_patch(&mut doc, &json!([{"op":"add","path":"","value":{"id":"evil"}}])).is_err());
        assert_eq!(doc, rep());
        // The raw applier still does it, which is why backends must not call it.
        let mut raw = rep();
        apply_patch(&mut raw, &json!([{"op":"add","path":"","value":{"id":"evil"}}])).unwrap();
        assert_eq!(raw, json!({"id": "evil"}), "the raw applier has no envelope guard");
    }

    /// The guard runs over every op before any is applied, so a legal op cannot land when a later
    /// op in the same patch is refused.
    #[test]
    fn representation_patch_refuses_before_applying_anything() {
        let mut doc = rep();
        let err = apply_representation_patch(
            &mut doc,
            &json!([{"op":"replace","path":"/body/n","value":2},{"op":"add","path":"/id","value":"evil"}]),
        )
        .expect_err("the envelope op must sink the whole patch");
        assert!(err.starts_with("patch op 1:"), "names the offending op: {err}");
        assert_eq!(doc, rep(), "the legal op must not have landed");
    }
}

#[cfg(test)]
mod equality_tests {
    use super::json_text_equal;

    #[test]
    fn equality_is_by_json_value() {
        assert!(json_text_equal(r#"{"a":1,"b":[100,"x"]}"#, r#"{ "b": [1e2, "\u0078"], "a": 1.0 }"#));
        assert!(!json_text_equal("1", "1.5"));
        assert!(!json_text_equal("1", r#""1""#));
        assert!(!json_text_equal("9007199254740993", "9007199254740992.0"));
        assert!(!json_text_equal(r#"{"a":null}"#, "{}"));
        assert!(!json_text_equal("[1,2]", "[2,1]"));
    }
}

#[test]
fn legacy_test_and_comparison_defaults_are_independent() {
    let mut doc = serde_json::json!({"x":1});
    let ops = serde_json::json!([{"op":"test","path":"/x","value":1.0}]);
    assert!(json_equal(&doc["x"], &ops[0]["value"]));
    assert!(apply_patch(&mut doc, &ops).is_err());
    assert!(apply_patch_with_test(&mut doc, &ops, json_equal).is_ok());
}
