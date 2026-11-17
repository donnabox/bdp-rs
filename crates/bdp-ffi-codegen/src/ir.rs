//! Intermediate representation for the BDP → Rust Service-FFI projection.
//!
//! The IR is the stable seam between the FRONT-END (today: an interim source-text
//! parser of `core.lumen`; later: Rachel's structured `lumendoc --to ast` once op
//! signatures are structured) and the EMITTER (IR → idiomatic Rust `BdpScope` trait).
//! Swapping the front-end must not perturb the emitter or the regen diff.

/// The whole projected trait.
#[derive(Debug, Clone)]
pub struct TraitModel {
    /// e.g. "BdpScope".
    pub trait_name: String,
    /// e.g. ["Send", "Sync"].
    pub supertraits: Vec<String>,
    /// Projected primitive operations, in emission order.
    pub ops: Vec<Op>,
    // NOTE: capabilities() is emitted specially (it is discovery, not a `bdp.primitive`
    // op — it has no core.lumen decl). Lydia is authoring the Capabilities/discovery form
    // (GAP 4); loop her in before locking that projection. Not modelled here yet.
}

/// One projected primitive operation = one Rust trait method.
#[derive(Debug, Clone)]
pub struct Op {
    /// Decl name in core.lumen; the canonical method name unless `rust_name` overrides.
    pub name: String,
    /// The `/// bdp = { primitive = "X" }` marker value (may differ from the decl keyword).
    pub primitive: String,
    /// `get` is the one mandatory primitive → emitted ABSTRACT (no body). Every other op
    /// is emitted with a defaulted body `{ Ok(BdpResult::not_implemented()) }` and `_`-params.
    pub mandatory: bool,
    /// Ordered parameters. The operation's subject (the `self:`/first parameter in core.lumen)
    /// projects to params[0] here — a scope-typed trait seats `&self` as the implicit scope,
    /// so the subject is the first VALUE argument, not the receiver.
    pub params: Vec<Param>,
    /// The inner result type `T` of the doubled return `Result<BdpResult<T>, BdpError>`.
    pub ret: RustType,
    /// Optional `ffi.rust.name` hint from the sparse harvest map (empty for Core today —
    /// no `ffi.*` hints are authored in core.lumen, so names derive canonically from the id).
    pub rust_name: Option<String>,
}

/// A parameter, already lowered to its final Rust spelling (the marshalling rule —
/// "reads borrow `&T`, writes own `T`", and `name?` ⇒ `Option<…>` — is applied in the
/// front-end, since borrow-vs-own is a per-op property, so the emitter stays dumb).
#[derive(Debug, Clone)]
pub struct Param {
    /// Canonical parameter name (from the core.lumen decl).
    pub name: String,
    /// Fully-rendered Rust type, e.g. `&ResourceId`, `Option<&Selector>`, `CreateBody`.
    pub ty: RustType,
}

/// A fully-rendered Rust type string (post type-map + marshalling).
#[derive(Debug, Clone)]
pub struct RustType(pub String);

impl RustType {
    pub fn new(s: impl Into<String>) -> Self {
        RustType(s.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
