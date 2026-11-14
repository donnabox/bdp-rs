//! bdp-pack — the pack runtime.
//!
//! A pack (e.g. `memory.lumen`, `issue.lumen`) is ONE implementation at the BDP trait level,
//! backend-independent over any `BdpScope`. This crate holds:
//!   1. a vendored mirror of Rachel's §81 resolved model (`rachel/kind-construct`, Inc3) — `TypeDef`
//!      + the `Node` set with refinement as a per-node modifier. Kept in lockstep with her
//!      `kindresolve.rs`; swapped for a real `lumen-grammar` dep once that branch is pushed.
//!   2. the dynamic-discovery facade's **validator**: check a bead's `properties` against its
//!      resolved kind. Pure, backend-independent — the same check runs over pg, fs, inmem, dolt,
//!      terminus, because it only reads the resolved model + the JSON value.
//!
//! The validator is the first piece. The `PackRuntime<S: BdpScope>` wrapper that calls it before
//! delegating a write to the scope, plus BeadType registration into discovery, come next.

use serde_json::Value;

// ============================================================================
// §81 resolved model — vendored mirror of Rachel's kindresolve.rs (Inc3, 44081b8).
// Refinement rides a node as a modifier: `TypeDef { node, refinement }`.
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Region {
    Bead,
    Generic,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedModel {
    pub kinds: Vec<ResolvedKind>,
    pub nominals: Vec<(String, TypeDef)>,
}

#[derive(Clone, Debug, PartialEq)]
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

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedProp {
    pub name: String,
    pub optional: bool,
    pub ty: TypeDef,
    pub declared_on: Vec<String>,
}

/// A resolved type: a `Node`, with an optional refinement modifier riding it (§81).
#[derive(Clone, Debug, PartialEq)]
pub struct TypeDef {
    pub node: Node,
    pub refinement: Option<Refinement>,
}

impl TypeDef {
    pub fn bare(node: Node) -> TypeDef {
        TypeDef { node, refinement: None }
    }
    pub fn refined(node: Node, refinement: Refinement) -> TypeDef {
        TypeDef { node, refinement: Some(refinement) }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    /// `string | number | bool | bytes`.
    Scalar(String),
    Literal(String),
    /// A nominal type (`type markdown is string`); `base` resolved in-file, None for external (Timestamp).
    Nominal { name: String, base: Option<Box<TypeDef>>, external: bool },
    Record { fields: Vec<Field> },
    DU { arms: Vec<Arm> },
    Union { members: Vec<TypeDef> },
    Array { element: Box<TypeDef> },
    Set { element: Box<TypeDef>, on: Option<String> },
    /// An owned reference (ref-ness explicit, §81). `to` = target kind-path; `external` for `resource`.
    TypeRef { to: Vec<String>, external: bool },
    Opaque { json_schema: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub name: String,
    pub ty: TypeDef,
    pub required: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Arm {
    pub tag: String,
    pub payload: Option<TypeDef>,
}

/// The structured refinement modifier. `range` is a `(lo, hi)` pair of numeric strings, e.g. `("0","4")`.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Refinement {
    pub flags: Vec<String>,
    pub kv: Vec<(String, String)>,
    pub range: Option<(String, String)>,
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
    fn range_num(&self) -> Option<(f64, f64)> {
        let (lo, hi) = self.range.as_ref()?;
        Some((lo.parse().ok()?, hi.parse().ok()?))
    }
}

// ============================================================================
// Validation — the dynamic-discovery facade's enforcement, pure over (kind, JSON).
// ============================================================================

#[derive(Clone, Debug, PartialEq)]
pub struct Violation {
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
/// (empty = valid). Pure and backend-independent.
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
    for p in &kind.props {
        match obj.get(&p.name) {
            None => {
                if !p.optional {
                    out.push(Violation::at(p.name.clone(), ViolationKind::MissingRequired));
                }
            }
            Some(v) => validate_type(&p.ty, v, &p.name, &mut out),
        }
    }
    for key in obj.keys() {
        if !kind.props.iter().any(|p| &p.name == key) {
            out.push(Violation::at(key.clone(), ViolationKind::UnknownProperty));
        }
    }
    out
}

fn validate_type(ty: &TypeDef, v: &Value, path: &str, out: &mut Vec<Violation>) {
    validate_node(&ty.node, v, path, out);
    if let Some(r) = &ty.refinement {
        apply_refinement(r, v, path, out);
    }
}

fn validate_node(node: &Node, v: &Value, path: &str, out: &mut Vec<Violation>) {
    match node {
        Node::Scalar(name) => check_scalar(name, v, path, out),
        Node::Literal(lit) => {
            if v.as_str() != Some(lit.as_str()) {
                out.push(Violation::at(
                    path,
                    ViolationKind::WrongType { expected: format!("literal {lit:?}"), got: json_type(v).into() },
                ));
            }
        }
        Node::Nominal { name, base, external } => {
            if *external {
                if name == "Timestamp" && !is_timestamp(v) {
                    out.push(Violation::at(path, ViolationKind::BadTimestamp));
                }
            } else if let Some(b) = base {
                validate_type(b, v, path, out);
            }
        }
        Node::Record { fields } => match v.as_object() {
            Some(obj) => {
                for f in fields {
                    match obj.get(&f.name) {
                        None => {
                            if f.required {
                                out.push(Violation::at(format!("{path}.{}", f.name), ViolationKind::MissingRequired));
                            }
                        }
                        Some(fv) => validate_type(&f.ty, fv, &format!("{path}.{}", f.name), out),
                    }
                }
            }
            None => out.push(Violation::at(
                path,
                ViolationKind::WrongType { expected: "object".into(), got: json_type(v).into() },
            )),
        },
        Node::Union { members } => {
            // Value must satisfy at least one member (with no violations of its own).
            let ok = members.iter().any(|m| {
                let mut tmp = Vec::new();
                validate_type(m, v, path, &mut tmp);
                tmp.is_empty()
            });
            if !ok {
                out.push(Violation::at(
                    path,
                    ViolationKind::WrongType { expected: "union member".into(), got: json_type(v).into() },
                ));
            }
        }
        Node::Array { element } | Node::Set { element, .. } => validate_sequence(element, v, path, out),
        Node::TypeRef { .. } => {
            if !is_bare_ref(v) {
                out.push(Violation::at(path, ViolationKind::NotARef));
            }
        }
        // DU payloads are discriminated at the kind level (ResolvedKind.arms); a prop typed as a
        // bare DU, plus Opaque, are headroom the packs don't exercise — accept any shape for now.
        Node::DU { .. } | Node::Opaque { .. } => {}
    }
}

fn validate_sequence(element: &TypeDef, v: &Value, path: &str, out: &mut Vec<Violation>) {
    match v.as_array() {
        Some(arr) => {
            for (i, e) in arr.iter().enumerate() {
                validate_type(element, e, &format!("{path}[{i}]"), out);
            }
        }
        None => out.push(Violation::at(
            path,
            ViolationKind::WrongType { expected: "array".into(), got: json_type(v).into() },
        )),
    }
}

fn check_scalar(name: &str, v: &Value, path: &str, out: &mut Vec<Violation>) {
    let ok = match name {
        "string" => v.is_string(),
        "number" => v.is_number(),
        "bool" => v.is_boolean(),
        "bytes" => v.is_string(),
        _ => true,
    };
    if !ok {
        out.push(Violation::at(
            path,
            ViolationKind::WrongType { expected: name.into(), got: json_type(v).into() },
        ));
    }
}

fn apply_refinement(r: &Refinement, v: &Value, path: &str, out: &mut Vec<Violation>) {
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
    if let Some(n) = v.as_f64() {
        if let Some((lo, hi)) = r.range_num() {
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

    /// A hand-built stand-in for the resolved `Issue` kind in the §81 shape, until we feed Rachel's
    /// real `ResolvedModel`. A `{minLength}` string, a `{0..4}` number, a native `string` (owner —
    /// NOT a ref), and a `set<ref<Issue>> {acyclic}`.
    fn issue_kind() -> ResolvedKind {
        let scalar = |n: &str| Node::Scalar(n.into());
        let kv = |k: &str, v: &str| Refinement { kv: vec![(k.into(), v.into())], ..Default::default() };
        let prop = |name: &str, optional: bool, ty: TypeDef| ResolvedProp {
            name: name.into(),
            optional,
            ty,
            declared_on: vec!["bead".into(), "Issue".into()],
        };
        ResolvedKind {
            name: "Issue".into(),
            region: Region::Bead,
            kind_path: vec!["bead".into(), "Issue".into()],
            arms: vec![],
            props: vec![
                prop("title", false, TypeDef::refined(scalar("string"), kv("minLength", "1"))),
                prop("status", false, TypeDef::bare(scalar("string"))),
                prop(
                    "priority",
                    false,
                    TypeDef::refined(scalar("number"), Refinement { range: Some(("0".into(), "4".into())), ..Default::default() }),
                ),
                prop("owner", true, TypeDef::refined(scalar("string"), kv("maxLength", "255"))),
                prop(
                    "blocks",
                    true,
                    TypeDef::refined(
                        Node::Set {
                            element: Box::new(TypeDef::bare(Node::TypeRef { to: vec!["bead".into(), "Issue".into()], external: false })),
                            on: None,
                        },
                        Refinement { flags: vec!["acyclic".into()], ..Default::default() },
                    ),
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
        let bead = json!({ "title": "x", "priority": 9 });
        let vs = validate_bead(&issue_kind(), &bead);
        assert!(vs.iter().any(|v| v.path == "status" && v.kind == ViolationKind::MissingRequired));
        assert!(vs.iter().any(|v| v.path == "priority" && matches!(v.kind, ViolationKind::OutOfRange { .. })));
    }

    #[test]
    fn empty_title_and_non_ref_block() {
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
        let bead = json!({ "title": "x", "status": "open", "priority": 0, "owner": "a-human-name" });
        assert_eq!(validate_bead(&issue_kind(), &bead), vec![]);
    }
}
