//! bdp-pack — the pack runtime.
//!
//! A pack (e.g. `memory.lumen`, `issue.lumen`) is ONE implementation at the BDP trait level,
//! backend-independent over any `BdpScope`. This crate holds:
//!   1. the provisional *resolved TypeDescriptor* (mirroring Rachel's Inc2 `ResolvedModel`,
//!      `rachel/kind-construct@bf92d75`) — to be renamed to the §81 `TypeDef` node set at the
//!      Inc3 seam, where the one-source lands; and
//!   2. the dynamic-discovery facade's **validator**: check a bead's `properties` against its
//!      resolved kind. Pure, backend-independent — the same check runs over pg, fs, inmem, dolt,
//!      terminus, because it only reads the resolved model + the JSON value.
//!
//! The validator is the first piece: enforce the pack's declared schema on a write. Registration
//! of the pack's BeadTypes into a scope's discovery, and the `PackRuntime<S: BdpScope>` wrapper
//! that calls this before delegating to the scope, come next (they need `bdp-primitives`).

use serde_json::Value;

// ============================================================================
// Provisional resolved model — a mirror of Rachel's Inc2 output (bf92d75).
// Names track hers for now; we rename to the §81 TypeDef node set in lockstep
// at the Inc3 seam so there is literally one source, not a translation layer.
// ============================================================================

/// Which governance region a kind roots in. (`bead` is the dropped wire token.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Region {
    Bead,
    Generic,
}

/// A whole resolved pack: its kinds and its nominal type aliases.
#[derive(Clone, Debug)]
pub struct ResolvedModel {
    pub kinds: Vec<ResolvedKind>,
    pub nominals: Vec<(String, ResolvedType)>,
}

/// One resolved kind. Its property set is **composed flat** (root → self), so a validator
/// reads one set and never re-walks ancestry (§63/§79).
#[derive(Clone, Debug)]
pub struct ResolvedKind {
    pub name: String,
    pub region: Region,
    /// Full kind-path including the region token, e.g. `["bead","Memory","Constraint"]`.
    pub kind_path: Vec<String>,
    /// Composed flat property set, root → self.
    pub props: Vec<ResolvedProp>,
    /// Sealed → each arm's full subkind kind-path; empty = open.
    pub arms: Vec<Vec<String>>,
}

/// One property on a resolved kind.
#[derive(Clone, Debug)]
pub struct ResolvedProp {
    pub name: String,
    pub optional: bool,
    pub ty: ResolvedType,
    /// Kind-path of the level that declared this prop (for diagnostics; not used in validation).
    pub declared_on: Vec<String>,
}

/// A resolved type node. Ref-ness is explicit (§81) — never sniffed from the value shape.
#[derive(Clone, Debug)]
pub enum ResolvedType {
    /// `"string" | "number" | "bool" | "bytes"`.
    Scalar(String),
    /// A nominal type (`type markdown is string`). `base` is resolved for an in-file alias;
    /// `external` (e.g. `Timestamp`) carries only a marker + name until cross-file linking lands.
    Nominal {
        name: String,
        base: Option<Box<ResolvedType>>,
        external: bool,
    },
    /// An owned reference. `to` is the target kind-path; `external` for a cross-file `resource`.
    Ref { to: Vec<String>, external: bool },
    /// `set<T>`. `on` carries the set's collection discriminator (unused by validation).
    Set {
        element: Box<ResolvedType>,
        on: Option<String>,
    },
    /// A refined type: `{0..4}`, `{minLength:1}`, `{acyclic}`, …
    Refined {
        inner: Box<ResolvedType>,
        refinement: Refinement,
    },
}

/// The structured refinement on a `Refined` node.
#[derive(Clone, Debug, Default)]
pub struct Refinement {
    /// Boolean flags, e.g. `"acyclic"` (structural — enforced by the scope's apply, not here).
    pub flags: Vec<String>,
    /// Named refinements, e.g. `("minLength","1")`, `("maxLength","255")`, `("minSize","1")`,
    /// `("min","0")`, `("max","…")`.
    pub kv: Vec<(String, String)>,
    /// A bound range, e.g. `{0..4}` → `(0.0, 4.0)`.
    pub range: Option<(f64, f64)>,
}

impl Refinement {
    fn flag(&self, name: &str) -> bool {
        self.flags.iter().any(|f| f == name)
    }
    fn get(&self, key: &str) -> Option<&str> {
        self.kv.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
    fn get_num(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(|v| v.parse().ok())
    }
}

// ============================================================================
// Validation — the dynamic-discovery facade's enforcement, pure over (kind, JSON).
// ============================================================================

/// A single schema violation, with a path to the offending value.
#[derive(Clone, Debug, PartialEq)]
pub struct Violation {
    /// Path to the offending value, e.g. `"priority"` or `"blocks[2]"`.
    pub path: String,
    pub kind: ViolationKind,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ViolationKind {
    MissingRequired,
    UnknownProperty,
    WrongType { expected: String, got: String },
    NotARef,
    OutOfRange { min: Option<f64>, max: Option<f64>, got: f64 },
    TooShort { min: usize, got: usize },
    TooLong { max: usize, got: usize },
    TooFewItems { min: usize, got: usize },
    BadTimestamp,
}

impl Violation {
    fn at(path: impl Into<String>, kind: ViolationKind) -> Self {
        Violation { path: path.into(), kind }
    }
}

/// Validate a bead's `properties` object against its resolved kind. Returns every violation
/// (empty = valid). Pure and backend-independent: the same check holds over any `BdpScope`.
pub fn validate_bead(kind: &ResolvedKind, properties: &Value) -> Vec<Violation> {
    let mut out = Vec::new();
    let obj = match properties.as_object() {
        Some(o) => o,
        None => {
            out.push(Violation::at(
                "",
                ViolationKind::WrongType { expected: "object".into(), got: json_type(properties).into() },
            ));
            return out;
        }
    };
    // Required present + every present prop typed.
    for p in &kind.props {
        match obj.get(&p.name) {
            None => {
                if !p.optional {
                    out.push(Violation::at(p.name.clone(), ViolationKind::MissingRequired));
                }
            }
            Some(v) => validate_value(&p.ty, v, &p.name, &mut out),
        }
    }
    // Strict schema: a property not on the kind is a violation.
    for key in obj.keys() {
        if !kind.props.iter().any(|p| &p.name == key) {
            out.push(Violation::at(key.clone(), ViolationKind::UnknownProperty));
        }
    }
    out
}

fn validate_value(ty: &ResolvedType, v: &Value, path: &str, out: &mut Vec<Violation>) {
    match ty {
        ResolvedType::Scalar(name) => check_scalar(name, v, path, out),
        ResolvedType::Nominal { name, base, external } => {
            if *external {
                // Known external scalars we can shape-check; others are marker-only until linking.
                if name == "Timestamp" && !is_timestamp(v) {
                    out.push(Violation::at(path, ViolationKind::BadTimestamp));
                }
            } else if let Some(b) = base {
                validate_value(b, v, path, out);
            }
        }
        ResolvedType::Ref { .. } => {
            if !is_bare_ref(v) {
                out.push(Violation::at(path, ViolationKind::NotARef));
            }
        }
        ResolvedType::Set { element, .. } => match v.as_array() {
            Some(arr) => {
                for (i, e) in arr.iter().enumerate() {
                    validate_value(element, e, &format!("{path}[{i}]"), out);
                }
            }
            None => out.push(Violation::at(
                path,
                ViolationKind::WrongType { expected: "array".into(), got: json_type(v).into() },
            )),
        },
        ResolvedType::Refined { inner, refinement } => {
            validate_value(inner, v, path, out);
            apply_refinement(refinement, v, path, out);
        }
    }
}

fn check_scalar(name: &str, v: &Value, path: &str, out: &mut Vec<Violation>) {
    let ok = match name {
        "string" => v.is_string(),
        "number" => v.is_number(),
        "bool" => v.is_boolean(),
        "bytes" => v.is_string(), // base64 text at this layer
        _ => true,                // unknown scalar name: don't false-flag
    };
    if !ok {
        out.push(Violation::at(
            path,
            ViolationKind::WrongType { expected: name.into(), got: json_type(v).into() },
        ));
    }
}

fn apply_refinement(r: &Refinement, v: &Value, path: &str, out: &mut Vec<Violation>) {
    // String length.
    if let Some(s) = v.as_str() {
        let len = s.chars().count();
        if let Some(min) = r.get_num("minLength") {
            if (len as f64) < min {
                out.push(Violation::at(path, ViolationKind::TooShort { min: min as usize, got: len }));
            }
        }
        if let Some(max) = r.get_num("maxLength") {
            if (len as f64) > max {
                out.push(Violation::at(path, ViolationKind::TooLong { max: max as usize, got: len }));
            }
        }
    }
    // Numeric bounds: a `{lo..hi}` range and/or kv `min`/`max`.
    if let Some(n) = v.as_f64() {
        if let Some((lo, hi)) = r.range {
            if n < lo || n > hi {
                out.push(Violation::at(path, ViolationKind::OutOfRange { min: Some(lo), max: Some(hi), got: n }));
            }
        }
        if let Some(min) = r.get_num("min") {
            if n < min {
                out.push(Violation::at(path, ViolationKind::OutOfRange { min: Some(min), max: None, got: n }));
            }
        }
        if let Some(max) = r.get_num("max") {
            if n > max {
                out.push(Violation::at(path, ViolationKind::OutOfRange { min: None, max: Some(max), got: n }));
            }
        }
    }
    // Set cardinality.
    if let Some(arr) = v.as_array() {
        if let Some(min) = r.get_num("minSize") {
            if (arr.len() as f64) < min {
                out.push(Violation::at(path, ViolationKind::TooFewItems { min: min as usize, got: arr.len() }));
            }
        }
    }
    // `acyclic` is structural (the scope's apply enforces it on write), not a value-level check.
    let _ = r.flag("acyclic");
}

/// §80 bare `ResourceId`: an object with a string `id`, keys ⊆ {scope, id, rev}.
fn is_bare_ref(v: &Value) -> bool {
    match v.as_object() {
        Some(o) => {
            o.get("id").and_then(Value::as_str).is_some()
                && o.keys().all(|k| k == "id" || k == "scope" || k == "rev")
        }
        None => false,
    }
}

/// Light RFC-3339 shape check: a string that starts with a digit, carries a `T`, and is long
/// enough to be a timestamp. (Marker-level; real parsing is the external type's business.)
fn is_timestamp(v: &Value) -> bool {
    match v.as_str() {
        Some(s) => s.len() >= 20 && s.as_bytes()[0].is_ascii_digit() && s.contains('T'),
        None => false,
    }
}

fn json_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A hand-built stand-in for the resolved `Issue` kind, until we feed Rachel's real
    /// `ResolvedModel`. Models the load-bearing bits: a `{minLength}` string, a `{0..4}` number,
    /// a native `string` (owner — deliberately NOT a ref), and a `set<ref<Issue>> {acyclic}`.
    fn issue_kind() -> ResolvedKind {
        let scalar = |n: &str| ResolvedType::Scalar(n.into());
        let on = vec!["bead".into(), "Issue".into()];
        let prop = |name: &str, optional: bool, ty: ResolvedType| ResolvedProp {
            name: name.into(),
            optional,
            ty,
            declared_on: vec!["bead".into(), "Issue".into()],
        };
        ResolvedKind {
            name: "Issue".into(),
            region: Region::Bead,
            kind_path: on.clone(),
            arms: vec![],
            props: vec![
                prop(
                    "title",
                    false,
                    ResolvedType::Refined {
                        inner: Box::new(scalar("string")),
                        refinement: Refinement { kv: vec![("minLength".into(), "1".into())], ..Default::default() },
                    },
                ),
                prop("status", false, scalar("string")),
                prop(
                    "priority",
                    false,
                    ResolvedType::Refined {
                        inner: Box::new(scalar("number")),
                        refinement: Refinement { range: Some((0.0, 4.0)), ..Default::default() },
                    },
                ),
                prop(
                    "owner",
                    true,
                    ResolvedType::Refined {
                        inner: Box::new(scalar("string")),
                        refinement: Refinement { kv: vec![("maxLength".into(), "255".into())], ..Default::default() },
                    },
                ),
                prop(
                    "blocks",
                    true,
                    ResolvedType::Refined {
                        inner: Box::new(ResolvedType::Set {
                            element: Box::new(ResolvedType::Ref {
                                to: vec!["bead".into(), "Issue".into()],
                                external: false,
                            }),
                            on: None,
                        }),
                        refinement: Refinement { flags: vec!["acyclic".into()], ..Default::default() },
                    },
                ),
            ],
        }
    }

    #[test]
    fn valid_issue_passes() {
        let bead = json!({
            "title": "Fix the thing",
            "status": "open",
            "priority": 1,
            "owner": "alice",
            "blocks": [{"id": "ISSUE-2"}, {"id": "ISSUE-3", "scope": "team"}]
        });
        assert_eq!(validate_bead(&issue_kind(), &bead), vec![]);
    }

    #[test]
    fn missing_required_and_out_of_range() {
        let bead = json!({ "title": "x", "priority": 9 }); // no status; priority outside 0..4
        let vs = validate_bead(&issue_kind(), &bead);
        assert!(vs.iter().any(|v| v.path == "status" && v.kind == ViolationKind::MissingRequired));
        assert!(vs.iter().any(|v| v.path == "priority" && matches!(v.kind, ViolationKind::OutOfRange { .. })));
    }

    #[test]
    fn empty_title_and_non_ref_block() {
        // `owner` as a bare string stays valid (it is deliberately NOT a ref); `blocks[0]` as a
        // bare string IS a violation (it must be a ref<Issue>).
        let bead = json!({ "title": "", "status": "open", "priority": 0, "blocks": ["ISSUE-2"] });
        let vs = validate_bead(&issue_kind(), &bead);
        assert!(vs.iter().any(|v| v.path == "title" && matches!(v.kind, ViolationKind::TooShort { .. })));
        assert!(vs.iter().any(|v| v.path == "blocks[0]" && v.kind == ViolationKind::NotARef));
    }

    #[test]
    fn unknown_property_flagged() {
        let bead = json!({ "title": "x", "status": "open", "priority": 0, "nope": true });
        let vs = validate_bead(&issue_kind(), &bead);
        assert!(vs.iter().any(|v| v.path == "nope" && v.kind == ViolationKind::UnknownProperty));
    }

    #[test]
    fn native_string_owner_is_not_treated_as_ref() {
        // The whole point of §76/declared ref-ness: `owner` is a string, not a ref — a bare
        // string value must pass, proving we never sniff ref-ness from the value.
        let bead = json!({ "title": "x", "status": "open", "priority": 0, "owner": "a-human-name" });
        assert_eq!(validate_bead(&issue_kind(), &bead), vec![]);
    }
}
