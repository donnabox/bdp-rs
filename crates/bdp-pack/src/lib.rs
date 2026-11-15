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
        // DU-typed properties and Opaque are headroom the current packs don't exercise: the sealed
        // subtype unions (Constraint, Conformance) materialize as leaf KINDS via ResolvedKind.arms,
        // not as Node::DU props. The DU wire form is spec-pinned:
        //   - KIND-DU value: `{ "kind": "<kind-path>", .. }`, discriminated on the lowercased `kind`
        //     field — case-fold REJECT (a non-lowercased tag is rejected, not normalized).
        //   - NON-KIND DU (lumen-core §5): payload-absent arm = the bare verbatim string tag
        //     (e.g. "Abc"); payload-present arm = single-key object `{ "<tag>": payload }`; tag is
        //     case-preserving, string-equality (verbatim).
        // Congruence is by SPEC (lumen-core §5), not by mirroring Rachel's du() encoder. The only
        // remaining gate is a real consumer: implement per the above the first time a pack types a
        // property as a DU.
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

// ============================================================================
// PackRuntime — the dynamic-discovery facade over ANY BdpScope.
//
// This is the runtime half of Donna's "both ways" mandate (the other is Rachel-lowered code-spit).
// A pack is ONE implementation at the trait level: `PackRuntime<S>` wraps any backend (pg, fs,
// inmem, dolt, terminus) and enforces a registered pack's resolved kinds on the write path — and it
// IS a `BdpScope` itself, a transparent validating decorator, so it composes anywhere a scope does.
// Reads pass straight through; `create`/`put` and the `Create`/`Put` writes inside `apply` are
// validated against the matching registered kind BEFORE the scope is touched. A bead whose kind is
// not registered passes through unchecked (the runtime governs only the packs it knows).
// ============================================================================

use bdp_primitives::{
    BdpError, BdpResult, BdpScope, CallOutcome, ChangeEvent, CreateBody, ExportRecord, Expr, Id,
    ImportReport, ImportStrategy, JsonPatch, Kind, ListFilter, LumenAst, Page, PrimitiveCapabilities,
    RawJson, Reply, Representation, Request, ResolvedRepresentation, ResourceId, Rev, Scope,
    ScopeName, Selector, Value as BdpValue, Write,
};
use bytes::Bytes;

/// A validating wrapper over a `BdpScope` that enforces one or more registered packs.
pub struct PackRuntime<S: BdpScope> {
    scope: S,
    kinds: Vec<ResolvedKind>,
}

/// The error surface of the strict `*_checked` API. The transparent `BdpScope` decorator maps these
/// onto `BdpError` instead (see [`PackError::into_bdp_error`]).
#[derive(Clone, Debug)]
pub enum PackError {
    /// The bead's kind is not registered in this runtime (strict API only; the decorator passes through).
    UnknownKind(String),
    /// The properties failed validation against the resolved kind.
    Invalid { kind: String, violations: Vec<Violation> },
    /// The properties bytes were not valid JSON.
    BadProperties(String),
    /// The underlying scope rejected or failed the write.
    Scope(BdpError),
}

impl PackError {
    /// Collapse to a wire `BdpError` for when the runtime is served over the protocol.
    pub fn into_bdp_error(self) -> BdpError {
        match self {
            PackError::Scope(e) => e,
            PackError::UnknownKind(k) => {
                BdpError::Unprocessable(format!("kind '{k}' is not registered in this pack"))
            }
            PackError::BadProperties(m) => {
                BdpError::Unprocessable(format!("properties not valid JSON: {m}"))
            }
            PackError::Invalid { kind, violations } => violations_to_bdp_error(&kind, &violations),
        }
    }
}

/// Property-schema violations have no structured home in the §71 constraint-violation family (which
/// is uniqueness/cycle/cardinality — RELATIONAL). Collapse to `Unprocessable` with a structured
/// detail. FLAG (Lydia/Portia): a declared property-schema constraint (minLength / range / required
/// / type / ref-ness) wants its OWN wire code, distinct from both `constraint-violation` and plain
/// `Unprocessable` — this is the kinds-thrust Types-constraint vocabulary co-design with Donna.
fn violations_to_bdp_error(kind: &str, violations: &[Violation]) -> BdpError {
    let items: Vec<Value> = violations
        .iter()
        .map(|v| serde_json::json!({ "path": v.path, "violation": format!("{:?}", v.kind) }))
        .collect();
    let detail = Value::Array(items).to_string();
    BdpError::Unprocessable(format!("pack kind '{kind}' validation failed: {detail}"))
}

impl<S: BdpScope> PackRuntime<S> {
    pub fn new(scope: S) -> Self {
        Self { scope, kinds: Vec::new() }
    }

    /// Register a pack's resolved kinds (builder form). Call once per pack; multiple packs stack.
    pub fn with_pack(mut self, model: ResolvedModel) -> Self {
        self.register(model);
        self
    }

    pub fn register(&mut self, model: ResolvedModel) {
        self.kinds.extend(model.kinds);
    }

    pub fn scope(&self) -> &S {
        &self.scope
    }

    pub fn into_scope(self) -> S {
        self.scope
    }

    /// The resolved kinds this runtime enforces — the dynamic-discovery surface.
    pub fn registered_kinds(&self) -> &[ResolvedKind] {
        &self.kinds
    }

    /// Match a bead's `Kind` to a registered resolved kind. Convention (PROVISIONAL, a §83
    /// canonical-encoding item): a pack bead's `Kind` string is its kind-path joined by `/`, e.g.
    /// `"bead/Issue"`, `"bead/Memory/Constraint/Policy"`.
    pub fn kind_for(&self, kind: &Kind) -> Option<&ResolvedKind> {
        let path: Vec<&str> = kind.0.split('/').collect();
        self.kinds.iter().find(|k| {
            k.kind_path.len() == path.len()
                && k.kind_path.iter().zip(path.iter()).all(|(a, b)| a == b)
        })
    }

    /// Validate + create, returning structured violations (the strict facade). An unregistered kind
    /// is a `PackError::UnknownKind` here — use this API when you mean to assert the bead IS a pack bead.
    pub async fn create_checked(
        &self,
        id: Option<Id>,
        body: CreateBody,
    ) -> Result<BdpResult<ResourceId>, PackError> {
        self.validate_strict(&body.kind, &body.properties)?;
        self.scope.create(id, body).await.map_err(PackError::Scope)
    }

    /// Validate + put (strict facade). See [`create_checked`](Self::create_checked).
    pub async fn put_checked(
        &self,
        target: ResourceId,
        body: CreateBody,
    ) -> Result<BdpResult<ResourceId>, PackError> {
        self.validate_strict(&body.kind, &body.properties)?;
        self.scope.put(target, body).await.map_err(PackError::Scope)
    }

    /// Strict: unknown kind = error. Used by the `*_checked` API.
    fn validate_strict(&self, kind: &Kind, properties: &RawJson) -> Result<(), PackError> {
        let resolved = self
            .kind_for(kind)
            .ok_or_else(|| PackError::UnknownKind(kind.0.to_string()))?;
        let value: Value = serde_json::from_slice(properties.0.as_ref())
            .map_err(|e| PackError::BadProperties(e.to_string()))?;
        let violations = validate_bead(resolved, &value);
        if violations.is_empty() {
            Ok(())
        } else {
            Err(PackError::Invalid { kind: kind.0.to_string(), violations })
        }
    }

    /// Lenient: unknown kind = pass through unchecked. Used by the transparent `BdpScope` decorator.
    fn check(&self, kind: &Kind, properties: &RawJson) -> Result<(), BdpError> {
        let Some(resolved) = self.kind_for(kind) else {
            return Ok(());
        };
        let value: Value = serde_json::from_slice(properties.0.as_ref())
            .map_err(|e| BdpError::Unprocessable(format!("properties not valid JSON: {e}")))?;
        let violations = validate_bead(resolved, &value);
        if violations.is_empty() {
            Ok(())
        } else {
            Err(violations_to_bdp_error(&kind.0, &violations))
        }
    }
}

/// PackRuntime<S> is itself a scope: a transparent validating decorator. Reads delegate untouched;
/// writes validate the registered kinds first.
impl<S: BdpScope> BdpScope for PackRuntime<S> {
    fn capabilities(&self) -> Vec<PrimitiveCapabilities> {
        self.scope.capabilities()
    }

    async fn get(
        &self,
        r: &ResourceId,
        selector: Option<&Selector>,
    ) -> Result<BdpResult<Representation>, BdpError> {
        self.scope.get(r, selector).await
    }

    async fn resolve(
        &self,
        refs: &[ResourceId],
        selector: Option<&Selector>,
    ) -> Result<BdpResult<Vec<ResolvedRepresentation>>, BdpError> {
        self.scope.resolve(refs, selector).await
    }

    async fn list(
        &self,
        filter: &ListFilter,
        page: Page,
    ) -> Result<BdpResult<Vec<ResourceId>>, BdpError> {
        self.scope.list(filter, page).await
    }

    async fn resolve_alias(&self, name: &str) -> Result<BdpResult<ResourceId>, BdpError> {
        self.scope.resolve_alias(name).await
    }

    async fn changes(
        &self,
        page: Page,
        filter: Option<&ListFilter>,
        selector: Option<&Selector>,
    ) -> Result<BdpResult<Vec<ChangeEvent>>, BdpError> {
        self.scope.changes(page, filter, selector).await
    }

    async fn pull(
        &self,
        channel: &ResourceId,
        page: Page,
        filter: Option<&ListFilter>,
        selector: Option<&Selector>,
    ) -> Result<BdpResult<Vec<RawJson>>, BdpError> {
        self.scope.pull(channel, page, filter, selector).await
    }

    async fn export(
        &self,
        filter: &ListFilter,
        selector: Option<&Selector>,
        revisions: bool,
        page: Page,
    ) -> Result<BdpResult<Vec<ExportRecord>>, BdpError> {
        self.scope.export(filter, selector, revisions, page).await
    }

    async fn create(
        &self,
        id: Option<Id>,
        body: CreateBody,
    ) -> Result<BdpResult<ResourceId>, BdpError> {
        self.check(&body.kind, &body.properties)?;
        self.scope.create(id, body).await
    }

    async fn put(
        &self,
        target: ResourceId,
        body: CreateBody,
    ) -> Result<BdpResult<ResourceId>, BdpError> {
        self.check(&body.kind, &body.properties)?;
        self.scope.put(target, body).await
    }

    async fn patch(
        &self,
        target: ResourceId,
        patch: JsonPatch,
        if_rev: Option<Rev>,
    ) -> Result<BdpResult<ResourceId>, BdpError> {
        // A patch is a DELTA; validating the resulting document needs a read-modify-validate pass —
        // a follow-on. For now the delta passes through (the scope still enforces its structure).
        self.scope.patch(target, patch, if_rev).await
    }

    async fn delete(
        &self,
        target: ResourceId,
        if_rev: Option<Rev>,
    ) -> Result<BdpResult<ResourceId>, BdpError> {
        self.scope.delete(target, if_rev).await
    }

    async fn apply(&self, writes: &[Write]) -> Result<BdpResult<Vec<ResourceId>>, BdpError> {
        // Pre-flight every full-state write; one invalid write refuses the whole atomic set before
        // the scope is touched (patch deltas and deletes are not value-validated here — see `patch`).
        for w in writes {
            if let Write::Create { body, .. } | Write::Put { body, .. } = w {
                self.check(&body.kind, &body.properties)?;
            }
        }
        self.scope.apply(writes).await
    }

    async fn import(
        &self,
        records: &[ExportRecord],
        strategy: ImportStrategy,
    ) -> Result<BdpResult<ImportReport>, BdpError> {
        self.scope.import(records, strategy).await
    }

    async fn evaluate(&self, expr: Expr<'_>) -> Result<BdpResult<BdpValue>, BdpError> {
        self.scope.evaluate(expr).await
    }

    /// call — dispatch a **stored operation** (Donna's fn/command/formula model), proving operations
    /// need no new primitive. The operation is a Bead whose kind-path leaf under `operation` is its
    /// execution model and whose `properties.body` is its mounted AST: `fn` → the `evaluate`
    /// primitive; `command` (limited) → the `apply` primitive; `formula` → deferred (the durable-run /
    /// scheduler half). A bead that is not a recognised stored operation falls through to the
    /// backend's own `call` (intrinsic, service-provided operations). Sync returns the `Reply`;
    /// `Request.async` settles into an `AsyncResult` bead (born settled for fn/command) and returns
    /// its ref — the streaming reply CHANNEL (pull) is the next layer, for formula run events.
    /// Parameter binding (`request` → the AST) is a follow-on; v1 dispatches parameterless operations.
    async fn call(
        &self,
        operation: &ResourceId,
        request: Request,
    ) -> Result<BdpResult<CallOutcome>, BdpError> {
        let rep = match self.scope.get(operation, None).await {
            Ok(r) => r.value,
            Err(_) => return self.scope.call(operation, request).await,
        };
        let Some(Representation::Bead { kind, properties, .. }) = rep else {
            return self.scope.call(operation, request).await;
        };
        let exec = match operation_exec_kind(&kind) {
            Some(e) => e,
            None => return self.scope.call(operation, request).await,
        };
        let body = operation_body(&properties)
            .ok_or_else(|| BdpError::Unprocessable("operation bead has no 'body'".into()))?;
        let reply = match exec {
            OpExec::Fn => {
                // fn = a named eval: run the mounted AST through the `evaluate` primitive.
                let ast = serde_json::to_vec(&body).map_err(|e| BdpError::Backend(e.to_string()))?;
                let res = self
                    .scope
                    .evaluate(Expr::LumenAst(LumenAst(RawJson(Bytes::from(ast)))))
                    .await?;
                res.value.map(|v| v.0).unwrap_or_default()
            }
            OpExec::Command => {
                // command (limited) = a mounted apply: build the write-set and apply atomically.
                let writes = parse_write_set(&body).map_err(BdpError::Unprocessable)?;
                let res = self.scope.apply(&writes).await?;
                let refs = res.value.unwrap_or_default();
                RawJson(Bytes::from(
                    serde_json::to_vec(&refs_to_json(&refs)).map_err(|e| BdpError::Backend(e.to_string()))?,
                ))
            }
            OpExec::Formula => return Ok(BdpResult::not_implemented()),
        };
        // sync → the Reply; async (`Request.async`) → settle into an AsyncResult bead, hand back its
        // ref. fn/command settle SYNCHRONOUSLY, so the AsyncResult is born settled (reply inline). The
        // streaming reply CHANNEL (pull) is the next layer — it's what formula run-events need.
        if request_is_async(&request) {
            let record = serde_json::json!({
                "operation": ref_to_json(operation),
                "reply": serde_json::from_slice::<Value>(reply.0.as_ref()).unwrap_or(Value::Null),
                "settled": true,
            });
            let body = CreateBody {
                kind: Kind("bead/async-result".into()),
                r#type: ResourceId::head(Scope::Named(ScopeName("types".into())), Id("bead/async-result".into())),
                properties: RawJson(Bytes::from(serde_json::to_vec(&record).unwrap_or_default())),
                metadata: RawJson::default(),
            };
            let ar = self
                .scope
                .create(None, body)
                .await?
                .value
                .ok_or_else(|| BdpError::Backend("scope did not return the AsyncResult ref".into()))?;
            Ok(BdpResult::ok(CallOutcome::Async(ar)))
        } else {
            Ok(BdpResult::ok(CallOutcome::Reply(Reply(reply))))
        }
    }
}

// ============================================================================
// Stored-operation dispatch (Donna's fn/command/formula, invoked through `call`).
// fn → evaluate, command → apply, formula → deferred. No new primitive: operations ride the
// existing surface. The execution model is the operation bead's kind-path leaf; the AST is
// `properties.body`.
// ============================================================================

enum OpExec {
    Fn,
    Command,
    Formula,
}

/// Whether the caller asked for async delivery (`Request.async`), read from the request JSON.
fn request_is_async(request: &Request) -> bool {
    let Request(RawJson(bytes)) = request;
    matches!(
        serde_json::from_slice::<Value>(bytes.as_ref())
            .ok()
            .as_ref()
            .and_then(|v| v.get("async"))
            .and_then(Value::as_bool),
        Some(true)
    )
}

/// The execution model of an operation bead: the segment after `operation` in its kind-path
/// (`bead/operation/fn` → `Fn`). `None` ⇒ not a stored operation this runtime dispatches.
fn operation_exec_kind(kind: &Kind) -> Option<OpExec> {
    let segs: Vec<&str> = kind.0.split('/').collect();
    let i = segs.iter().position(|s| *s == "operation")?;
    match segs.get(i + 1).copied() {
        Some("fn") => Some(OpExec::Fn),
        Some("command") => Some(OpExec::Command),
        Some("formula") => Some(OpExec::Formula),
        _ => None,
    }
}

/// The mounted AST of a stored operation — `properties.body`.
fn operation_body(properties: &RawJson) -> Option<Value> {
    let v: Value = serde_json::from_slice(properties.0.as_ref()).ok()?;
    v.as_object()?.get("body").cloned()
}

/// Parse a limited command's mounted write-set (`{ "writes": [ {create|put: {..}}, .. ] }`) into
/// `apply` input. The full codec is bdp-protocol's apply-request parsing; this is the minimal
/// Create/Put subset that proves `command → apply`.
fn parse_write_set(body: &Value) -> Result<Vec<Write>, String> {
    let writes = body
        .get("writes")
        .and_then(Value::as_array)
        .ok_or_else(|| "command body needs a 'writes' array".to_string())?;
    writes.iter().map(parse_write).collect()
}

fn parse_write(v: &Value) -> Result<Write, String> {
    let obj = v.as_object().ok_or_else(|| "write must be an object".to_string())?;
    if let Some(c) = obj.get("create") {
        let id = c.get("id").and_then(Value::as_str).map(|s| Id(s.into()));
        Ok(Write::Create { id, body: parse_create_body(c)? })
    } else if let Some(p) = obj.get("put") {
        let target = parse_resource_id(p.get("target").ok_or_else(|| "put needs 'target'".to_string())?)?;
        Ok(Write::Put { target, body: parse_create_body(p)? })
    } else {
        Err("write must be 'create' or 'put'".to_string())
    }
}

fn parse_create_body(v: &Value) -> Result<CreateBody, String> {
    let kind = v.get("kind").and_then(Value::as_str).ok_or_else(|| "write needs 'kind'".to_string())?;
    let type_ref = parse_resource_id(v.get("type").ok_or_else(|| "write needs 'type'".to_string())?)?;
    let properties = v.get("properties").cloned().unwrap_or_else(|| serde_json::json!({}));
    let metadata = v.get("metadata").cloned().unwrap_or_else(|| serde_json::json!({}));
    Ok(CreateBody {
        kind: Kind(kind.into()),
        r#type: type_ref,
        properties: RawJson(Bytes::from(serde_json::to_vec(&properties).unwrap_or_default())),
        metadata: RawJson(Bytes::from(serde_json::to_vec(&metadata).unwrap_or_default())),
    })
}

fn parse_resource_id(v: &Value) -> Result<ResourceId, String> {
    let obj = v.as_object().ok_or_else(|| "resourceId must be an object".to_string())?;
    let id = obj.get("id").and_then(Value::as_str).ok_or_else(|| "resourceId needs 'id'".to_string())?;
    let scope = match obj.get("scope").and_then(Value::as_str) {
        None => Scope::This,
        Some("web") => Scope::Web,
        Some(s) => Scope::Named(ScopeName(s.into())),
    };
    let rev = obj.get("rev").and_then(Value::as_str).map(|s| Rev(s.into()));
    Ok(ResourceId { scope, id: Id(id.into()), rev })
}

fn ref_to_json(r: &ResourceId) -> Value {
    let mut o = serde_json::Map::new();
    match &r.scope {
        Scope::This => {}
        Scope::Web => {
            o.insert("scope".into(), Value::String("web".into()));
        }
        Scope::Named(n) => {
            o.insert("scope".into(), Value::String(n.0.to_string()));
        }
    }
    o.insert("id".into(), Value::String(r.id.0.to_string()));
    if let Some(rev) = &r.rev {
        o.insert("rev".into(), Value::String(rev.0.to_string()));
    }
    Value::Object(o)
}

fn refs_to_json(refs: &[ResourceId]) -> Value {
    Value::Array(refs.iter().map(ref_to_json).collect())
}

// ============================================================================
// The two forcing packs — memory.lumen + issue.lumen, hand-resolved into the §81 `ResolvedModel`
// until Rachel's resolver (Inc2) feeds the real one. Faithful to bdp-spec-mat/specs/{issue,memory}.lumen.
// ============================================================================

pub mod packs {
    use super::*;

    // ---- type builders ----
    fn scalar(n: &str) -> TypeDef {
        TypeDef::bare(Node::Scalar(n.into()))
    }
    fn refined_scalar(n: &str, r: Refinement) -> TypeDef {
        TypeDef::refined(Node::Scalar(n.into()), r)
    }
    fn nominal(name: &str, base: &str) -> TypeDef {
        TypeDef::bare(Node::Nominal { name: name.into(), base: Some(Box::new(scalar(base))), external: false })
    }
    fn timestamp() -> TypeDef {
        TypeDef::bare(Node::Nominal { name: "Timestamp".into(), base: None, external: true })
    }
    fn ref_to(path: &[&str]) -> TypeDef {
        TypeDef::bare(Node::TypeRef { to: path.iter().map(|s| s.to_string()).collect(), external: false })
    }
    fn ref_external(name: &str) -> TypeDef {
        TypeDef::bare(Node::TypeRef { to: vec![name.into()], external: true })
    }
    fn set_of(el: TypeDef) -> TypeDef {
        TypeDef::bare(Node::Set { element: Box::new(el), on: None })
    }
    fn set_refined(el: TypeDef, r: Refinement) -> TypeDef {
        TypeDef::refined(Node::Set { element: Box::new(el), on: None }, r)
    }
    fn ref_refined(path: &[&str], r: Refinement) -> TypeDef {
        TypeDef::refined(Node::TypeRef { to: path.iter().map(|s| s.to_string()).collect(), external: false }, r)
    }

    // ---- refinement builders ----
    fn kv(k: &str, v: &str) -> Refinement {
        Refinement { kv: vec![(k.into(), v.into())], ..Default::default() }
    }
    fn min_length(n: u32) -> Refinement {
        kv("minLength", &n.to_string())
    }
    fn max_length(n: u32) -> Refinement {
        kv("maxLength", &n.to_string())
    }
    fn min_value(n: i64) -> Refinement {
        kv("min", &n.to_string())
    }
    fn min_size(n: u32) -> Refinement {
        kv("minSize", &n.to_string())
    }
    fn range(lo: &str, hi: &str) -> Refinement {
        Refinement { range: Some((lo.into(), hi.into())), ..Default::default() }
    }
    fn acyclic() -> Refinement {
        Refinement { flags: vec!["acyclic".into()], ..Default::default() }
    }

    fn prop(name: &str, optional: bool, ty: TypeDef, declared_on: &[&str]) -> ResolvedProp {
        ResolvedProp {
            name: name.into(),
            optional,
            ty,
            declared_on: declared_on.iter().map(|s| s.to_string()).collect(),
        }
    }
    fn path(p: &[&str]) -> Vec<String> {
        p.iter().map(|s| s.to_string()).collect()
    }

    // ---- issue.lumen ----
    fn issue_props() -> Vec<ResolvedProp> {
        let on: &[&str] = &["bead", "Issue"];
        vec![
            prop("title", false, refined_scalar("string", min_length(1)), on),
            prop("status", false, refined_scalar("string", min_length(1)), on),
            prop("priority", false, TypeDef::refined(Node::Scalar("number".into()), range("0", "4")), on),
            prop("description", true, nominal("text", "string"), on),
            prop("acceptanceCriteria", true, nominal("text", "string"), on),
            prop("design", true, nominal("text", "string"), on),
            prop("notes", true, nominal("text", "string"), on),
            prop("labels", true, set_of(refined_scalar("string", min_length(1))), on),
            prop("owner", true, refined_scalar("string", max_length(255)), on),
            prop("assignee", true, refined_scalar("string", max_length(255)), on),
            prop("createdAt", true, timestamp(), on),
            prop("updatedAt", true, timestamp(), on),
            prop("closedAt", true, timestamp(), on),
            prop("startedAt", true, timestamp(), on),
            prop("deferUntil", true, timestamp(), on),
            prop("dueAt", true, timestamp(), on),
            prop("estimatedMinutes", true, TypeDef::refined(Node::Scalar("number".into()), min_value(0)), on),
            prop("externalRef", true, scalar("string"), on),
            prop("specId", true, nominal("text", "string"), on),
            prop("closeReason", true, nominal("text", "string"), on),
            prop("blocks", true, set_refined(ref_to(&["bead", "Issue"]), acyclic()), on),
            prop("conditionalBlocks", true, set_of(ref_external("resource")), on),
            prop("repliesTo", true, set_of(ref_external("resource")), on),
        ]
    }

    /// The Issue pack: `Issue` (open) and `Spike` (a subkind by kind-path prefix, same props).
    pub fn issue_pack() -> ResolvedModel {
        let issue = ResolvedKind {
            name: "Issue".into(),
            region: Region::Bead,
            kind_path: path(&["bead", "Issue"]),
            props: issue_props(),
            arms: vec![],
        };
        let spike = ResolvedKind {
            name: "Spike".into(),
            region: Region::Bead,
            kind_path: path(&["bead", "Issue", "Spike"]),
            props: issue_props(),
            arms: vec![],
        };
        ResolvedModel { kinds: vec![issue, spike], nominals: vec![("text".into(), scalar("string"))] }
    }

    // ---- memory.lumen ----
    fn memory_props() -> Vec<ResolvedProp> {
        let on: &[&str] = &["bead", "Memory"];
        vec![
            prop("body", false, nominal("markdown", "string"), on),
            prop("references", true, set_of(ref_external("resource")), on),
            prop("supersededBy", true, ref_refined(&["bead", "Memory"], acyclic()), on),
        ]
    }

    /// The Memory pack: `Memory` (open root), `Constraint` (sealed → Policy|Requirement|Scenario|
    /// Specification), `Evaluation`, and `Conformance` (sealed → Addresses|Satisfies|Violates). The
    /// sealed arms are materialised as leaf kinds inheriting their parent's composed props.
    pub fn memory_pack() -> ResolvedModel {
        let memory = ResolvedKind {
            name: "Memory".into(),
            region: Region::Bead,
            kind_path: path(&["bead", "Memory"]),
            props: memory_props(),
            arms: vec![],
        };

        let mut constraint_props = memory_props();
        let c_on: &[&str] = &["bead", "Memory", "Constraint"];
        constraint_props.extend([
            prop("requires", true, set_of(ref_to(&["bead", "Memory", "Constraint"])), c_on),
            prop("definedBy", true, ref_to(&["bead", "Memory", "Constraint"]), c_on),
            prop("appliesTo", true, set_of(ref_to(&["bead"])), c_on),
        ]);
        let constraint = ResolvedKind {
            name: "Constraint".into(),
            region: Region::Bead,
            kind_path: path(c_on),
            props: constraint_props.clone(),
            arms: vec![
                path(&["bead", "Memory", "Constraint", "Policy"]),
                path(&["bead", "Memory", "Constraint", "Requirement"]),
                path(&["bead", "Memory", "Constraint", "Scenario"]),
                path(&["bead", "Memory", "Constraint", "Specification"]),
            ],
        };
        let constraint_arm = |name: &str| ResolvedKind {
            name: name.into(),
            region: Region::Bead,
            kind_path: path(&["bead", "Memory", "Constraint", name]),
            props: constraint_props.clone(),
            arms: vec![],
        };

        let mut eval_props = memory_props();
        let e_on: &[&str] = &["bead", "Memory", "Evaluation"];
        eval_props.push(prop("subjects", false, set_refined(ref_to(&["bead"]), min_size(1)), e_on));
        let evaluation = ResolvedKind {
            name: "Evaluation".into(),
            region: Region::Bead,
            kind_path: path(e_on),
            props: eval_props,
            arms: vec![],
        };

        let cf_on: &[&str] = &["bead", "Conformance"];
        let conformance_props = vec![
            prop("constraint", false, ref_to(&["bead", "Memory", "Constraint"]), cf_on),
            prop("evaluation", false, ref_to(&["bead", "Memory", "Evaluation"]), cf_on),
        ];
        let conformance = ResolvedKind {
            name: "Conformance".into(),
            region: Region::Bead,
            kind_path: path(cf_on),
            props: conformance_props.clone(),
            arms: vec![
                path(&["bead", "Conformance", "Addresses"]),
                path(&["bead", "Conformance", "Satisfies"]),
                path(&["bead", "Conformance", "Violates"]),
            ],
        };
        let conformance_arm = |name: &str| ResolvedKind {
            name: name.into(),
            region: Region::Bead,
            kind_path: path(&["bead", "Conformance", name]),
            props: conformance_props.clone(),
            arms: vec![],
        };

        ResolvedModel {
            kinds: vec![
                memory,
                constraint,
                constraint_arm("Policy"),
                constraint_arm("Requirement"),
                constraint_arm("Scenario"),
                constraint_arm("Specification"),
                evaluation,
                conformance,
                conformance_arm("Addresses"),
                conformance_arm("Satisfies"),
                conformance_arm("Violates"),
            ],
            nominals: vec![("markdown".into(), scalar("string"))],
        }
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

#[cfg(test)]
mod runtime_tests {
    use super::packs::{issue_pack, memory_pack};
    use super::*;
    use bdp_primitives::{BdpResult, CreateBody, Id, Kind, Representation, ResourceId, Scope, Write};
    use bytes::Bytes;
    use std::sync::Mutex;

    /// A minimal `BdpScope` that records the kinds written to it. Everything else defaults to
    /// not-implemented — enough to prove the decorator validates then delegates.
    #[derive(Default)]
    struct MockScope {
        created: Mutex<Vec<String>>,
    }
    impl BdpScope for MockScope {
        fn capabilities(&self) -> Vec<bdp_primitives::PrimitiveCapabilities> {
            vec![]
        }
        async fn get(
            &self,
            r: &ResourceId,
            _s: Option<&bdp_primitives::Selector>,
        ) -> Result<BdpResult<Representation>, BdpError> {
            Err(BdpError::NotFound(r.clone()))
        }
        async fn create(
            &self,
            _id: Option<Id>,
            body: CreateBody,
        ) -> Result<BdpResult<ResourceId>, BdpError> {
            self.created.lock().unwrap().push(body.kind.0.to_string());
            Ok(BdpResult::ok(ResourceId::head(Scope::This, Id("new".into()))))
        }
        async fn put(
            &self,
            target: ResourceId,
            body: CreateBody,
        ) -> Result<BdpResult<ResourceId>, BdpError> {
            self.created.lock().unwrap().push(body.kind.0.to_string());
            Ok(BdpResult::ok(target))
        }
    }

    fn body(kind: &str, props: serde_json::Value) -> CreateBody {
        CreateBody {
            kind: Kind(kind.into()),
            r#type: ResourceId::head(Scope::This, Id("bead-type".into())),
            properties: RawJson(Bytes::from(serde_json::to_vec(&props).unwrap())),
            metadata: RawJson(Bytes::new()),
        }
    }

    fn issue_runtime() -> PackRuntime<MockScope> {
        PackRuntime::new(MockScope::default()).with_pack(issue_pack())
    }

    #[tokio::test]
    async fn create_checked_valid_delegates() {
        let rt = issue_runtime();
        let b = body(
            "bead/Issue",
            serde_json::json!({"title":"Fix","status":"open","priority":1,"blocks":[{"id":"ISSUE-2"}]}),
        );
        assert!(rt.create_checked(None, b).await.is_ok());
        assert_eq!(rt.scope().created.lock().unwrap().as_slice(), &["bead/Issue".to_string()]);
    }

    #[tokio::test]
    async fn create_checked_invalid_refused_before_scope() {
        let rt = issue_runtime();
        let b = body("bead/Issue", serde_json::json!({"title":"","status":"open","priority":9}));
        match rt.create_checked(None, b).await.unwrap_err() {
            PackError::Invalid { violations, .. } => {
                assert!(violations
                    .iter()
                    .any(|v| v.path == "title" && matches!(v.kind, ViolationKind::TooShort { .. })));
                assert!(violations
                    .iter()
                    .any(|v| v.path == "priority" && matches!(v.kind, ViolationKind::OutOfRange { .. })));
            }
            other => panic!("expected Invalid, got {other:?}"),
        }
        assert!(rt.scope().created.lock().unwrap().is_empty(), "scope must be untouched");
    }

    #[tokio::test]
    async fn decorator_create_maps_violation_to_unprocessable() {
        let rt = issue_runtime();
        // a non-ref in blocks:set<ref<Issue>> is a declared ref-ness violation
        let b = body(
            "bead/Issue",
            serde_json::json!({"title":"x","status":"open","priority":0,"blocks":["not-a-ref"]}),
        );
        let err = BdpScope::create(&rt, None, b).await.unwrap_err();
        assert!(matches!(err, BdpError::Unprocessable(_)));
        assert!(rt.scope().created.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn unknown_kind_passes_through_decorator_but_errors_in_checked() {
        let rt = issue_runtime();
        // transparent decorator: a kind the pack doesn't know passes through to the scope unchecked
        let b1 = body("bead/Widget", serde_json::json!({"anything": true}));
        assert!(BdpScope::create(&rt, None, b1).await.is_ok());
        assert_eq!(rt.scope().created.lock().unwrap().len(), 1);
        // strict facade: create_checked refuses an unregistered kind
        let b2 = body("bead/Widget", serde_json::json!({"anything": true}));
        assert!(matches!(rt.create_checked(None, b2).await, Err(PackError::UnknownKind(_))));
    }

    #[tokio::test]
    async fn apply_refuses_the_whole_set_on_one_bad_write() {
        let rt = issue_runtime();
        let good = Write::Create {
            id: None,
            body: body("bead/Issue", serde_json::json!({"title":"a","status":"open","priority":0})),
        };
        let bad = Write::Create {
            id: None,
            body: body("bead/Issue", serde_json::json!({"title":"a","status":"open","priority":99})),
        };
        let err = BdpScope::apply(&rt, &[good, bad]).await.unwrap_err();
        assert!(matches!(err, BdpError::Unprocessable(_)));
    }

    #[tokio::test]
    async fn memory_pack_sealed_arms_and_refinements() {
        let rt = PackRuntime::new(MockScope::default()).with_pack(memory_pack());
        // a Policy (sealed arm of Constraint) inherits Memory + Constraint props
        let policy = rt
            .create_checked(
                None,
                body(
                    "bead/Memory/Constraint/Policy",
                    serde_json::json!({"body":"must do X","appliesTo":[{"id":"bead-1"}]}),
                ),
            )
            .await;
        assert!(policy.is_ok(), "{policy:?}");
        // Evaluation.subjects is set<ref<bead>> {minSize:1} → an empty set fails
        let empty_eval = rt
            .create_checked(
                None,
                body("bead/Memory/Evaluation", serde_json::json!({"body":"assessment","subjects":[]})),
            )
            .await;
        assert!(matches!(empty_eval, Err(PackError::Invalid { .. })));
        // Memory.body is required
        let no_body = rt
            .create_checked(None, body("bead/Memory", serde_json::json!({})))
            .await;
        assert!(matches!(no_body, Err(PackError::Invalid { .. })));
    }

    #[test]
    fn packs_register_every_declared_kind() {
        let rt = PackRuntime::new(MockScope::default())
            .with_pack(issue_pack())
            .with_pack(memory_pack());
        // issue: Issue, Spike. memory: Memory, Constraint + 4 arms, Evaluation, Conformance + 3 arms.
        assert_eq!(rt.registered_kinds().len(), 2 + 11);
        assert!(rt.kind_for(&Kind("bead/Issue".into())).is_some());
        assert!(rt.kind_for(&Kind("bead/Memory/Constraint/Specification".into())).is_some());
        assert!(rt.kind_for(&Kind("bead/Conformance/Violates".into())).is_some());
        assert!(rt.kind_for(&Kind("bead/Nonsense".into())).is_none());
    }
}

/// Stored operations, end-to-end over a REAL backend (inmem): a mounted `fn` runs through `call`
/// via `evaluate`, a mounted `command` through `call` via `apply` — proving operations ride the
/// existing primitives with zero trait changes.
#[cfg(test)]
mod operation_tests {
    use super::PackRuntime;
    use bdp_inmem::InMemScope;
    use bdp_primitives::{
        BdpScope, CallOutcome, CreateBody, Id, Kind, RawJson, Reply, Representation, Request,
        ResourceId, Scope, ScopeName,
    };
    use bytes::Bytes;

    fn raw(v: serde_json::Value) -> RawJson {
        RawJson(Bytes::from(serde_json::to_vec(&v).unwrap()))
    }
    fn op_bead(kind: &str, props: serde_json::Value) -> CreateBody {
        CreateBody {
            kind: Kind(kind.into()),
            r#type: ResourceId::head(Scope::Named(ScopeName("types".into())), Id(kind.into())),
            properties: raw(props),
            metadata: RawJson::default(),
        }
    }
    fn here(id: &str) -> ResourceId {
        ResourceId::head(Scope::This, Id(id.into()))
    }

    #[tokio::test]
    async fn stored_fn_runs_through_call_via_evaluate() {
        let inmem = InMemScope::new("ops");
        inmem.put(here("i1"), op_bead("bead/issue", serde_json::json!({"status":"open"}))).await.unwrap();
        inmem.put(here("i2"), op_bead("bead/issue", serde_json::json!({"status":"closed"}))).await.unwrap();
        // mount a fn operation: body = `scan where status == "open"`
        let op = op_bead(
            "bead/operation/fn",
            serde_json::json!({ "body": {
                "where": {"source": {"scan": {}},
                    "pred": {"compare": {"field":"status","op":"eq","value":{"lit":"open"}}}}
            }}),
        );
        inmem.put(here("op-open"), op).await.unwrap();

        let rt = PackRuntime::new(inmem);
        let out = BdpScope::call(&rt, &here("op-open"), Request(RawJson::default())).await.unwrap();
        match out.value.unwrap() {
            CallOutcome::Reply(Reply(result)) => {
                let ids: Vec<String> = serde_json::from_slice(result.0.as_ref()).unwrap();
                assert_eq!(ids, vec!["i1".to_string()]);
            }
            _ => panic!("expected a sync Reply"),
        }
    }

    #[tokio::test]
    async fn stored_command_runs_through_call_via_apply() {
        let inmem = InMemScope::new("ops");
        // mount a command operation: body = a write-set that puts one bead
        let op = op_bead(
            "bead/operation/command",
            serde_json::json!({ "body": { "writes": [
                {"put": {"target": {"id":"seed-1"}, "kind":"bead/note",
                         "type": {"scope":"types","id":"bead/note"},
                         "properties": {"text":"hello from a command"}}}
            ]}}),
        );
        inmem.put(here("op-seed"), op).await.unwrap();

        let rt = PackRuntime::new(inmem);
        let out = BdpScope::call(&rt, &here("op-seed"), Request(RawJson::default())).await.unwrap();
        assert!(matches!(out.value, Some(CallOutcome::Reply(_))));
        // the command's apply actually wrote the bead
        match rt.scope().get(&here("seed-1"), None).await.unwrap().value.unwrap() {
            Representation::Bead { kind, properties, .. } => {
                assert_eq!(kind.0.as_ref(), "bead/note");
                assert!(String::from_utf8_lossy(&properties.0).contains("hello from a command"));
            }
            _ => panic!("expected the bead the command created"),
        }
    }

    #[tokio::test]
    async fn non_operation_bead_falls_back_to_scope_call() {
        let inmem = InMemScope::new("ops");
        inmem.put(here("plain"), op_bead("bead/issue", serde_json::json!({"status":"open"}))).await.unwrap();
        let rt = PackRuntime::new(inmem);
        let out = BdpScope::call(&rt, &here("plain"), Request(RawJson::default())).await.unwrap();
        assert!(out.not_implemented, "a non-operation bead → backend call → not_implemented");
    }

    #[tokio::test]
    async fn async_call_settles_into_an_async_result_bead() {
        let inmem = InMemScope::new("ops");
        inmem.put(here("i1"), op_bead("bead/issue", serde_json::json!({"status":"open"}))).await.unwrap();
        inmem.put(here("i2"), op_bead("bead/issue", serde_json::json!({"status":"closed"}))).await.unwrap();
        let op = op_bead(
            "bead/operation/fn",
            serde_json::json!({ "body": {
                "where": {"source": {"scan": {}},
                    "pred": {"compare": {"field":"status","op":"eq","value":{"lit":"open"}}}}
            }}),
        );
        inmem.put(here("op-open"), op).await.unwrap();
        let rt = PackRuntime::new(inmem);

        // async call → an AsyncResult ref (not a direct reply)
        let out = BdpScope::call(&rt, &here("op-open"), Request(raw(serde_json::json!({"async": true})))).await.unwrap();
        let ar_ref = match out.value.unwrap() {
            CallOutcome::Async(r) => r,
            other => panic!("expected an AsyncResult ref, got {other:?}"),
        };
        // the AsyncResult bead is born settled, carrying the result the fn computed
        match rt.scope().get(&ar_ref, None).await.unwrap().value.unwrap() {
            Representation::Bead { kind, properties, .. } => {
                assert_eq!(kind.0.as_ref(), "bead/async-result");
                let v: serde_json::Value = serde_json::from_slice(properties.0.as_ref()).unwrap();
                assert_eq!(v["settled"], serde_json::json!(true));
                assert_eq!(v["reply"], serde_json::json!(["i1"]));
            }
            other => panic!("expected the AsyncResult bead, got {other:?}"),
        }
    }
}
