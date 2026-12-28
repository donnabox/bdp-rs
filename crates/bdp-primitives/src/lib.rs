//! BDP primitives — the runtime-native Rust surface for a BDP **scope**.
//!
//! Distinct from the BDP JSON wire rep: real `ResourceId`/`Rev`/`Kind`, borrowed `&str` on the
//! call side, `Bytes`-backed raw JSON, enums for the sums. Derived from the resource model (§7).
//!
//! This is the scope's READ + STATE-MUTATION interface. Namespace / well-known-name routing (the
//! `/sys/` scheme, resolving a channel by name) lives ABOVE this layer.
//!
//! Shape: à la carte, NOT profiles. ONE trait (`BdpScope`); `get` is the only required
//! method, every other primitive defaults to `BdpResult::not_implemented()`, and a scope
//! overrides what it supports. Trait methods return `BdpResult<T>` directly (no per-op aliases).
//! `capabilities()` advertises the supported set; its per-op limit records are drafted here and
//! folded into the spec once settled.
//!
//! v0.2.3 model (core.lumen §1.4): a resource splits into a uniform protocol
//! ENVELOPE and a typed BODY — `rep<T>` is the envelope around `body: T`, and `Resource = rep<any>`.
//! 0.2.3 REINTRODUCES `rep<T>` (0.2.2 had dropped it); the envelope members are fixed and closed,
//! so a domain type contributes only `body`, never a new envelope member.
//!
//! There is NO firewall rule and NO envelope-field magic: the wire is root-addressed, so a
//! selector / filter / patch names `/body/status`, `/type`, `/metadata/…` literally. A client MAY
//! sugar the `/body` prefix away; this layer does not.
//!
//! A retired id is never reused for a different resource. `create` over one faults
//! `IdentityTaken`; a `put` faults `Erased` (410) unless it asks to `revive` the resource; an
//! unpinned read of a tombstone faults `Erased`, distinct from `NotFound` (404).

#![allow(async_fn_in_trait)]

use std::marker::PhantomData;
use std::sync::Arc;

use bytes::Bytes;

// =============================================================================
// §1  Identity & references
// =============================================================================

/// A resource scope. Wire `scope`: `null` = this scope, `"WEB"` = the web, else another scope.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
    This,
    Web,
    Named(ScopeName),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ScopeName(pub Arc<str>);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Id(pub Arc<str>);

/// The caller-proposed identity on `create` — the TAGGED two-arm union of
/// [[core.lumen#RequestedId]], carried as a type rather than as an `Option<Id>`.
///
/// WHY THIS IS A TYPE AND NOT A BOOL BESIDE AN `Id`. `CreateCaps.clientProposedId` is one bool
/// across both arms, and core.lumen:1084 makes that the client's only discovery channel: a scope
/// "MAY support a subset — `exact` but not `prefix`, say — and declines an unsupported arm `400`
/// naming it, so a client discovers per-arm support only by proposing". A flag coarser than the
/// capability it gates cannot say which arm it honours, so the ARM has to survive the trip to the
/// backend intact — an `Option<Id>` collapses it at the binding and makes a prefix proposal
/// indistinguishable from an exact one spelled the same way.
///
/// `exact` proposes `value` as the id verbatim and fails `identity-taken` if it is taken;
/// `prefix` asks the scope to mint a fresh leaf under `value` (core.lumen:1075-1077).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestedId {
    /// Propose this id verbatim. Already in use, or used and retired ⇒ `IdentityTaken`.
    Exact(Id),
    /// Mint a fresh leaf under this prefix. Cannot collide, so it never faults `IdentityTaken`.
    Prefix(Arc<str>),
}

impl RequestedId {
    /// The proposed id, when the arm is `exact`.
    pub fn exact(&self) -> Option<&Id> {
        match self {
            RequestedId::Exact(id) => Some(id),
            RequestedId::Prefix(_) => None,
        }
    }

    /// The prefix to mint under, VERBATIM, when the arm is `prefix`.
    ///
    /// NO NORMALIZING HERE, and that is the point. This returned a trimmed value until a
    /// red-green caught what the duplication costs: `under` also trims, so breaking either trim
    /// left the other one covering it and no test could tell the two apart. A guard duplicated at
    /// two sites is a guard at neither — each one's test passes on the other's work. Normalization
    /// lives in [`RequestedId::under`] alone, which is the only place that builds an id; this is an
    /// accessor and returns what the caller sent.
    ///
    /// A verbatim prefix is also what the fence check wants: `id_segment_is_bare_fence` splits on
    /// `/` and tests each segment, so it sees `-` in `-/` without this trimming it away first.
    pub fn base(&self) -> Option<&str> {
        match self {
            RequestedId::Exact(_) => None,
            RequestedId::Prefix(p) => Some(p),
        }
    }

    /// Join a minted leaf to its prefix — THE ONE PLACE `/` IS APPLIED.
    ///
    /// SEGMENT-BOUNDED, and that is the whole reason this is a function. `/` is the id's segment
    /// separator — the same boundary the spec's type-path prefix match is bounded at (core.lumen:428:
    /// "a prefix matches only at a `/`") — so minting `issueabc` under `issue` would make a sibling
    /// look like a child. Three backends each spelling the join is three chances to differ, and a
    /// playtest against another implementation is exactly where that difference would surface.
    ///
    /// An empty base yields the bare leaf rather than a leading `/`, so `prefix: ""` means the same
    /// as proposing nothing — a root-level mint, not an id that starts at the route's fence.
    pub fn under(base: &str, leaf: &str) -> Id {
        let base = base.trim_end_matches('/');
        if base.is_empty() {
            Id(Arc::from(leaf))
        } else {
            Id(Arc::from(format!("{base}/{leaf}").as_str()))
        }
    }
}

/// Opaque revision token — equality ONLY; no order/time/allocation in its spelling.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Rev(pub Arc<str>);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Kind(pub Arc<str>);

/// resourceID — the identity triple. `rev: None` = head/track-latest; `Some` = pinned.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ResourceId {
    pub scope: Scope,
    pub id: Id,
    pub rev: Option<Rev>,
}

/// The well-known changefeed channel id (core.lumen L668, L672: `pull` reads "a Channel — the
/// changefeed (well-known `/sys/changes`) or a declared stream").
///
/// So the changefeed is one of exactly two things the spec says `pull` reads, named in the
/// primitive's own description. It is not a narrower cousin of `pull` that happens to be routable
/// that way: a scope offering only this target advertises `pull` truthfully.
pub const CHANGEFEED_ID: &str = "sys/changes";

impl ResourceId {
    pub fn head(scope: Scope, id: Id) -> Self {
        Self { scope, id, rev: None }
    }
    /// Whether this names the well-known changefeed, the first of `pull`'s two channel targets.
    pub fn is_changefeed(&self) -> bool {
        &*self.id.0 == CHANGEFEED_ID
    }
    pub fn pinned(scope: Scope, id: Id, rev: Rev) -> Self {
        Self { scope, id, rev: Some(rev) }
    }
    /// For a position that takes an unpinned ref (bdp#639): a `rev` is declined, never ignored.
    /// Those are the `resource` of put, patch, delete and revisions, and the `channel` of pull and
    /// push.
    pub fn require_unpinned(&self, param: &str) -> Result<(), BdpError> {
        match self.rev {
            None => Ok(()),
            Some(_) => Err(BdpError::InvalidParameter {
                param: param.into(),
                detail: format!("`{param}` takes an unpinned reference; re-send without `rev`"),
            }),
        }
    }
}

/// resourceRef — `ref<T>` ( = `ResourceId` + phantom target type). Typed above; erases to
/// `ResourceId` at the surface. `fn() -> T` keeps it covariant and `Send`/`Sync` regardless of T.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Ref<T> {
    pub id: ResourceId,
    _marker: PhantomData<fn() -> T>,
}

impl<T> Ref<T> {
    pub fn new(id: ResourceId) -> Self {
        Self { id, _marker: PhantomData }
    }
    pub fn erase(self) -> ResourceId {
        self.id
    }
}

// =============================================================================
// §2  rep<T> — the representation: a fixed envelope around a typed body (core.lumen §1.4)
// =============================================================================

/// Raw JSON held zero-copy from the backend (postgres `jsonb`/`bytea`, a file's bytes).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RawJson(pub Bytes);

/// `rep<T>` — the representation of a versioned resource: the protocol envelope around a typed
/// `body: T`. The by-value form a read returns (`Ref<T>` is the by-reference form).
///
/// The envelope members are FIXED and CLOSED — a domain type contributes only `body`, never a new
/// envelope member. `id`, `type` and `body` are always present; the rest is optional. On a
/// representation `id.rev` is the RESOLVED revision; a reference with no `rev` floats to current.
///
/// A domain type is written as the body ALONE and tagged (`type Issue is Bead { … }`); the envelope
/// is applied at the point of use (`get(ref<Issue>) -> rep<Issue>`). Nothing nests the body's
/// fields — `rep<T>` does that, explicitly, once.
#[derive(Clone, Debug)]
pub struct Rep<T> {
    /// The resource's identity; on a representation `rev` is the resolved revision.
    pub id: ResourceId,
    /// Who names `type` — a package (bead) or a registry like IANA (content). `None` ⇒ ad-hoc /
    /// duck-typed. `Authority = ResourceRef`, erased to a `ResourceId` here.
    pub authority: Option<ResourceId>,
    /// The type path (`PathString`) — "issue/task" for a bead kind, "text/plain" for content.
    pub r#type: Kind,
    /// The typed body — the domain payload. `RawJson` for an untyped `Resource` (`rep<any>`), a
    /// record for a bead, raw bytes/text for a content resource.
    pub body: T,
    /// Opaque per-resource sidecar the protocol does not interpret.
    pub metadata: Option<RawJson>,
    /// Who caused this revision, how its period began, and when.
    pub provenance: Option<Provenance>,
    /// The resource's birth time, denormalized onto every revision.
    pub created_at: Option<Timestamp>,
    /// How the resource is kept — durable, ephemeral, or intrinsic.
    pub storage_class: Option<StorageClass>,
    /// `Some(true)` ON A TOMBSTONE — the final, retired revision `delete` mints, whose `body` is
    /// null. Absent or false on a live revision.
    ///
    /// rc2 (`a61a499e`, #448) settles what rc1 left open, and it reverses a decision I took on
    /// rc1's silence: a tombstone IS a `Resource`. It is "a real, pinnable revision: it appears in
    /// `revisions` (which yields `Resource`) and resolves through a pinned reference." I had
    /// omitted tombstones from `revisions` on the grounds that `snapshot<Resource>` had nothing to
    /// carry one — correct about rc1's types, wrong about the intent, and rc2 supplies the member
    /// that makes it expressible.
    ///
    /// SERVICE-MANAGED, with three different answers a write must give: minted only by `delete`,
    /// REFUSED on `create`, IGNORED on `put`, and read-only to `patch` (`/retired` joins
    /// `/id`, `/provenance`, `/createdAt` in the refused envelope paths). A write can neither
    /// forge nor clear a tombstone.
    pub retired: Option<bool>,
}

impl<T> Rep<T> {
    /// The identity (and resolved rev) of this representation.
    pub fn id(&self) -> &ResourceId {
        &self.id
    }
}

/// `Resource` = `rep<any>` — an untyped representation, used where the body type is unknown or
/// open (a mixed listing, a generic read). This is the shape a STORE deals in: at the storage
/// layer every body is opaque JSON, and typed `Rep<Issue>` projections live above this trait.
pub type Resource = Rep<RawJson>;

/// A vacuous kind marker (core.lumen §1.4) — a body type tagged `is Bead` is a package-authored
/// record. It adds no members; it marks intention, lets a signature demand a bead, and carries the
/// enforcement that a bead body is a record under a package authority. It is the implicit ROOT of a
/// bead's kind path and contributes NO path segment: `type Issue is Bead` ⇒ kind `"issue"`.
///
/// Uninhabited on purpose: it is a marker for the type level, never a runtime value. (0.2.2 had
/// deleted this as vestigial; 0.2.3 makes it load-bearing again.)
#[derive(Clone, Debug)]
pub enum Bead {}

/// The complement of [`Bead`] — a body type tagged `is Content` is a registry-named (media-type)
/// resource with an opaque body (bytes / text). A root marker; contributes no path segment.
#[derive(Clone, Debug)]
pub enum Content {}

/// How a Resource is kept — core.lumen §1.6. Orthogonal to the scope's revision model; says only
/// whether a resource is persisted. Durable is replicated and exported; ephemeral is local and
/// never exported; intrinsic is computed by the service, not stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageClass {
    Durable,
    Ephemeral,
    Intrinsic,
}

/// One slot of a batch `resolve`: present, absent (404), or erased (410, tombstone rev). A single
/// `get` returns `NotFound`/`Erased` as a `BdpError` instead (one ref).
#[derive(Clone, Debug)]
pub enum ResolvedResource {
    Present(Resource),
    Absent,
    Erased(Rev),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Timestamp(pub Arc<str>); // RFC 3339; opaque.

/// Per-revision provenance. `previous_revision` is the before-image pointer (compensation basis).
#[derive(Clone, Debug)]
pub struct Provenance {
    pub principals: Vec<Principal>,
    pub inception: Inception,
    pub committed_at: Timestamp,
    pub message: Option<String>,
    pub previous_revision: Option<Rev>,
}

#[derive(Clone, Debug)]
pub struct Principal(pub RawJson); // opaque at this layer.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// How the resource's present period began.
pub enum Inception {
    Create,
    Import,
    /// Brought back from deletion by a `put` with `revive`.
    Revive,
    Unknown,
}

// =============================================================================
// §3  BdpResult<T> — the common result envelope
// =============================================================================

/// Keep the payload `T` clean; park the noise beside it. `value` is `None` when the scope does
/// not support this primitive (`not_implemented`), or when a primitive legitimately yields
/// nothing. Every primitive returns `Result<BdpResult<T>, BdpError>`.
#[derive(Clone, Debug)]
pub struct BdpResult<T> {
    pub value: Option<T>,
    pub not_implemented: bool,
    pub protocol: ProtocolMeta, // protocol noise — common to every scope
    pub scope: ScopeMeta,       // scope-specific noise — open, never load-bearing
}

impl<T> BdpResult<T> {
    pub fn ok(value: T) -> Self {
        Self { value: Some(value), not_implemented: false, protocol: ProtocolMeta::default(), scope: ScopeMeta::default() }
    }
    pub fn not_implemented() -> Self {
        Self { value: None, not_implemented: true, protocol: ProtocolMeta::default(), scope: ScopeMeta::default() }
    }
    pub fn with_protocol(mut self, protocol: ProtocolMeta) -> Self {
        self.protocol = protocol;
        self
    }
}

/// Protocol noise — facts the caller MAY use but usually ignores.
#[derive(Clone, Debug, Default)]
pub struct ProtocolMeta {
    pub rev: Option<Rev>,
    pub cursor: Option<Cursor>,
    pub head: Option<bool>,
    pub transaction: Option<Transaction>,
    pub warnings: Vec<Warning>,
}

/// Scope-specific noise — an open bag (e.g. `{sql, rows_scanned, plan, elapsed_ms}`).
#[derive(Clone, Debug, Default)]
pub struct ScopeMeta(pub RawJson);

#[derive(Clone, Debug)]
pub struct Warning {
    pub code: String,
    pub detail: String,
}

// =============================================================================
// §4  List & filter inputs (the low bar)
// =============================================================================

/// A field path as literal segments (`["properties","status"]`); a dotted key stays one segment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldPath(pub Vec<String>);

/// `Filter` — the flat conjunction `list`/`changes`/`export` take, and (0.2.3) the SAME grammar a
/// `precondition` write guard is expressed in. Each condition → one storage predicate; the full
/// `filter`/`BDPAst` goes through `evaluate`. (Renamed from `ListFilter` in 0.2.3, because it is no
/// longer list-only — it is projected onto the query string as a write guard too.)
#[derive(Clone, Debug, Default)]
pub struct Filter(pub Vec<ListCondition>);

/// The NINE addressable roots of a representation: EXACTLY the closed `rep<T>` envelope.
///
/// Resolved 2026-11-28 (gastownhall/bdp#468, `listCondition`), which replaced the four-name
/// parenthetical previously cited: *"the first segment names a root member: one of the
/// resource's CLOSED envelope fields (`id`, `authority`, `type`, `body`, `metadata`, `provenance`,
/// `createdAt`, `storageClass`, `retired`)"*, and *"The filterable roots are EXACTLY that closed
/// envelope."*
///
/// The old four-name reading was NOT a misreading of a clear line — core.lumen:1282's parenthetical
/// had no closing word, so neither four nor nine was derivable from a tagged normative line, and
/// exactly one `/// normative:` line in the whole document spoke to filter roots at all. The ruling
/// is what closed it; this list is the ruling, not an inference from the shape of a list.
///
/// ORDER IS THE ENVELOPE'S, not alphabetical, so this reads against `rep<T>` member by member.
pub const ADDRESSABLE_ROOTS: [&str; 9] = [
    "id",
    "authority",
    "type",
    "body",
    "metadata",
    "provenance",
    "createdAt",
    "storageClass",
    "retired",
];

impl Page {
    /// Resource reads and change-log windows require positive limits.
    pub fn positive_limit(&self) -> Result<(), BdpError> {
        if self.limit == Some(0) {
            return Err(BdpError::InvalidParameter { param: "limit".into(), detail: "must be positive".into() });
        }
        Ok(())
    }

    /// Ordinals apply only to the change log.
    pub fn reject_from(&self, op: &str) -> Result<(), BdpError> {
        if matches!(op, "list" | "revisions") { self.positive_limit()?; }
        if self.from.is_some() {
            return Err(BdpError::InvalidParameter {
                param: "from".into(),
                detail: format!(
                    "`from` (an Ordinal) only applies to the change log: `{op}` is a snapshot read and has no stable \
                     ordinals, so it resumes from a cut `Cursor` with `after` \
                     (gastownhall/bdp#470)"
                ),
            });
        }
        Ok(())
    }
}

impl Filter {
    /// Reject a `FieldPath` whose FIRST SEGMENT is not one of [`ADDRESSABLE_ROOTS`].
    ///
    /// RATIFIED 2026-11-28 (gastownhall/bdp#468) on both halves at once — the FAULT and the
    /// SET. A non-member first segment faults `invalid-parameter` (400), *"a malformed filter, not
    /// an unsatisfied one"*, and *"a scope MUST NOT resolve it against the body (so a filter on
    /// `["id"]` names the resource's identity, never a body member called `id`)"*.
    ///
    /// The ruling went a way not predicted here, and the record is worth keeping straight:
    /// both silent options were live here and both were measured. `bdp-inmem` fell through to
    /// body-relative, so `["id"]` read a body member named `id` and a caller filtering on identity
    /// was **shadowed by payload content** — that one the ruling kills outright. `bdp-fs` navigated
    /// a literal envelope, so it RESOLVED `["id"]`/`["createdAt"]`, which the four-name reading
    /// called non-conformant and the ruling calls CORRECT. fs was right about which names resolve
    /// and wrong only about the SHAPE it resolved them to (a bare `id` string, where the wire's
    /// `id` is `{scope?, id, rev?}`). An impl can be non-conformant in the direction the spec was
    /// about to move.
    ///
    /// `["nonsense"]` agreed across both only because no body carried that member, which is
    /// agreement by accident: add one and they diverge. A filter that silently answers about the
    /// wrong thing, or silently restricts to nothing, is the worst failure mode a filter has.
    ///
    /// THE SUBTLETY, kept crisp because it is the easy thing to get wrong: a VALID root with a
    /// missing sub-member (`["body","nonexistent"]`) stays a **no-match** — ordinary absent-field
    /// semantics, unchanged. Only an INVALID FIRST SEGMENT faults. Bad root ⇒ fault; valid root,
    /// absent member ⇒ no match.
    ///
    /// One grammar, one validation: this applies wherever a `Filter` is accepted — `list`'s
    /// `?where=`, `export`'s `where`, and the write guard's `?precondition=` — which is the same
    /// scope-wide reading that makes `ListCaps.conditions` the single Filter advertisement.
    pub fn validate_roots(&self) -> Result<(), BdpError> {
        for cond in &self.0 {
            // `is-type` names a TYPE, not a field path, so it has no root to validate.
            let Some(field) = cond.field() else { continue };
            match field.0.first() {
                Some(seg) if ADDRESSABLE_ROOTS.contains(&seg.as_str()) => {}
                Some(seg) => {
                    return Err(BdpError::InvalidParameter {
                        param: "where".into(),
                        detail: format!(
                            "`{seg}` is not an addressable root: a field path's first segment \
                             names one of the resource's closed envelope fields {:?} \
                             (gastownhall/bdp#468). The list is EXHAUSTIVE — every name it \
                             refuses is refused, and `{seg}` is not resolved against the body. A \
                             valid root whose named sub-member is absent is a no-match, not this \
                             fault.",
                            ADDRESSABLE_ROOTS
                        ),
                    })
                }
                None => {
                    return Err(BdpError::InvalidParameter {
                        param: "where".into(),
                        detail: "a field path must name at least a root member".into(),
                    })
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub enum ListCondition {
    Compare { field: FieldPath, op: CompareOp, value: RawJson },
    Matches { field: FieldPath, pattern: String, using: MatchKind },
    Has { field: FieldPath },
    Missing { field: FieldPath },
    Contains { field: FieldPath, value: RawJson },
    ContainsAny { field: FieldPath, values: Vec<RawJson> },
    Excludes { field: FieldPath, value: RawJson },
    IsType { r#type: TypeRef, r#match: TypeMatch },
    /// Matches exactly when `condition` does not, so `not` over an absent member matches.
    Not { condition: Box<ListCondition> },
    /// `condition` reads `authority` as the scope at `base` SERVES it (see [`served_scope`]).
    /// A server adds this around a filter it received; it has no wire form of its own.
    ServedFrom { base: String, condition: Box<ListCondition> },
}

impl ListCondition {
    /// The condition inside any `not` and `served-from` wrappers.
    pub fn innermost(&self) -> &ListCondition {
        match self {
            ListCondition::Not { condition } | ListCondition::ServedFrom { condition, .. } => {
                condition.innermost()
            }
            other => other,
        }
    }

    /// The field this condition reads. `is-type` names a type instead.
    pub fn field(&self) -> Option<&FieldPath> {
        match self.innermost() {
            ListCondition::Compare { field, .. }
            | ListCondition::Matches { field, .. }
            | ListCondition::Has { field }
            | ListCondition::Missing { field }
            | ListCondition::Contains { field, .. }
            | ListCondition::ContainsAny { field, .. }
            | ListCondition::Excludes { field, .. } => Some(field),
            ListCondition::IsType { .. }
            | ListCondition::Not { .. }
            | ListCondition::ServedFrom { .. } => None,
        }
    }
}

/// Whether a string is an absolute URI: it starts with a scheme (`https:`, `urn:`, `tag:`, ...).
pub fn is_absolute_uri(s: &str) -> bool {
    s.split_once(':').is_some_and(|(scheme, _)| {
        scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    })
}

/// The `scope` an authority is served with by the scope at `base`, given its STORED scope. No scope,
/// or a bare scope id, is this scope. An absolute one is served exactly as written.
pub fn served_scope<'a>(stored: Option<&'a str>, base: &'a str) -> &'a str {
    match stored {
        // How the stores spell the `"uri"` arm.
        Some("WEB") => "uri",
        Some("uri") => "uri",
        Some(s) if is_absolute_uri(s) => s,
        _ => base,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelativeId(pub String);

/// A type: a path, in the namespace of the authority that defines it (core.lumen#TypeRef).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeRef {
    /// `None` names the path under any authority.
    pub authority: Option<ResourceId>,
    pub r#type: RelativeId,
}

impl TypeRef {
    /// A reference by path alone.
    pub fn bare(path: impl Into<String>) -> Self {
        Self { authority: None, r#type: RelativeId(path.into()) }
    }

    /// Whether a resource's type PATH satisfies this reference. Comparing the authority is each
    /// backend's job, in its stored form.
    pub fn matches_path(&self, path: &str, ad_hoc: bool, mode: TypeMatch) -> bool {
        let want = self.r#type.0.as_str();
        match mode {
            TypeMatch::Exact => path == want,
            TypeMatch::IsA => {
                (!ad_hoc || ad_hoc_can_be_a(want))
                    && path.strip_prefix(want).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            }
        }
    }
}

/// How `is-type` matches: that type exactly, or it and its subtypes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TypeMatch {
    Exact,
    #[default]
    IsA,
}

/// The type paths the core authority defines (core.lumen, "FIXED CORE TYPE PATHS").
pub const CORE_TYPES: [&str; 8] = [
    "rel", "beadtype", "beadtype/relationship-type", "operation", "channel", "alias",
    "capabilities", "content",
];

/// Whether a resource with no authority can be `is-a` the type at `want` by its path. Never for a
/// Core type: a bare `channel/custom` does not refine `channel` (bdp#795).
pub fn ad_hoc_can_be_a(want: &str) -> bool {
    !CORE_TYPES.contains(&want)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompareOp { Eq, Ne, Lt, Le, Gt, Ge, In }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchKind { Substring, Glob, Regex }

/// Windowed paging — resume `after` a cursor XOR start `from` an ordinal, with a `limit`.
#[derive(Clone, Debug, Default)]
pub struct Page {
    pub after: Option<Cursor>,
    pub from: Option<Ordinal>,
    pub limit: Option<u32>,
}

/// Read projection (JSON Pointer paths). Shape shared with the spec's `selector`; held opaque.
#[derive(Clone, Debug)]
pub struct Selector(pub RawJson);

// =============================================================================
// §5  Writes — single writes + the `apply` write-set (no `update`; put=full, patch=delta)
// =============================================================================

/// The create/put input — the rep ENVELOPE minus the identity (which rides the call). 0.2.3: the
/// body is `any` and the envelope is root-addressed, so this mirrors [`Rep`] exactly.
///
/// Migrated from the pre-0.2.3 shape, which was left un-scrubbed during the 0.2.2 read-side pass:
/// `kind` → `r#type` (the type PATH), the old type-ref `r#type` → `authority`, `properties` →
/// `body`. `create` input is CLOSED — an envelope member Core does not define is refused, not
/// ignored (that does not reach inside `body`/`metadata`, which Core does not interpret).
#[derive(Clone, Debug)]
pub struct CreateBody {
    /// Who names `type`. `None` ⇒ ad-hoc, or server-resolved from `type` on a write.
    pub authority: Option<ResourceId>,
    /// The type path (`PathString`).
    pub r#type: Kind,
    /// The typed body (`any` here) — the domain payload.
    pub body: RawJson,
    /// Opaque sidecar; absent ⇒ no metadata.
    pub metadata: Option<RawJson>,
}

/// RFC 6902 patch, ROOT-ADDRESSED over the representation (0.2.3): `/body/…`, `/metadata/…`,
/// `/type`, `/authority`. The immutable envelope (`id`, `createdAt`, `provenance`) and computed
/// properties are read-only. This is how `type` / `authority` are mutated — there are no distinct
/// arguments for them. (Pre-0.2.3 this was limited to `/properties` + `/metadata`.) Raw here.
#[derive(Clone, Debug)]
pub struct JsonPatch(pub RawJson);

/// The 0.2.3 write guards. **Preconditions, NEVER body** — each rides the request line (a header or
/// the query string), so a `put` body stays exactly the representation and a `patch` body stays
/// exactly the JSON Patch, unwrapped and correctly typed (core.lumen §write-guards).
///
/// Carried by `put`, `patch` and `delete`; `if_absent` is `put`-ONLY and a scope MUST refuse it
/// elsewhere.
#[derive(Clone, Debug, Default)]
pub struct Guards {
    /// `ifRevision` → `If-Match: "<Rev>"` (a strong entity-tag, RFC 9110 §8.8.3). Optimistic
    /// concurrency: a stale value makes NO change and faults `RevisionMismatch` (412).
    pub if_revision: Option<Rev>,
    /// If-Match: * requires a live resource.
    pub if_present: bool,
    /// `ifAbsent` → `If-None-Match: *`. Create-if-absent: the write applies only if nothing is
    /// there, else faults `IdentityTaken` (409 — the same code as a `create` collision, so a client
    /// has ONE id-taken handler). `put` only.
    pub if_absent: bool,
    /// `precondition` → `?precondition=<Filter>`. A STATE guard: the write applies only if the
    /// current resource satisfies the Filter, else faults `PreconditionFailed` (412). Same flat-AND
    /// grammar `list` uses.
    pub precondition: Option<Filter>,
    /// `revive` → `?revive=true`. `put` only: bring a deleted resource back. On a live or unused
    /// id it changes nothing. A scope advertising `PutCaps.revive: false` refuses it (400).
    pub revive: bool,
}

impl Guards {
    pub fn if_revision(rev: Rev) -> Self {
        Self { if_revision: Some(rev), ..Default::default() }
    }
    pub fn if_absent() -> Self {
        Self { if_absent: true, ..Default::default() }
    }
    /// True when no guard is set (the unguarded write path).
    pub fn is_empty(&self) -> bool {
        !self.if_present && self.if_revision.is_none() && !self.if_absent && self.precondition.is_none()
    }
}

/// One write in an `apply` write-set — 1:1 with the single-write methods (create/put/patch/delete).
#[derive(Clone, Debug)]
pub enum Write {
    /// bCreate — server allocates the id when `id` is `None`. Guards do not apply: `create` is
    /// already fail-if-exists, and create-if-absent at a known id is `put` with `if_absent`.
    /// `requested` is the TAGGED proposal ([`RequestedId`]), not an `Option<Id>`: the `prefix`
    /// arm has to reach the store intact so the store can mint a leaf under it. It was
    /// `id: Option<Id>` until the arm landed, which collapsed `prefix` at the binding.
    Create { requested: Option<RequestedId>, body: CreateBody },
    /// bPut — client-id full-state upsert.
    Put { target: ResourceId, body: CreateBody, guards: Guards },
    /// bPatch — root-addressed JSON Patch delta.
    Patch { target: ResourceId, patch: JsonPatch, guards: Guards },
    /// bDelete — tombstone.
    Delete { target: ResourceId, guards: Guards },
}

impl Write {
    /// The checks every backend runs before applying a write: an unpinned target, and numbers
    /// that can be kept exactly ([`reject_inexact_numbers`]).
    pub fn validate(&self) -> Result<(), BdpError> {
        match self {
            Write::Put { target, .. } | Write::Patch { target, .. } | Write::Delete { target, .. } => {
                target.require_unpinned("resource")?
            }
            Write::Create { .. } => {}
        }
        match self {
            Write::Create { body, .. } | Write::Put { body, .. } => {
                reject_inexact_numbers("body", &body.body.0)?;
                match &body.metadata {
                    Some(m) => reject_inexact_numbers("metadata", &m.0),
                    None => Ok(()),
                }
            }
            Write::Patch { patch, .. } => reject_inexact_numbers("patch", &patch.0 .0),
            Write::Delete { .. } => Ok(()),
        }
    }
}

/// Write ops return the **pinned ref**: the written `ResourceId` whose `rev` is the minted
/// revision (precision principle — base signatures return `pinned<resource>`; a non-versioned
/// scope relaxes to `unpinned` via capability). The create-vs-update lifecycle is NOT on the
/// write return — it is read from `ChangeEvent.op` on the changefeed, its canonical home.
///
/// (The former `WriteResult { reference, created, op }` was removed: the wire returns only the
/// pinned ref, so `created`/`op` had no body home and a `RemoteScope` could not reproduce them —
/// breaking the "RemoteScope IS a BdpScope" invariant.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeOp { Create, Update, Delete }

// =============================================================================
// §6  Changefeed
// =============================================================================

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Ordinal(pub u64);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Cursor(pub Bytes);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Transaction(pub Arc<str>);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Cause(pub Arc<str>);

/// core.lumen#CallId — a correlation token naming ONE call (a node in the call tree). Opaque
/// string; minted by the server when a scope reports none (gastownhall/bdp#682).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CallId(pub Arc<str>);

/// One committed change. The new revision IS `subject.rev`.
#[derive(Clone, Debug)]
pub struct ChangeEvent {
    pub ordinal: Ordinal,
    pub at: Timestamp,
    pub subject: ResourceId,
    pub subject_kind: Option<Kind>,
    pub op: ChangeOp,
    pub content: Option<ChangeContent>,
    pub transaction: Transaction,
    pub cause: Option<Cause>,
    pub caused_by: Option<Cause>,
    pub provenance: Option<Provenance>,
}

/// A change-log entry. A call frame has no resource subject. Keep its full
/// envelope so a proxy preserves the operation, outcome and correlation fields.
#[derive(Clone, Debug)]
pub enum ChangeRecord {
    Resource(ChangeEvent),
    CallFrame { ordinal: u64, at: String, transaction: String, fields: RawJson },
}

impl ChangeRecord {
    pub fn ordinal(&self) -> u64 {
        match self {
            Self::Resource(e) => e.ordinal.0,
            Self::CallFrame { ordinal, .. } => *ordinal,
        }
    }
}

impl BdpResult<Vec<ChangeRecord>> {
    pub fn resource_events(self) -> BdpResult<Vec<ChangeEvent>> {
        let value = self.value.map(|records| records.into_iter().filter_map(|record| match record {
            ChangeRecord::Resource(event) => Some(event),
            ChangeRecord::CallFrame { .. } => None,
        }).collect());
        BdpResult { value, not_implemented: self.not_implemented, protocol: self.protocol, scope: self.scope }
    }
}

/// The change payload for an `Updated` event — the encoding axis (orthogonal to lifecycle).
/// core.lumen `ChangeContent`: `full` carries a post-image (the unified `Resource`); `patch` a delta.
#[derive(Clone, Debug)]
pub enum ChangeContent {
    Full { representation: Resource },
    Patch { patch: JsonPatch },
}

// =============================================================================
// §7  eval / call / export-import
// =============================================================================

/// The expression `evaluate` is handed. Impl path targets `LumenAst` first (hybrid lower-to-SQL +
/// in-memory); `BdpAst` is deferred/empirical (2026-11-13).
#[derive(Clone, Debug)]
pub enum Expr<'a> {
    BdpAst(BdpAst),
    BdpText(&'a str),
    LumenAst(LumenAst),
    LumenText(&'a str),
    StgSpecific(&'a str),
    Other { kind: &'a str, body: RawJson },
}

/// Placeholder for the bounded query IR. Walk-op (for the eventual SQL lowering):
/// `{ relationship: { prop?, family? }, direction: forward|reverse, depth: uint }` →
/// `WHERE fromprop=prop AND/OR family=family`, pivot from/to by direction, recurse to depth.
#[derive(Clone, Debug)]
pub struct BdpAst(pub RawJson);

/// Placeholder for the typed Lumen AST.
#[derive(Clone, Debug)]
pub struct LumenAst(pub RawJson);

/// `evaluate -> any`. Raw here; a typed `evaluate<T>` is a surface projection above.
#[derive(Clone, Debug)]
pub struct Value(pub RawJson);

/// The input to `call` — the Operation's argument record. Raw at this layer.
#[derive(Clone, Debug)]
pub struct Request(pub RawJson);

/// `Outcome<T, E>` — how an OPERATION (a `call` callable) settles, per core.lumen 0.2.3. Distinct
/// from a PRIMITIVE, which returns its value or faults with a Problem and declares no `E`.
///
/// The dispatch rule: a PRE-dispatch failure is a bare Problem with no `Outcome` (it surfaces as
/// the outer `Err(BdpError)`); a POST-dispatch failure rides the `Outcome` as `Fault`. A command
/// with a domain refusal declares `Result<T, E>` — `E` is business refusals only; not-found and
/// malformed stay Problems.
#[derive(Clone, Debug)]
pub enum Outcome<T, E> {
    /// Settled successfully.
    Ok(T),
    /// A DECLARED business refusal (the operation's `E`) — not a fault.
    Refused(E),
    /// A post-dispatch fault (a Problem raised after the operation was entered).
    Fault(BdpError),
    /// The operation was canceled.
    Canceled,
}

/// An operation's declared refusal payload (`E`), opaque at this layer.
#[derive(Clone, Debug)]
pub struct Refusal(pub RawJson);

/// What a successful `call` settles WITH.
#[derive(Clone, Debug)]
pub enum CallValue {
    Reply(Reply),
}

#[derive(Clone, Debug)]
pub struct Reply(pub RawJson);

/// What a `call` SETTLES to, trait-side: the `Outcome`, PLUS the `Reply` envelope's correlation
/// members (core.lumen#Reply — `callId`, `cause`, `transaction`).
///
/// The bare `Outcome` had no room for them (gastownhall/bdp#682), so `RemoteScope::call` read them
/// off the wire and dropped them, a proxying `bdp serve` over a `RemoteScope` could not forward a
/// scope's `transaction` (or its own `callId`), and `bdp call` could not print the `callId` of the
/// call it just made. A scope that tracks no correlation of its own returns [`CallReply::bare`];
/// the server then mints `callId`/`cause` for it exactly as before, and emits `transaction` only
/// when the scope reported one.
#[derive(Clone, Debug)]
pub struct CallReply {
    pub outcome: Outcome<CallValue, Refusal>,
    pub call_id: Option<CallId>,
    pub cause: Option<Cause>,
    pub transaction: Option<Transaction>,
}

impl CallReply {
    /// An outcome with no correlation of its own — the common case for a scope that does not track
    /// the `Reply` envelope. The server supplies `callId`/`cause`.
    pub fn bare(outcome: Outcome<CallValue, Refusal>) -> Self {
        Self { outcome, call_id: None, cause: None, transaction: None }
    }
}

/// A durable reservation is created before an unsafe call can have effects.
/// Empty records signal an interrupted dispatch and must never cause a retry.
pub enum CallReservation {
    Volatile,
    Reserved,
    Existing(Option<RawJson>),
}

/// One line of an export: begin marker, resource record, or end marker (JSONL framing).
#[derive(Clone, Debug)]
pub enum ExportRecord {
    Begin(ExportBegin),
    Record(Resource),
    End(ExportEnd),
}

/// `import` refuses a PROJECTED stream (400): a cut-down record would overwrite the whole resource.
/// A `filtered` stream is accepted, since each of its records is a whole resource.
///
/// Every backend calls this before applying anything.
pub fn reject_projected_restore(records: &[ExportRecord]) -> Result<(), BdpError> {
    if records.iter().any(|r| matches!(r, ExportRecord::Begin(b) if b.projected)) {
        return Err(BdpError::Unprocessable(
            "import: this stream is labelled `projected` — a record cut down by `select` would \
             overwrite the whole resource. Re-export without `select`."
                .into(),
        ));
    }
    Ok(())
}

/// `select` on `export` is honored iff the scope ADVERTISES a selector, else refused.
///
/// #461 (2026-11-27) gave `ExportCaps` a `selector` field and set the refusal at **400
/// `invalid-parameter`**, not the `limit-exceeded` (422) this previously raised and not the CATR's
/// looser 405. The reason is the capability-scope test that settled `/bdp/openapi`:
/// `capability-not-supported` and its 405 are OPERATION-level — an un-offered primitive — while a
/// **selector is a read parameter**, so an unsupported one is a parameter fault. Rides export's
/// existing `[400]`, so no new fault row.
///
/// (A keep-400-vs-405 confirm is pending. Moving off 422 is right either way: both live
/// candidates differ from 422 in the same direction, so this is progress under both, and a flip
/// is one constant here.)
///
/// THE ADVERTISEMENT IS READ, NOT ASSUMED. The flag comes from the scope's own `ExportCaps`, so a
/// backend that later implements a selector stops refusing without this function changing — the
/// same shape as `revisions` advertising off `revision_model`. Hardcoding `false` here would make
/// the wrong pairing writable; deriving it makes the drift unrepresentable.
///
/// rc2 names the silent-failure class itself: "silently ignoring a resume cursor or a transport
/// selector — returning the whole set from the start, or the default encoding, as if the param
/// were absent — is NON-CONFORMANT". `export` used to drop it silently; that was found by
/// measurement, after a measurement of mine that was wrong.
/// WHICH READ a selector is being offered to. An ENUM, not the `&str` this took before.
///
/// The old signature took `op: &str` for the message and then read `ExportCaps.selector`
/// unconditionally, whatever op it had been handed. That was correct while `export` was the only
/// caller and silently wrong the moment it was not: asked about `get`, it consulted EXPORT's flag,
/// so a scope advertising a selector on export and not on get would have had a selector accepted on
/// get. A latent defect that only a second caller could expose, and this is that second caller.
///
/// The enum makes a new read a compile error here rather than a wrong answer at the call site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectorSite {
    Get,
    Resolve,
    List,
    Revisions,
    Export,
}

/// Decline a selector a scope advertises `false` — 400 `invalid-parameter`.
///
/// GOVERN-THE-FLAG, core.lumen:1654 (merged): *"An advertised capability value GOVERNS behaviour;
/// it is not decorative. A scope MUST act on what it advertises — honour an option it advertises
/// support for, and decline the request `400` when it advertises `false` — and MUST NOT silently
/// ignore the parameter and return an unqualified success. A discovery flag a client cannot rely on
/// to predict the outcome is a conformance defect, not a nicety."*
///
/// The status is the same one a numeric bound declines with (core.lumen:1653): a BOOLEAN capability
/// advertised false declines `400` (`invalid-parameter`) — the fault surface does not split the two
/// by status.
///
/// THE FAULT NAMES THE SITE'S OWN CAPABILITY FIELD, which matters most for `resolve`: it forwards
/// to `get` internally, and naming `GetCaps.selector` in the fault would leak that forwarding to a
/// client who asked about `resolve` and would send them to the wrong flag to fix it.
///
/// `Revisions` has no selector field in its capability record at all, so none can ever be
/// advertised and the refusal is unconditional — stated as such rather than as a `false` flag,
/// because "the record does not carry the option" and "the option is advertised off" are different
/// facts and a client reading the advertisement can tell them apart.
pub fn reject_unsupported_selector(
    site: SelectorSite,
    selector: Option<&Selector>,
    caps: &[PrimitiveCapabilities],
) -> Result<(), BdpError> {
    if selector.is_none() {
        return Ok(());
    }
    // NO `_` ARM: a read added to the protocol must be classified here.
    let (advertised, field) = match site {
        SelectorSite::Get => (
            caps.iter().any(|c| matches!(c, PrimitiveCapabilities::Get(g) if g.selector)),
            "`GetCaps.selector`",
        ),
        SelectorSite::Resolve => (
            caps.iter().any(|c| matches!(c, PrimitiveCapabilities::Resolve(r) if r.selector)),
            "`ResolveCaps.selector`",
        ),
        SelectorSite::List => (
            caps.iter().any(|c| matches!(c, PrimitiveCapabilities::List(l) if l.selector)),
            "`ListCaps.selector`",
        ),
        SelectorSite::Revisions => (
            caps.iter().any(|c| matches!(c, PrimitiveCapabilities::Revisions(r) if r.selector)),
            "`RevisionsCaps.selector`",
        ),
        SelectorSite::Export => (
            caps.iter().any(|c| matches!(c, PrimitiveCapabilities::Export(e) if e.selector)),
            "`ExportCaps.selector`",
        ),
    };
    if advertised {
        return Ok(());
    }
    let op = match site {
        SelectorSite::Get => "show",
        SelectorSite::Resolve => "resolve",
        SelectorSite::List => "list",
        SelectorSite::Revisions => "revisions",
        SelectorSite::Export => "export",
    };
    Err(BdpError::InvalidParameter {
        param: "select".into(),
        detail: format!(
            "this scope advertises no selector on `{op}` ({field} is false), so it refuses one \
             rather than returning unprojected bodies as if `select` were absent — an advertised \
             capability governs behaviour (core.lumen:1654)"
        ),
    })
}

/// The labelling rule for `export`, in one place for every backend.
///
/// Returns `(filtered, projected)` for the stream's [`ExportBegin`]: `where` narrows the set,
/// `select` cuts down the records. A history export refuses both (400).
pub fn export_projection(
    filter: &Filter,
    selector: Option<&Selector>,
    revisions: bool,
) -> Result<(bool, bool), BdpError> {
    let filtered = !filter.0.is_empty();
    let projected = selector.is_some();
    if revisions && (filtered || projected) {
        return Err(BdpError::Unprocessable(
            "export: a history export (`--revisions`) refuses `where`/`select` — a narrowed \
             history cannot say which revisions it omitted. Export the history whole, or narrow \
             the current state."
                .into(),
        ));
    }
    Ok((filtered, projected))
}

#[derive(Clone, Debug)]
pub struct ExportBegin {
    /// Last position included in the snapshot, including call boundaries.
    pub change_ordinal: Option<u64>,
    pub cursor: Cursor,
    /// `where` narrowed the resource set; every record is still a whole resource.
    pub filtered: bool,
    /// `select` cut the records down; [`BdpScope::import`] refuses such a stream.
    pub projected: bool,
}

#[derive(Clone, Debug)]
pub struct ExportEnd {
    pub count: u64,
}

impl ExportRecord {
    /// The truncation check EVERY reader of an export stream owes, returning the terminator's
    /// declared count.
    ///
    /// `core.lumen`, on `ExportEnd`: "An export MUST end with the `ExportEnd` line. ANY reader of
    /// an export stream MUST refuse a file that does not end with `ExportEnd` (truncation
    /// detection) and MUST NOT treat it as whole."
    ///
    /// It lives on the type, beside the framing it checks, because the obligation is on ANY reader
    /// and a per-reader copy is a per-reader chance to diverge. `import` is a reader; so is
    /// anything else that is handed a stream of these. Call it BEFORE applying a record, never
    /// after — "MUST NOT treat it as whole" is not satisfied by a refusal that has already
    /// written half the stream.
    ///
    /// NOT PER DELIVERY. Per #432 (transport + import-resume), 2026-11-23: the obligation
    /// attaches to the COMPLETED import. Resume's prefix-accept hands a reader a prefix on
    /// purpose, so a resuming reader acks intermediate chunks WITHOUT a terminator and calls this
    /// once, against the delivery that consumed `ExportEnd`. Calling it per chunk would refuse
    /// exactly what resume is designed to accept.
    ///
    /// Three refusals, with three different standings:
    ///
    ///   * The stream was CUT before its terminator — the normative sentence above, and the one
    ///     the conformance suite demands of everyone. An empty stream is this case: no terminator
    ///     at all.
    ///   * The terminator's `count` disagrees with the records it closes over. The spec says the
    ///     count is there to make a truncated file detectable, but says so in DESCRIPTION, so this
    ///     is a reader being careful. It is being promoted to normative in #432, where it defends
    ///     the implicit record ordinal: two concatenated exports each end with a terminator and
    ///     give ambiguous stream positions, which is the blind spot the count covers.
    ///   * The stream carries a record AFTER the terminator. Refused here, demanded of nobody:
    ///     the normative sentence is read as being about truncation, which this is not.
    pub fn check_terminated(records: &[Self]) -> Result<u64, String> {
        let declared = match records.last() {
            Some(Self::End(e)) => e.count,
            None => {
                return Err("the stream is empty, so it cannot end with ExportEnd; an export that \
                            was cut before its terminator is never whole"
                    .into())
            }
            Some(last) => {
                return Err(format!(
                    "the stream does not end with ExportEnd — its last line is {}; without the \
                     terminator a truncated export is indistinguishable from a whole one",
                    Self::line_kind(last)
                ))
            }
        };
        let present = records.iter().filter(|r| matches!(r, Self::Record(_))).count() as u64;
        if declared != present {
            return Err(format!(
                "ExportEnd declares {declared} record(s) but the stream carries {present}"
            ));
        }
        if !matches!(records.first(), Some(Self::Begin(_))) {
            return Err("missing opening ExportBegin".into());
        }
        if records[1..records.len()-1].iter().any(|r| !matches!(r, Self::Record(_))) {
            return Err("unexpected framing inside export".into());
        }
        Ok(declared)
    }

    /// Does this stream carry HISTORY, so a reader must replay it in commit order rather than set
    /// current state?
    ///
    /// rc1 removed the caller's mode field: "a history file is replayed in commit order to rebuild
    /// the chain (history-restore), otherwise it sets current state." The mode is a property of the
    /// stream. But rc1 does not say MECHANICALLY how a reader decides, so this is an inference and
    /// is marked as one: a stream carrying more than one record for the same id is a history file,
    /// because current-state export emits each resource exactly once
    /// (core.lumen#export: "current state by default").
    ///
    /// The inference is conservative in the direction that matters. A false NEGATIVE (history read
    /// as current state) would collapse a chain to its last revision and silently lose history —
    /// unrecoverable. A false POSITIVE (current state read as history) makes a scope that cannot
    /// restore history refuse, which costs a caller an error message. So a single-revision-per-id
    /// stream is treated as current state and anything else as history, and a scope advertising
    /// `history_restore: false` declines the latter rather than guessing.
    pub fn implies_history_restore(records: &[Self]) -> bool {
        let mut seen: Vec<&str> = Vec::new();
        for r in records {
            if let Self::Record(res) = r {
                let id = res.id.id.0.as_ref();
                if seen.contains(&id) {
                    return true;
                }
                seen.push(id);
            }
        }
        false
    }

    /// The JSONL discriminator for one line, for use in a reader's fault detail.
    fn line_kind(&self) -> &'static str {
        match self {
            Self::Begin(_) => "export-begin",
            Self::Record(_) => "a resource record",
            Self::End(_) => "export-end",
        }
    }
}

// ---- push: the channel append, and the acknowledgement shape import now mirrors ----------------
//
// Modelled field-for-field from rc1 (`bdp-core-0.2.3-rc1` = 33dc2f2e), core.lumen#PushEvent /
// #PushAck / #PushResult, and nothing is invented here — these are the first types in this crate
// written from a frozen declaration rather than drafted ahead of one.
//
// WORTH KNOWING WHERE ELSE THIS SHAPE GOES: rc1 defines `ImportAck` as mirroring `PushAck`, and
// `ImportResult` as `PushResult` "with an added hard-reject arm" (`Conflicted`). So modelling push
// first is most of modelling import's new return type, and the two must not drift — if these three
// change, `import`'s do too.

/// One event offered to `push`. An `ordinal` present makes the append KEYED and therefore
/// idempotent: first-write-wins, and a re-push of that ordinal is a benign no-op reported
/// `Deduped`. Absent, the channel assigns the ordinal and reports `Accepted`.
#[derive(Clone, Debug)]
pub struct PushEvent {
    pub ordinal: Option<Ordinal>,
    /// The payload — the channel's own `pushSchema` type, which core does not interpret.
    pub body: RawJson,
}

/// What `push` returns. A SHORT `results` with `credit: 0` and a deferred tail is NORMAL FLOW, not
/// an error — that distinction is normative and it is the one a caller gets wrong: backpressure is
/// soft and temporal, while `LimitExceeded` (422) is the hard refusal of a request over a static
/// bound, fixed by shrinking it. Conflating them turns a retry into a failure or a failure into an
/// infinite retry.
#[derive(Clone, Debug)]
pub struct PushAck {
    /// The high-water ordinal durably appended by this call; the pusher re-offers from
    /// `acceptedThrough + 1`.
    pub accepted_through: Ordinal,
    /// Per offered event, in order.
    pub results: Vec<PushResult>,
    /// How many more events the channel will take right now; `0` means hold and retry.
    pub credit: u64,
    /// Seconds to wait before re-offering the deferred tail (maps to HTTP `Retry-After`).
    pub retry_after: Option<u64>,
}

/// The fate of one offered event. Three arms, and `import`'s mirror adds a fourth
/// (`Conflicted` — processed but not applied), which is the only difference between them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PushResult {
    Accepted { ordinal: Ordinal },
    /// Already present at this ordinal — an idempotent re-push, success rather than fault.
    Deduped { ordinal: Ordinal },
    /// Not accepted on this call (backpressure); re-offer after `retry_after`.
    Deferred,
}

// ---- import's rc1 acknowledgement ------------------------------------------------------------
//
// Modelled field-for-field from rc1 (`33dc2f2e`): core.lumen#ImportAck / #ImportResult /
// #ImportReport. Landed additively in `92c22db` and WIRED IN here.
//
// The change was sequenced deliberately, because `import`'s return and strategy types also appear
// in three files of the `bdp-conformance` crate. Updating them is therefore a cross-crate change
// that has to land together with those three files rather than leaving a shared build red.
//
// Four things moved together, because none of them is coherent without the others:
//   1. `BdpScope::import` returns `ImportAck` instead of a terminal report.
//   2. `ImportStrategy` became rc1's RECORD `{dedup?, allowStale?, dryRun?, idRoot?}`. The old
//      enum's `SetCurrent`/`HistoryRestore` is not a field in rc1 at all.
//   3. The opaque `ImportReport(RawJson)` is gone; `ImportReport` is now rc1's tally record and
//      rides as the ack's `tallies`.
//   4. `POST /-/import` is routed at last — the final declared primitive with a working
//      implementation that was still answering 501.

/// The fate of one offered export record, by its position in the stream.
///
/// Mirrors [`PushResult`] with ONE added arm, and the arm is the whole difference: `Conflicted` is a
/// hard per-record reject that still COUNTS AS PROCESSED. Keep these two enums in step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportResult {
    Accepted { ordinal: Ordinal },
    /// A benign no-op — and rc1 is emphatic that this arm covers TWO mechanisms that must not be
    /// conflated: a resume re-offer at an ordinal ≤ `accepted_through` (protocol-level, keyed on
    /// stream position, independent of content), or a content `dedup` skip (a merge strategy, keyed
    /// on the resource already being present). "They coincide only by accident."
    Deduped { ordinal: Ordinal },
    /// Not processed on this call (backpressure); re-offer the tail from `accepted_through + 1`.
    Deferred,
    /// PROCESSED but not applied. It counts toward `accepted_through`, so resume SKIPS it and never
    /// re-offers it — which is what makes a dropped-and-resumed import converge to the same
    /// per-record fates as one uninterrupted call.
    /// Carries the SAME four members as [`ImportConflict`], and main `#459` ties the two
    /// normatively rather than syntactically: Lumen union arms have no type-ref form, so the spec
    /// inlines the fields here and binds them with a normative line instead.
    ///
    /// Reused as one Rust type would be the obvious dedup, and it is deliberately NOT done: the
    /// spec's two shapes are tied by prose, and an implementation that collapses them cannot
    /// notice if the prose tie is ever broken. Two structs that must agree is the honest mirror of
    /// a spec whose coupling is prose — and the id-keyed `conflicts` list was exactly that
    /// coupling drifting once already.
    Conflicted {
        ordinal: Ordinal,
        /// Context, when the record parsed far enough to carry an id.
        id: Option<ResourceId>,
        /// Context: the record's revision, for a revision conflict.
        revision: Option<Rev>,
        reason: String,
    },
}

/// The import tally — rc1's `ImportReport`, now under its own name. It replaced an opaque
/// `ImportReport(RawJson)`, which rc1 demotes to one FIELD of [`ImportAck`]: "the old terminal
/// whole-batch report folds here."
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportReport {
    pub imported: u64,
    /// Skipped as already present — content `dedup`.
    pub skipped: u64,
    pub conflicts: Vec<ImportConflict>,
}

/// One rejected record in [`ImportReport`], KEYED ON ITS STREAM POSITION.
///
/// The key was ruled (2026-11-26): the `ordinal`, with `id`/`revision` carried as CONTEXT. The
/// grounds are visible in the surrounding types rather than being a preference — `accepted_through`
/// is an ordinal, resume re-offers from `accepted_through + 1`, and [`ImportResult::Conflicted`]
/// already keys on `ordinal`. So the ordinal is the coordinate the whole import protocol already
/// speaks in, and this list was the one place that spoke a different one.
///
/// An id cannot serve as the key, which is the substantive half: it may be ABSENT (a record
/// malformed before an id could be read) and it may REPEAT (several records in one stream touching
/// the same resource), while the ordinal is unique per offered record by construction. Keying on id
/// would have made a conflict list that cannot represent two failures at one id, and silently
/// collapses them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportConflict {
    /// The key: this record's position in the offered stream.
    pub ordinal: Ordinal,
    /// Context, when the record got far enough to name one.
    pub id: Option<ResourceId>,
    /// Context: the revision the record carried, for a history restore.
    pub revision: Option<Rev>,
    pub reason: String,
}

impl ImportConflict {
    /// A live record whose id is retired: `import` never revives, so the record is rejected and
    /// the load goes on (core.lumen#import). Returns its result and its tally entry.
    pub fn retired(ordinal: Ordinal, id: ResourceId) -> (ImportResult, ImportConflict) {
        let reason = "the id is retired, and import does not revive a deleted resource".to_string();
        (
            ImportResult::Conflicted { ordinal: ordinal.clone(), id: Some(id.clone()), revision: None, reason: reason.clone() },
            ImportConflict { ordinal, id: Some(id), revision: None, reason },
        )
    }
}

/// What rc1's `import` returns: the push-style acknowledgement for a resumable, backpressured bulk
/// load.
///
/// THE FIELD THAT IS EASIEST TO GET WRONG is `accepted_through`: it is the high-water ordinal
/// PROCESSED — applied OR rejected — and NOT the last success. Reading it as "last written" makes a
/// resuming importer re-offer a record the scope has already rejected, which the scope then reports
/// `Deduped`, so the bug is silent and the two readings differ only in the presence of a conflict.
#[derive(Clone, Debug)]
pub struct ImportAck {
    pub accepted_through: Ordinal,
    /// How many more records the scope will take right now; `0` means hold and retry. Soft and
    /// temporal — NOT [`BdpError::LimitExceeded`], which is the hard 422 over a static bound.
    pub credit: u64,
    /// Seconds before re-offering the deferred tail (maps to HTTP `Retry-After`).
    pub retry_after: Option<u64>,
    /// Per offered record, in stream order.
    pub results: Vec<ImportResult>,
    /// `true` on the call that consumed `ExportEnd` — the import is whole. A one-shot (non-resumable)
    /// import returns a single ack already complete, and `dry_run` is inherently one-shot since
    /// nothing durable is written for a resume to build on.
    pub complete: bool,
    /// Authoritative on the final (`complete`) ack.
    pub tallies: ImportReport,
}

/// How `import` merges — rc1's `ImportStrategy`, field-for-field.
///
/// THE MODE IS NOT A FIELD, and that is the change from the enum this replaced. The old
/// `{SetCurrent, HistoryRestore}` let the CALLER choose whether to rebuild a revision chain. rc1
/// has no such field: "a history file is replayed in commit order to rebuild the chain
/// (history-restore), otherwise it sets current state" — the mode is a property of the STREAM, not
/// a request parameter. A caller cannot ask for history-restore of a stream that carries no
/// history, and asking for set-current over a history file would be asking the scope to discard
/// data it was handed. Both were representable before.
///
/// See [`ExportRecord::implies_history_restore`] for how a reader draws that conclusion, and what
/// the spec does and does not say about it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportStrategy {
    /// Skip a record already present instead of faulting (idempotent re-import). This is CONTENT
    /// dedup, keyed on resource presence — not the protocol-level resume dedup keyed on stream
    /// ordinal. Both surface as [`ImportResult::Deduped`] and rc1 forbids conflating them.
    pub dedup: bool,
    /// Admit a record whose revision is behind the store's current one.
    pub allow_stale: bool,
    /// Validate and report, write nothing. Inherently ONE-SHOT: nothing durable is written, so
    /// nothing can be resumed, and the ack comes back already `complete`.
    pub dry_run: bool,
    /// Remap incoming ids under this id-root prefix.
    pub id_root: Option<String>,
}

// =============================================================================
// §8  Capabilities — supported ops + limits. These records are drafted and iterated here, then
//     folded into the spec once settled. First cut, pending spec.
// =============================================================================

// ---- scope-wide traits: the `ScopeCapabilities` record (core.lumen#ScopeCapabilities) ----------
//
// The spec's capabilities document has TWO LEVELS: a scope-wide RECORD and per-primitive records
// (`GetCaps`, `ListCaps`, …). This surface used to flatten both into one `Vec<PrimitiveCapabilities>`,
// which is why `Unversioned` sat in that list as a bare presence marker — a scope-wide TRAIT misfiled
// among per-primitive capabilities, and the source of a polarity confusion that cost real time: a
// trait that should be a stated field became a marker, and markers have only one axis.
//
// So the levels are separated here to match. Required fields for guarantee TIERS, optional markers
// for FEATURES — the spec's own discrimination, and the reason an id model is a field rather than a
// capability in either polarity.

/// Whether the scope mints revisions, scope-wide. Stated outright; there is no implicit default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RevisionModel {
    /// Mints revisions: write refs are pinned, pinned-revision (time-travel) `get` resolves, and the
    /// changefeed carries revisions.
    Versioned,
    /// Mints none: `rev` is absent everywhere, write refs relax to unpinned, and every
    /// revision-dependent behaviour relaxes scope-wide.
    Unversioned,
}

/// Whether an id retired by `delete` is permanently spent, scope-wide. Stated outright; no default.
///
/// `Permanent` ⇒ a retired id is never reused: an unpinned inbound reference resolves to the
/// tombstone and faults `Erased` (410), and `create` at that id faults `IdentityTaken`.
/// `Reusable` ⇒ a retired id MAY be minted again: `get` of it faults `NotFound` (404), a later
/// `create` succeeds, and an unpinned inbound reference MAY therefore resolve to an UNRELATED
/// resource — so a client needing a reference to survive a delete MUST pin a revision.
///
/// `Permanent` is NOT a floor every provider can hold. A scope projecting an existing system whose
/// id allocation it does not control is expected to state `Reusable` rather than claim a guarantee
/// it cannot keep: stating `Reusable` is conformant, claiming `Permanent` and reusing an id is not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdModel {
    Permanent,
    Reusable,
}

/// A scope's scope-wide traits — neither per-primitive nor pack-specific.
#[derive(Clone, Debug)]
pub struct ScopeCapabilities {
    /// Which persistence classes the scope can honor. `Intrinsic` is universal and never appears.
    pub storage_classes: Vec<StorageClass>,
    pub revision_model: RevisionModel,
    pub id_model: IdModel,
    /// `Some` iff the scope supports alias resources and the scope-root overlay.
    pub aliases: Option<AliasCaps>,
    /// True iff the scope accepts the OPTIONAL body-form spill for an over-budget read or write
    /// guard; false ⇒ an over-budget request is refused `RequestTooLarge`.
    pub body_form_spill: bool,
}

impl ScopeCapabilities {
    /// Does the scope retain any record of a retirement — the condition under which a `delete` can
    /// tell "never existed" from "already retired", and so under which the never-existed `404` is
    /// reachable at all?
    ///
    /// RULED (bdp#416, merged `c511f88c`): the key is `Permanent` ALONE. `delete`'s normative text
    /// now reads "a `permanent` scope retains a record of every retirement (the retired-id
    /// accounting) and MUST fault `404` for an id that never existed"; the `versioned` disjunct is
    /// gone from it, because `versioned` + `reusable` is FORBIDDEN — such a scope would keep a
    /// tombstone revision and then re-admit the id, so `revisions` at that id would answer with the
    /// history of two unrelated resources, contradicting its own definition. So `versioned` ⇒
    /// `permanent`, and the retirement record is always the id accounting.
    ///
    /// This was written as `versioned || permanent` while that pair's legality was an OPEN ruling,
    /// deliberately, because the disjunction is correct under EITHER answer. The ruling makes it
    /// correct-but-REDUNDANT, so retiring the disjunct is a simplification and not a behaviour
    /// change: on each of the three legal cells the two expressions agree —
    ///
    /// ```text
    ///                   versioned || permanent     permanent
    ///   V + P                  true                 true
    ///   U + P                  true                 true
    ///   U + R                  false                false
    ///   V + R                  FORBIDDEN — not a scope either expression may be asked about
    /// ```
    ///
    /// The disjunct only ever differed on the cell that no longer exists.
    ///
    /// STILL UNTESTED, and not fixed by this: no subject in this workspace exercises `U + P`, where
    /// the id accounting is the ONLY retirement record. The three backends sit on the DIAGONAL
    /// (`V+P`, `V+P`, `U+R`), so a green suite cannot tell this key from a mechanism that consults
    /// the revision log — which is exactly how `bdp-inmem` and `bdp-postgres` answer the `404`
    /// today (no `head` row ⇒ `NotFound`, and `head` is the last revision). That technique does not
    /// generalise into `U + P` at all. See `bdp-conformance/tests/conformance.rs`.
    pub fn retains_retirement_record(&self) -> bool {
        self.id_model == IdModel::Permanent
    }
}

#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum PrimitiveCapabilities {
    Get(GetCaps),
    Resolve(ResolveCaps),
    List(ListCaps),
    Changes(ChangesCaps),
    Pull(PullCaps),
    Export(ExportCaps),
    Create(CreateCaps),
    Put(PutCaps),
    Patch(PatchCaps),
    Delete(DeleteCaps),
    Apply(ApplyCaps),
    Import(ImportCaps),
    Evaluate(EvaluateCaps),
    Call(CallCaps),
    /// Presence advertises that prior revisions are addressable. See [`RevisionsCaps`].
    Revisions(RevisionsCaps),
    /// See [`PushCaps`].
    Push(PushCaps),
}

#[derive(Clone, Debug, Default)]
pub struct GetCaps { pub selector: bool }

#[derive(Clone, Debug, Default)]
pub struct ResolveCaps { pub selector: bool, pub max_batch: Option<u32> }

#[derive(Clone, Debug, Default)]
pub struct ListCaps {
    pub conditions: Vec<ConditionKind>,
    pub selector: bool,
    pub sort: bool,
    pub max_limit: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConditionKind { Compare, Matches, Has, Missing, Contains, ContainsAny, Excludes, IsType, Not }

#[derive(Clone, Debug, Default)]
pub struct ChangesCaps { pub sse: bool, pub jsonl: bool, pub filter: bool, pub selector: bool }

#[derive(Clone, Debug, Default)]
pub struct PullCaps { pub sse: bool, pub jsonl: bool, pub filter: bool, pub selector: bool }

#[derive(Clone, Debug, Default)]
pub struct ExportCaps {
    pub revisions: bool,
    /// Whether this scope honors `select` on `export`.
    ///
    /// Added by #461 (ruling (a), 2026-11-27). Until it existed, `ExportCaps` was
    /// `{ revisions }` alone, so a scope could not SAY whether it projected — and a scope that
    /// did not had to refuse while claiming an advertised absence it had no field to advertise.
    /// The three sibling records (`GetCaps`, `ResolveCaps`, `ListCaps`) each carry their own
    /// selector flag and can differ, which is what established that selector support is per-op
    /// rather than scope-wide; `export` was the one read that could not express it.
    ///
    /// Distinct from the Filter vocabulary, which IS scope-wide and advertised once via
    /// `ListCaps.conditions` — the spec grounds the write guard's grammar in `list`'s by name, so
    /// `conditions` was deliberately NOT added here.
    pub selector: bool,
}

#[derive(Clone, Debug, Default)]
pub struct CreateCaps {
    pub server_allocates_id: bool,
    pub client_proposed_id: bool,
    /// Whether `create` honors an `Idempotency-Key` header — a replay within a scope-defined
    /// window returns the ORIGINAL created ref, never a second resource and never `identity-taken`.
    ///
    /// gastownhall/bdp#470 C3 (ruled 2026-11-28, core.lumen:1085). ADVERTISED FALSE by every
    /// scope here, which the ruling permits outright: *"A scope that does not advertise it
    /// MAY ignore the header (best-effort)."* So the field exists to make the advertisement
    /// truthful rather than absent, and ignoring the header is a conformant answer today.
    ///
    /// WHAT HONORING IT WOULD TAKE, recorded so the `false` is a decision and not an oversight:
    /// `BdpScope::create` has no parameter to carry the key, so a scope here could not see it even
    /// if it wanted to honor it.
    ///
    /// THE CARRIER IS SPECIFIED, correcting an earlier note here that called it an open design
    /// question for the trait surface. `command create`
    /// gained `idempotencyKey?: IdempotencyKey` as its last parameter (`IdempotencyKey is string`),
    /// lowered from the `Idempotency-Key` header by its own openapi annotation, and the replay
    /// WINDOW is explicitly scope-defined, so it needs no spec surface at all. The trait change is
    /// therefore MECHANICAL — thread `Option<IdempotencyKey>` onto `create` and key per-scope
    /// replay state on it — not a question about what shape the carrier should take.
    ///
    /// So what is open is only WHETHER TO BUILD the honoring for rc3. The
    /// spec side is complete either way; this `false` is the truthful advertisement until it is
    /// built, not a placeholder for an undecided design. (#470 is OPEN as this is written, so the
    /// carrier is specified in a PR rather than on main.)
    ///
    /// Idempotent create at a KNOWN id already needs no key: it is `put` under `If-None-Match: *`.
    pub idempotency_key: bool,
}

/// 0.2.3 guards advertised per write op. `if_match` = `ifRevision`; `if_none_match` = `ifAbsent`
/// (put only); `precondition` = the `Filter` state guard. `envelope_spill` advertises the OPTIONAL
/// body-form for an over-budget guard — absent ⇒ the scope faults `RequestTooLarge` instead.
#[derive(Clone, Debug, Default)]
pub struct PutCaps {
    pub if_match: bool,
    pub if_none_match: bool,
    pub precondition: bool,
    pub revive: bool,
}

#[derive(Clone, Debug, Default)]
pub struct PatchCaps { pub if_match: bool, pub precondition: bool }

#[derive(Clone, Debug, Default)]
pub struct DeleteCaps { pub if_match: bool, pub precondition: bool }

#[derive(Clone, Debug, Default)]
pub struct ApplyCaps { pub max_writes: Option<u32>, pub acyclicity: bool }

#[derive(Clone, Debug, Default)]
pub struct ImportCaps {
    pub history_restore: bool,
    /// The admission window — how many export records the scope takes before backpressure.
    ///
    /// ITS PRESENCE IS THE ADVERTISEMENT, which is the whole of the resumable/one-shot distinction
    /// (rc1 `ImportCaps`): `Some(n)` advertises resumable, backpressured import and therefore that
    /// the caller may re-offer from `accepted_through + 1`; `None` means one-shot only — a single
    /// already-`complete` [`ImportAck`], no resume. Mirrors [`PushCaps::window`].
    ///
    /// This field was MISSING, and its absence is what let every scope here look one-shot by
    /// accident rather than by declaration. A one-shot import is a sanctioned relaxation, but only
    /// a scope that can SAY so is relying on it.
    pub window: Option<u32>,
}

/// Advertised for `revisions`, on a `versioned` scope only. `selector` — whether a `select`
/// projection is honoured on `revisions` — is REQUIRED (`core.lumen#RevisionsCaps`, main
/// `a4b7871b`; rc1's empty `{ }` gained the field). bdp-rs honours no selector on `revisions`, so
/// every scope here advertises `selector: false`, and a selector is refused on the advertised-false
/// guard rather than for want of a field to advertise it with.
///
/// Normative, and a constraint on the advertiser rather than on the reader: `revisions` is "offered
/// only by a `versioned` scope." An `unversioned` scope has no revision identity to enumerate, so
/// advertising this there would promise a history that cannot exist. Nothing in this crate can
/// enforce the pairing — it spans a per-primitive capability and a scope-wide trait — so it is
/// recorded here for whoever advertises.
#[derive(Clone, Debug, Default)]
pub struct RevisionsCaps {
    pub selector: bool,
}

/// Advertised for `push`. Both bounds are optional and mean "uncapped" when absent.
#[derive(Clone, Debug, Default)]
pub struct PushCaps {
    /// Maximum events in one batch, when capped. Exceeding it is the HARD refusal
    /// ([`BdpError::LimitExceeded`], 422), fixed by shrinking the request — not backpressure.
    pub max_batch: Option<u32>,
    /// The admission window: how many events the channel takes before backpressure. Exceeding it
    /// is the SOFT, temporal path — a [`PushAck`] with `credit: 0` and a deferred tail.
    pub window: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct EvaluateCaps {
    pub bdp_ast: bool,
    pub bdp_text: bool,
    pub lumen_ast: bool,
    pub lumen_text: bool,
    pub stg_specific: bool,
}

#[derive(Clone, Debug, Default)]
pub struct CallCaps {}

/// One operation a scope offers to `call`, as a core.lumen#Operation member bead states it.
///
/// Added for the v0 bridge's reflection (2026-12-06, gastownhall/bdp#687), shaped after the
/// reflection design in gastownhall/bdp#653: an Operation `is PackageMember`, so its identity is
/// `packageAuthority` (the defining body, an `Authority` — a `ResourceRef`, here always the
/// `"uri"` arm, i.e. [`Scope::Web`]) plus `memberName` (its hierarchical name within that body).
/// Return schemas are optional. Effect markers are three-valued. `None` means unknown.
///
/// Identity is NOT the call address: a member is called at its `/sys/packages/<binding>/<name>`
/// address (e.g. `/sys/packages/asbuilt/getIssue` for `memberName` `getIssue`; gastownhall/bdp#727).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OperationDecl {
    /// core.lumen#PackageMember `packageAuthority`; `None` = relative / in-document.
    pub package_authority: Option<ResourceId>,
    /// core.lumen#PackageMember `memberName` (a PathString).
    pub member_name: String,
    /// core.lumen#PackageMember `about`: what the operation does, for a reader.
    pub about: Option<String>,
    pub parameters: Vec<ParameterDecl>,
    pub success: Option<RawJson>,
    pub response_format: Option<Vec<String>>,
    pub limits_for: Option<String>,
    pub limits: Option<RawJson>,
    pub pure: Option<bool>,
    pub safe: Option<bool>,
    pub idempotent: Option<bool>,
    pub atomic: Option<bool>,
    /// The operation BEAD's `metadata` (core.lumen#PackageMember: "a scope serves ... every one of
    /// those bags VERBATIM"). Where bdp-cli §6.1 puts an operation's own `extern.cli` hints.
    pub metadata: Option<RawJson>,
    /// Where the member is called, and the id its bead carries. `None` = the reserved local
    /// binding, `sys/packages/-/<memberName>` (stdlib `[reflect-addressing]`).
    pub address: Option<String>,
}

impl OperationDecl {
    /// The call address: [`OperationDecl::address`], else the local binding's.
    pub fn call_address(&self) -> String {
        self.address.clone().unwrap_or_else(|| format!("sys/packages/-/{}", self.member_name))
    }
}

/// One type a scope declares, as a core.lumen#BeadType member bead states it — for `reflect`'s
/// `memberType: "type"`. `body_schema` is the BeadSchema WIRE form, raw like [`ParameterDecl::ty`].
#[derive(Clone, Debug, PartialEq)]
pub struct TypeDecl {
    pub package_authority: Option<ResourceId>,
    /// The type path a `ref<T>` resolves through, e.g. `issue/Issue`.
    pub member_name: String,
    pub about: Option<String>,
    /// core.lumen#BeadType `refines`, a TypeRef in wire form; `None` = a root type.
    pub refines: Option<RawJson>,
    pub is_abstract: Option<bool>,
    pub body_schema: RawJson,
    /// The type bead's `metadata` (bdp-cli §6.1's `CliTypeHints` ride here).
    pub metadata: Option<RawJson>,
    /// As [`OperationDecl::address`].
    pub address: Option<String>,
}

/// core.lumen#ParameterDeclaration. `ty` is the BeadSchema WIRE form (internally tagged by `kind`),
/// kept as raw JSON so this crate does not grow a BeadSchema model ahead of the types pass.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParameterDecl {
    pub name: String,
    pub ty: RawJson,
    /// `None` = not stated (the spec's `required?`).
    pub required: Option<bool>,
    /// What the parameter means, for a reader.
    pub about: Option<String>,
    /// The parameter's own `metadata`, served verbatim (bdp-cli §6.1's `CliParameterHints`).
    pub metadata: Option<RawJson>,
}

/// `aliases` resolution — AN OVERLAY ON ID RESOLUTION, NOT AN OPERATION.
///
/// This doc used to read "Presence ⇒ the scope implements `resolve_alias`", which rc1 makes wrong
/// in both halves. core.lumen#Alias: an `Alias` is an ORDINARY BEAD at `sys/aliases/{name}`,
/// "managed entirely through the existing primitives — `put` binds or repoints it, `delete` removes
/// it, `get` reads it", and the overlay is "resolution, not an operation … The primitives are
/// unchanged; only id resolution carries the extra hop." So presence ⇒ a bare scope-root id naming
/// an Alias resolves THROUGH it inside `get`/`put`/`patch`/`delete`. There is no method to
/// implement, which is why `resolve_alias` is gone (2026-11-24: resolve "was no longer
/// needed once we added the sys/aliases prefix to work with an alias explicitly rather than just
/// having it autoresolve").
///
/// `indexed` advertises a name-index backing (pg/dolt) vs an index-or-scan (fs), which is still
/// meaningful: it tells a caller whether the REVERSE lookup — `list` over `sys/aliases` filtered on
/// `target` — is cheap. (The marker may grow without breaking advertisers.)
#[derive(Clone, Debug, Default)]
pub struct AliasCaps { pub indexed: bool }


// =============================================================================
// §9  Errors
// =============================================================================

#[derive(Clone, Debug)]
pub enum BdpError {
    /// No such id — never used. Wire: 404.
    NotFound(ResourceId),
    /// The id EXISTS but is retired (a tombstone). 0.2.3: an unpinned read or `update` of a
    /// tombstone faults here, DISTINCT from `NotFound` — history stays readable, so a PINNED read of
    /// a pre-delete revision still succeeds. Wire: 410 `Gone`.
    ///
    /// Only a scope whose [`ScopeCapabilities::id_model`] is [`IdModel::Permanent`] ever raises this
    /// for a deleted resource; a [`IdModel::Reusable`] scope frees the id and answers `NotFound`
    /// instead. [`ScopeCapabilities::retains_retirement_record`] is the one-call form.
    ///
    /// THIS USED TO CITE A `PrimitiveCapabilities::Tombstones` VARIANT THAT DOES NOT EXIST — a
    /// rustdoc link resolving to nothing, on the sentence that decides 410-versus-404. bdp#416
    /// replaced that per-primitive capability with id permanence alone (applied here in `1bc1ab2`)
    /// and the prose was left pointing at the retired name. It was found by trying to gate
    /// conformance cases on it and finding nothing there.
    ///
    /// Worth recording how it survived: `cargo build` does not check intra-doc links, so this was
    /// invisible to every build and test run. `cargo doc` warns on it by default
    /// (`rustdoc::broken_intra_doc_links`) and nobody was running `cargo doc`. The information
    /// existed; the tool that could see it was not in the loop.
    Erased { id: ResourceId, at: Rev },
    /// The name is already claimed. 0.2.3 unifies THREE cases under one code so a client has one
    /// id-taken handler: a `create` fail-if-exists collision; a `create`/`put` over an id that was
    /// used and RETIRED (deletion is terminal — no resurrection); and, when `aliases` is advertised,
    /// a name held by a live alias. An EXISTENCE conflict, NOT a declared Types constraint, so it
    /// carries its own code, never `constraint-violation` (spec §71). Distinct from
    /// `RevisionMismatch` (optimistic concurrency) and a declared uniqueness constraint.
    /// Wire: 409 `identity-taken`.
    IdentityTaken(ResourceId),
    /// A stale `ifRevision` / `If-Match`: optimistic-concurrency failure, no change made.
    /// Wire: 412 `revision-mismatch`.
    RevisionMismatch { id: ResourceId, expected: Rev, found: Option<Rev> },
    /// The `precondition` STATE guard did not hold against the current resource — no change made.
    /// Wire: 412 `precondition-failed`.
    PreconditionFailed { id: ResourceId, detail: String },
    /// A guard too large for the URL budget, on a scope that does not advertise the optional
    /// envelope-spill body form. Wire: `request-too-large`.
    RequestTooLarge { capability: String, detail: String },
    Conflict(ConstraintViolation),
    /// A parameter whose VALUE is outside the vocabulary the spec defines for it — 400
    /// `invalid-parameter`, distinct from `Unprocessable`'s 400 `malformed-request` (a bad body).
    ///
    /// Added so a BACKEND can raise it. It was previously reachable only from the HTTP layer's
    /// `bad_param`, which meant a trait-level caller — the conformance grid, an embedder — could
    /// not be told that a parameter value was invalid, only that something was unprocessable.
    /// The `FieldPath` adjudication needs exactly this distinction (2026-11-27).
    InvalidParameter { param: String, detail: String },
    Unprocessable(String),
    /// The op IS advertised, and this request is past a NUMERIC bound it advertises — a rejection
    /// the client fixes by SHRINKING the request (a batch past `max_batch`, a page past
    /// `max_limit`, a resume point outside an advertised `window`). Distinct from
    /// `not_implemented` (absent — the op isn't advertised), `Unprocessable` (malformed, not
    /// over-bound) and `InvalidParameter` (in vocabulary, but not a bound shrinking clears).
    /// Wire = HTTP 422, problem code `limit-exceeded`. `capability`/`limit` name the bound, e.g.
    /// "push"/"maxBatch".
    ///
    /// THE EXAMPLE LIST USED TO READ "a `List` condition kind not advertised, a selector when
    /// `selector:false`" AND THOSE ARE NO LONGER THIS VARIANT. TWO commits did it, which is worth
    /// separating because citing one for both halves is wrong and I did exactly that first:
    /// **ea2495c6** (2026-11-26 13:19 -0800) wrote D.8's 422 MEMBERSHIP TEST — a fault belongs at
    /// 422 iff SHRINKING the request fixes it — which is what evicts this family; **ae703386**
    /// (2026-11-27 10:08 -0800) then chose between the two remaining codes, 405 for an un-offered
    /// PRIMITIVE and 400 `invalid-parameter` for an advertised-false OPTION on an offered one.
    /// `ae703386` mentions 422 zero times.
    ///
    /// BOTH CHANGES ARRIVED THROUGH **PR #460**. Cite the sha, the PR and the normative line — all
    /// three checkable by anyone — rather than a commit's author field, which is not reliable
    /// provenance for who decided what.
    ///
    /// Together they settle the register on the FIXABILITY axis: an advertised-false or
    /// out-of-vocabulary
    /// OPTION on an offered primitive is `400 invalid-parameter`, because no smaller request
    /// succeeds — the caller omits the option. An earlier analysis (approved
    /// 2026-11-14) argued the opposite on the word "adjust" and is superseded for that family;
    /// its membership test was the one word this turned on.
    ///
    /// NOTHING IN THIS WORKSPACE EMITS THIS VARIANT AS OF 2026-11-27, and the claim rests on an
    /// ENUMERATION rather than a pattern, because two patterns failed first. Every caps
    /// construction carrying a NUMERIC field was listed and read: four `ResolveCaps` with
    /// `max_batch: None`, three `ImportCaps` with `window: None`, four `ListCaps` with
    /// `max_limit: None`, and `PushCaps` constructed nowhere but wire deserialisation plus one
    /// `::default()` — no backend advertises `push` at all. So no request quantity can be compared
    /// against a cap.
    ///
    /// SCOPED TO NUMERIC FIELDS, which is narrower than "every caps construction" — the phrasing
    /// I first used. `ExportCaps`, `ChangesCaps`, `PullCaps` and `RevisionsCaps` were NOT in that
    /// enumeration, and leaving `ChangesCaps` out of it is how I came to assert that nothing
    /// advertises a changefeed selector when `ChangesCaps.selector` exists and is advertised
    /// `false` by all three backends. None of them carries a numeric field, so the claim above is
    /// unaffected — but the enumeration's POPULATION is part of the claim and belongs in it.
    ///
    /// THE TWO FAILED INSTRUMENTS, recorded because each returned empty and read as proof:
    /// an adjacency regex (`max_batch` next to a comparison operator) cannot see a cap bound to a
    /// local first, as in `events.len() as u64 > mb`; and `\s` IS TOOL-SPLIT — `grep -E 'a\sb'`
    /// matches here, while `git grep -E 'ResolveCaps\s*\{'` matches 0 files where `-F` matches 6
    /// and `git grep -P` matches. `git grep` carries its own engine. The hazard is therefore the
    /// ORDINARY workflow: validate a pattern interactively in `grep -E`, wire it into a repo-wide
    /// `git grep -E`, and it returns silently empty at the step after you believe you validated
    /// it. In `git grep` use `-P`, `[[:space:]]`, or a fixed string.
    ///
    /// A note worth keeping: an early write-up of the second failure claimed "POSIX ERE has no
    /// `\s`", which is false and would have pointed a reader at the wrong tool. Enumerate
    /// declarations and read them.
    ///
    /// The variant, its wire mapping and the client's inverse map are kept because the obligation
    /// is real as soon as a scope advertises a numeric cap — but it is advertise-side only today.
    LimitExceeded { capability: String, limit: String, detail: String },
    CursorExpired(Cursor),
    Backend(String),
    /// A fault raised by a service this scope FRONTS, passed through rather than re-raised as one
    /// of the variants above. Added for the v0 bridge (`bdp-v0`, gastownhall/bdp#672): a `bd
    /// serve` error is not a BDP error, so it surfaces as the Core `code` chosen for its status
    /// (at `status`, the HTTP status of the BDP fault, which may differ from the upstream one),
    /// with `extensions` — a JSON OBJECT of RFC 9457 extension members — merged into the Problem.
    /// The v0 bridge sends `{"v0": <the upstream problem verbatim>}`. An object rather than one
    /// named member so a client can rebuild this variant from a received Problem, whose extension
    /// names it only learns at run time and of which there may be several.
    ///
    /// `code` is `&'static str` so it can only be a literal some table chose. Which literals may
    /// appear is guarded in `bdp-protocol`'s fault census, against the producer's own table.
    Upstream {
        status: u16,
        code: &'static str,
        title: String,
        detail: Option<String>,
        extensions: RawJson,
    },
}

#[derive(Clone, Debug)]
pub enum ConstraintViolation {
    Uniqueness { fromprop: String, to: ResourceId },
    Cycle { family: String, from: ResourceId, to: ResourceId },
    Cardinality { fromprop: String, detail: String },
    /// A value inside the write that the scope cannot keep exactly.
    Fidelity { property: String, detail: String },
}

/// Refuse a number that would not read back unchanged (bdp#793). Numbers are carried as `i64`,
/// `u64` or `f64`, so anything outside those would be silently rounded.
pub fn reject_inexact_numbers(property: &str, json: &[u8]) -> Result<(), BdpError> {
    reject_inexact_numbers_with(property, json, |_| true)
}

/// Apply an additional representation check to every number that passes
/// storage admission. The caller must validate JSON syntax separately.
pub fn reject_inexact_numbers_with(
    property: &str,
    json: &[u8],
    accepts: fn(&str) -> bool,
) -> Result<(), BdpError> {
    let mut i = 0;
    while i < json.len() {
        match json[i] {
            // Skip strings whole: digits inside one are text.
            b'"' => {
                i += 1;
                while i < json.len() && json[i] != b'"' {
                    i += if json[i] == b'\\' { 2 } else { 1 };
                }
                i += 1;
            }
            b'-' | b'0'..=b'9' => {
                let start = i;
                while i < json.len() && matches!(json[i], b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E') {
                    i += 1;
                }
                let number = String::from_utf8_lossy(&json[start..i]);
                if !is_exact_number(&number) || !accepts(&number) {
                    return Err(BdpError::Conflict(ConstraintViolation::Fidelity {
                        property: property.into(),
                        detail: format!("this scope cannot store the number {number} exactly"),
                    }));
                }
            }
            _ => i += 1,
        }
    }
    Ok(())
}

fn is_exact_number(literal: &str) -> bool {
    if !literal.contains(['.', 'e', 'E']) {
        return literal.parse::<i64>().is_ok() || literal.parse::<u64>().is_ok();
    }
    match literal.parse::<f64>() {
        // `{:e}` uses the storage spelling. A wire serializer may break ties differently.
        Ok(f) if f.is_finite() => decimal(literal) == decimal(&format!("{f:e}")),
        _ => false,
    }
}

/// An already validated JSON number literal as (negative, significant digits, power of ten), so that two spellings of one
/// value compare equal.
pub fn decimal(literal: &str) -> Option<(bool, String, i64)> {
    let (negative, rest) = match literal.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, literal),
    };
    let (mantissa, exponent) = match rest.split_once(['e', 'E']) {
        Some((m, e)) => (m, e.parse::<i64>().ok()?),
        None => (rest, 0),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let all = format!("{int}{frac}");
    let all = all.trim_start_matches('0');
    let digits = all.trim_end_matches('0');
    if digits.is_empty() {
        return Some((false, String::new(), 0));
    }
    let power = exponent.checked_sub(frac.len() as i64)?.checked_add((all.len() - digits.len()) as i64)?;
    Some((negative, digits.to_string(), power))
}

// =============================================================================
// §10  BdpScope — the one trait. `get` required; every other primitive defaults to
//      not-implemented. `self` IS an opened scope. Methods return `BdpResult<T>` directly.
// =============================================================================

pub trait BdpScope: Send + Sync {
    /// Stable scope URI when continuity can be established across base URLs.
    fn discovery_identity(&self) -> Option<String> { None }

    /// Experimental external effects. Authenticate every attempt, including
    /// replays, and persist the logical request fingerprint before dispatch.
    fn external_core_writer(&self) -> bool { false }
    /// Opt an installed operation into durable external reservation independently of Core.
    fn reserve_externally(&self, _operation: &str) -> bool { false }
    async fn reserve_external(&self, _key:&[u8;32], _fingerprint:&[u8;32], _op:&str,
                              _args:&serde_json::Value) -> Result<CallReservation,BdpError> {
        Err(BdpError::Backend("external reservation unavailable".into()))
    }

    /// A single-type installation may offer root CLI aliases for Core and
    /// compose the Stdlib read operations on top of its resource view.
    fn primary_resource_type(&self) -> Option<&'static str> { None }

    /// Opt-in installed Core operations. Plan the edit against the locked head,
    /// check guards and capture the receipt under the same store lock.
    fn supports_core_write(&self) -> bool { false }
    async fn core_write(&self, _target: Option<&ResourceId>, _preview: bool, _allow_missing: bool, _guards: &Guards,
        _plan: impl FnOnce(Option<&Resource>) -> Result<Write, BdpError> + Send,
    ) -> Result<(ResourceId, Option<Resource>), BdpError> {
        Err(BdpError::Backend("no installed Core writer".into()))
    }

    /// The supported ops, each with its limits. Presence = supported (`get` always present).
    fn capabilities(&self) -> Vec<PrimitiveCapabilities>;

    /// The scope-wide traits. REQUIRED with no default on purpose: the spec says a scope states its
    /// revision model and id model outright, with no implicit default, so a backend that forgets to
    /// say must fail to compile rather than silently inherit someone's guess.
    fn scope_capabilities(&self) -> ScopeCapabilities;

    // ---- MANDATORY ----
    async fn get(&self, r: &ResourceId, selector: Option<&Selector>)
        -> Result<BdpResult<Resource>, BdpError>;

    // ---- OPTIONAL reads ----
    async fn resolve(&self, _refs: &[ResourceId], _selector: Option<&Selector>)
        -> Result<BdpResult<Vec<ResolvedResource>>, BdpError> {
        Ok(BdpResult::not_implemented())
    }

    /// list — the scope's current resources matching a flat `Filter`, as representations.
    ///
    /// `selector` IS A PARAMETER HERE, and it was not until 2026-11-30. The refusal for an
    /// unadvertised selector lived only in the HTTP binding, which made the guarantee
    /// TRANSPORT-DEPENDENT: every `protocol` and `mixed` subject refused correctly while `direct`
    /// accepted and ignored. `Subject` is a blanket impl over this trait precisely so in-process
    /// driving is supported, so a guarantee like this has to live at the trait. This is the same
    /// defect `revisions` had and the same fix — bdp-rs#5, found on one store behind two
    /// transports, which a direct-only suite would have found and a protocol-only suite would have
    /// called conformant.
    ///
    /// Pass it to [`reject_unsupported_selector`] with [`SelectorSite::List`], which reads
    /// `ListCaps.selector` from this scope's own advertisement rather than restating today's value
    /// of it: a scope that later advertises one stops refusing by changing its capabilities.
    ///
    /// THE RETURN SHAPE IS NOW THE SPEC'S, not an earlier reading of it. This returned
    /// `Vec<ResourceId>` — pinned refs — and the doc here recorded the element type as an open
    /// question, on the grounds that `revisions` is declared "list-shaped like `list`" and its
    /// `select` "controls payload (ids-only vs full representations)", which reads as though refs
    /// were the default payload a selector upgrades. That inference was BACKWARDS: `ids-only`
    /// occurs twice in core.lumen and both are on `revisions`, so "list-shaped" describes the PAGE
    /// shape and never the payload rule.
    ///
    /// bdp#487 settled it and merged (spec `main`, 2026-12-01): `list` and `revisions` both pin
    /// `success = { status = 200, schema = "ResourcePage" }`, and `ResourcePage` is a `Page` whose
    /// `items` are `Resource` — "each projected by the request's selection parameters … absent ⇒
    /// the full representation". So the full representation IS the unprojected answer, and a
    /// selector narrows it rather than upgrading from refs.
    ///
    /// Why this could sit wrong and stay green: until #487 the generated OpenAPI gave the read
    /// responses `{"description": "success"}` with NO schema, so nothing a gate could read
    /// distinguished a page of refs from a page of representations — this binding and the spec
    /// repo's own subject both returned refs and both conformed. The element type is machine-
    /// readable for the first time, which is what made this a non-conformance rather than a
    /// divergence.
    ///
    /// `selector` IS STILL REFUSED when unadvertised, and that is unchanged by the flip: it is
    /// honoured "iff the scope advertises it ([[core.lumen#ExportCaps]] `selector`), exactly as
    /// `get`/`list`/`pull` advertise their own selector per-op" (core.lumen:1490), and a scope
    /// advertising `selector: false` faults `400 invalid-parameter`. No scope here advertises one,
    /// so every caller gets the full representation — which is now exactly what the spec says an
    /// absent selector returns.
    async fn list(&self, _filter: &Filter, _selector: Option<&Selector>, _page: Page)
        -> Result<BdpResult<Vec<Resource>>, BdpError> {
        Ok(BdpResult::not_implemented())
    }

    // `resolve_alias` WAS HERE, and it is gone rather than deprecated. Per the 2026-11-24 ruling:
    // resolve "was no longer needed once we added the sys/aliases prefix to work with an alias explicitly
    // rather than just having it autoresolve." An alias is an ordinary bead at
    // `sys/aliases/{name}`, so reading one is `get` on that id and enumerating them is `list` over
    // that prefix — both already here. See [`AliasCaps`] for what the capability now means.
    //
    // It was implemented by NO backend and mirrored by no conformance Subject, so it cost nothing
    // to carry and contributed not one grid row. That is the hazard worth naming: a dead trait
    // method is invisible to every number we report. The suite could not have told us it was
    // vestigial, because a method nobody implements and nobody probes looks exactly like a method
    // that is merely unadvertised.

    /// Scopes with durable state can persist the replay barrier alongside that state.
    async fn reserve_call(&self, _key: &[u8; 32]) -> Result<CallReservation, BdpError> {
        Ok(CallReservation::Volatile)
    }

    async fn finish_call(&self, _key: &[u8; 32], _result: RawJson) -> Result<(), BdpError> {
        Ok(())
    }

    /// Bindings append the boundaries of dispatched unsafe operations here.
    /// Scopes without a change log have no frame storage.
    async fn append_call_frame(&self, _fields: RawJson) -> Result<(), BdpError> { Ok(()) }

    /// A proxy delegates unsafe calls to the service that owns the change log.
    fn forwards_calls(&self) -> bool { false }

    /// Read the complete log. Resource-only stores use their typed changes implementation.
    async fn change_log(&self, page: Page) -> Result<BdpResult<Vec<ChangeRecord>>, BdpError> {
        let BdpResult { value, not_implemented, protocol, scope } = self.changes(page, None, None).await?;
        let value = value.map(|events| events.into_iter().map(ChangeRecord::Resource).collect());
        Ok(BdpResult { value, not_implemented, protocol, scope })
    }

    /// Resource change view used by storage implementations.
    async fn changes(&self, _page: Page, _filter: Option<&Filter>, _selector: Option<&Selector>)
        -> Result<BdpResult<Vec<ChangeEvent>>, BdpError> {
        Ok(BdpResult::not_implemented())
    }

    /// pull — a general channel (already-resolved ref); its events are the channel's own type.
    ///
    /// The breadth was ruled (2026-11-26): `pull` advertises the OPERATION, not a channel
    /// inventory — a changefeed-only scope offering `pull` is COMPLETE, and which channels exist
    /// is discovered per-channel. So a scope that advertises `pull` must not answer
    /// `not_implemented` for a channel it does not hold: that would contradict its own capability
    /// record (core.lumen:1611). The channel is a resource, so its absence is reported as one —
    /// 404 for a channel that never existed, 410 for a retired one.
    ///
    /// A STORE may still leave this `not_implemented` (the default below) when it offers no
    /// channels at all and advertises accordingly; what it must not do is advertise `pull` and
    /// then decline a channel locally.
    async fn pull(&self, _channel: &ResourceId, _page: Page, _filter: Option<&Filter>, _selector: Option<&Selector>)
        -> Result<BdpResult<Vec<RawJson>>, BdpError> {
        Ok(BdpResult::not_implemented())
    }

    /// revisions — the history of ONE resource: id-targeted like `get`, list-shaped like `list`
    /// (core.lumen#revisions). `selector` controls the payload per revision, ids-only vs full
    /// representations; the return is a snapshot either way.
    ///
    /// Distinct from `export(revisions: true)`, which is every resource's full history as a backup
    /// stream. This is one resource's chain, paged.
    async fn revisions(&self, _resource: &ResourceId, _selector: Option<&Selector>, _page: Page)
        -> Result<BdpResult<Vec<Resource>>, BdpError> {
        Ok(BdpResult::not_implemented())
    }

    /// export — bulk read as a stream of `ExportRecord`s (`revisions` = full-history backup).
    async fn export(&self, _filter: &Filter, _selector: Option<&Selector>, _revisions: bool, _page: Page)
        -> Result<BdpResult<Vec<ExportRecord>>, BdpError> {
        Ok(BdpResult::not_implemented())
    }

    /// push — append events to a Channel (core.lumen#push). Non-blocking by design: the channel
    /// takes a PREFIX up to its current admission credit, marks the rest `Deferred`, and the pusher
    /// re-offers from `accepted_through + 1`. The pusher owns the pump; the channel initiates
    /// nothing.
    ///
    /// A SHORT `results` IS NOT A FAILURE. Backpressure is soft and temporal — see [`PushAck`] —
    /// and an implementation that raises `LimitExceeded` for it, or a caller that treats it as
    /// fatal, has conflated it with the hard 422. Valid on a `sink`/`duplex` channel; a `source`
    /// faults `channel-not-pushable`, and a terminal channel faults.
    async fn push(&self, _channel: &ResourceId, _events: &[PushEvent])
        -> Result<BdpResult<PushAck>, BdpError> {
        Ok(BdpResult::not_implemented())
    }

    // ---- OPTIONAL writes / state mutation ----
    /// create — first revision; `requested = None` => the scope allocates the id.
    ///
    /// `requested` carries the ARM ([`RequestedId`]): `Exact` proposes an id verbatim and faults
    /// `IdentityTaken` if it is taken, `Prefix` asks this scope to mint a fresh leaf under it.
    /// A scope that does not mint under a prefix returns `BdpError::Unprocessable` naming the arm
    /// — that refusal is the client's only way to discover per-arm support (core.lumen:1084), so
    /// it must name `requestedId`, and it belongs HERE rather than in one transport binding.
    async fn create(&self, _requested: Option<RequestedId>, _body: CreateBody)
        -> Result<BdpResult<ResourceId>, BdpError> {
        Ok(BdpResult::not_implemented())
    }

    /// put — client-known-id upsert / idempotent FULL-STATE write. Carries all three guards
    /// (`if_absent` is valid HERE only). A `put` over a RETIRED id faults `IdentityTaken`.
    async fn put(&self, _target: ResourceId, _body: CreateBody, _guards: Guards)
        -> Result<BdpResult<ResourceId>, BdpError> {
        Ok(BdpResult::not_implemented())
    }

    /// patch — new revision via a ROOT-ADDRESSED JSON Patch delta (`/body`, `/metadata`, `/type`,
    /// `/authority`). Carries `if_revision` and `precondition`; `if_absent` is refused here.
    async fn patch(&self, _target: ResourceId, _patch: JsonPatch, _guards: Guards)
        -> Result<BdpResult<ResourceId>, BdpError> {
        Ok(BdpResult::not_implemented())
    }

    /// delete — tombstone revision; idempotent. TERMINAL where [`ScopeCapabilities::id_model`] is
    /// [`IdModel::Permanent`]: the id is then never reused or revived. A [`IdModel::Reusable`] scope
    /// frees the id instead (a later read is `NotFound`, a re-`create` succeeds) — the sanctioned
    /// relaxation for a store with no revision identity to keep. (This cited a
    /// `PrimitiveCapabilities::Tombstones` variant that does not exist; see [`BdpError::Erased`] for
    /// why, and for why no build could see it.)
    /// Carries `if_revision` and `precondition`; `if_absent` is refused here.
    async fn delete(&self, _target: ResourceId, _guards: Guards)
        -> Result<BdpResult<ResourceId>, BdpError> {
        Ok(BdpResult::not_implemented())
    }

    /// apply — one ATOMIC write-set, one transaction (log-append + edge re-derive + acyclicity
    /// check + changefeed advance). `batch` is sugar over this.
    async fn apply(&self, _writes: &[Write])
        -> Result<BdpResult<Vec<ResourceId>>, BdpError> {
        Ok(BdpResult::not_implemented())
    }

    /// import — the bulk WRITE path; replays a stream of `ExportRecord`s per `strategy`.
    ///
    /// Returns an [`ImportAck`], not a terminal report: rc1 made import push-style and resumable,
    /// and the whole-batch report folds into the ack's `tallies`. A scope that advertises no
    /// `ImportCaps::window` is one-shot and returns a single already-`complete` ack, which is a
    /// sanctioned relaxation rather than a shortcut.
    async fn import(&self, _records: &[ExportRecord], _strategy: ImportStrategy)
        -> Result<BdpResult<ImportAck>, BdpError> {
        Ok(BdpResult::not_implemented())
    }

    // ---- OPTIONAL query / invoke ----
    async fn evaluate(&self, _expr: Expr<'_>)
        -> Result<BdpResult<Value>, BdpError> {
        Ok(BdpResult::not_implemented())
    }

    /// call — invoke an Operation bead. 0.2.3: an operation settles as an `Outcome`, so a declared
    /// business refusal comes back as `Outcome::Refused` and a post-dispatch fault as
    /// `Outcome::Fault`. A PRE-dispatch failure (no such operation, malformed request) is a bare
    /// Problem — the outer `Err(BdpError)` — and carries no `Outcome`.
    ///
    /// The return carries the whole [`CallReply`] (the `Outcome` plus the `Reply` envelope's
    /// `callId`/`cause`/`transaction`), not the bare `Outcome`, so a scope that knows its own
    /// correlation can report it and a proxy can forward it (gastownhall/bdp#682). A scope that
    /// tracks none returns [`CallReply::bare`].
    async fn call(&self, _operation: &ResourceId, _request: Request)
        -> Result<BdpResult<CallReply>, BdpError> {
        Ok(BdpResult::not_implemented())
    }

    /// The operations this scope offers to `call`, as Operation member beads, for the binding's
    /// `/sys/packages/stdlib/reflect` (gastownhall/bdp#653 shape; liberties on #687). Default: none. A scope that
    /// implements `call` should list what it answers; the binding adds `reflect` itself. MUST be
    /// answered from what the scope already holds — reflect never contacts an upstream service.
    fn operations(&self) -> Vec<OperationDecl> {
        Vec::new()
    }

    /// The types this scope declares, as BeadType member beads, for the same `reflect`. Default:
    /// none. The same rule as [`BdpScope::operations`]: answered from what the scope holds.
    fn types(&self) -> Vec<TypeDecl> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    /// `ADDRESSABLE_ROOTS` MUST BE THE `Rep<T>` ENVELOPE, ENFORCED BY THE COMPILER.
    ///
    /// The const is a hand-written list of nine strings. Nothing tied it to the struct it claims to
    /// enumerate, so a tenth envelope member would be added to `Rep<T>` — where the compiler has
    /// plenty to say — and silently NOT become filterable, with every existing test still green.
    /// That is the same shape as a fault census built from a `vec![]`: the enforced work gets done
    /// and the list quietly does not.
    ///
    /// The destructuring below has no `..`, so adding or removing a field on `Rep<T>` fails to
    /// compile HERE and names the field. The binding names then have to be spelled out, which is
    /// also where the wire-vs-Rust spelling is pinned: `created_at`/`storage_class` are
    /// `createdAt`/`storageClass` on the wire, and the filter roots are the WIRE names.
    #[test]
    fn addressable_roots_are_exactly_the_rep_envelope() {
        let r: Resource = Rep {
            id: ResourceId::head(Scope::This, Id("x".into())),
            authority: None,
            r#type: Kind("t".into()),
            body: RawJson(bytes::Bytes::from_static(b"null")),
            metadata: None,
            provenance: None,
            created_at: None,
            storage_class: None,
            retired: None,
        };
        // NO `..`: a new field on `Rep<T>` is a compile error on this line.
        let Rep {
            id: _,
            authority: _,
            r#type: _,
            body: _,
            metadata: _,
            provenance: _,
            created_at: _,
            storage_class: _,
            retired: _,
        } = r;

        // The wire names, in envelope order, matching the destructuring above field for field.
        let from_struct = [
            "id", "authority", "type", "body", "metadata", "provenance", "createdAt",
            "storageClass", "retired",
        ];
        assert_eq!(
            ADDRESSABLE_ROOTS.to_vec(),
            from_struct.to_vec(),
            "the filterable roots are EXACTLY the closed envelope (gastownhall/bdp#468). If the \
             destructuring above compiled and this failed, the const and the struct have drifted"
        );
    }

    use super::*;

    fn begin() -> ExportRecord {
        ExportRecord::Begin(ExportBegin { change_ordinal: None, cursor: Cursor(Bytes::from_static(b"cut-1")), filtered: false, projected: false })
    }

    fn end(count: u64) -> ExportRecord {
        ExportRecord::End(ExportEnd { count })
    }

    fn record() -> ExportRecord {
        ExportRecord::Record(Rep {
            id: ResourceId::head(Scope::This, Id("r".into())),
            authority: None,
            r#type: Kind("note".into()),
            body: RawJson(Bytes::from_static(b"{}")),
            metadata: None,
            provenance: None,
            created_at: None,
            storage_class: None,
            retired: None,
        })
    }

    #[test]
    fn a_terminated_stream_passes_and_returns_its_count() {
        assert_eq!(ExportRecord::check_terminated(&[begin(), record(), end(1)]), Ok(1));
        // No records is legal: an export of an empty scope still carries its terminator.
        assert_eq!(ExportRecord::check_terminated(&[begin(), end(0)]), Ok(0));
        assert!(ExportRecord::check_terminated(&[record(), end(1)]).is_err());
        assert!(ExportRecord::check_terminated(&[begin(), begin(), end(0)]).is_err());
        assert!(ExportRecord::check_terminated(&[begin(), end(0), end(0)]).is_err());
    }

    #[test]
    fn a_stream_cut_before_its_terminator_is_refused() {
        for (label, stream) in [
            ("cut after a record", vec![begin(), record()]),
            ("cut after the begin line", vec![begin()]),
            ("no framing at all", vec![record()]),
        ] {
            let err = ExportRecord::check_terminated(&stream)
                .expect_err(&format!("{label} must be refused"));
            assert!(err.contains("does not end with ExportEnd"), "{label}: {err}");
        }
    }

    #[test]
    fn an_empty_stream_is_refused_as_its_own_case() {
        let err = ExportRecord::check_terminated(&[]).expect_err("an empty stream must be refused");
        assert!(err.contains("empty"), "{err}");
    }

    #[test]
    fn a_record_after_the_terminator_is_refused() {
        let err = ExportRecord::check_terminated(&[begin(), record(), end(1), record()])
            .expect_err("a stream ending in a record must be refused");
        assert!(err.contains("does not end with ExportEnd"), "{err}");
        assert!(err.contains("a resource record"), "the detail should name the offending line: {err}");
    }

    /// The count half — refused here, pinned on nobody by the conformance suite. See
    /// `check_terminated`'s doc for why the two halves have different standing.
    #[test]
    fn a_count_that_disagrees_with_the_records_is_refused() {
        let err = ExportRecord::check_terminated(&[begin(), record(), end(2)])
            .expect_err("a short count must be refused");
        assert!(err.contains("declares 2 record(s) but the stream carries 1"), "{err}");
        // Two concatenated exports: the last line IS a terminator, and the count is what catches it.
        let err = ExportRecord::check_terminated(&[begin(), record(), end(1), begin(), record(), end(1)])
            .expect_err("concatenated exports must be refused");
        assert!(err.contains("declares 1 record(s) but the stream carries 2"), "{err}");
    }

    /// rc1 defines `ImportResult` as `PushResult` "with an added hard-reject arm", and a doc comment
    /// saying "keep these in step" enforces nothing. These two matches do: they are EXHAUSTIVE in
    /// both directions, so adding an arm to either enum without adding its counterpart stops this
    /// compiling. That failure is the only moment anyone would notice the two had drifted — the
    /// alternative is discovering it when a scope reports a fate the other side cannot express.
    #[test]
    fn import_result_mirrors_push_result_plus_exactly_one_arm() {
        fn push_to_import(p: PushResult) -> ImportResult {
            match p {
                PushResult::Accepted { ordinal } => ImportResult::Accepted { ordinal },
                PushResult::Deduped { ordinal } => ImportResult::Deduped { ordinal },
                PushResult::Deferred => ImportResult::Deferred,
            }
        }
        /// `None` marks an import fate with no push counterpart. Exactly one arm may answer `None`;
        /// a second would mean the mirror had become a family resemblance.
        fn import_to_push(i: ImportResult) -> Option<PushResult> {
            match i {
                ImportResult::Accepted { ordinal } => Some(PushResult::Accepted { ordinal }),
                ImportResult::Deduped { ordinal } => Some(PushResult::Deduped { ordinal }),
                ImportResult::Deferred => Some(PushResult::Deferred),
                ImportResult::Conflicted { .. } => None,
            }
        }

        assert_eq!(push_to_import(PushResult::Deferred), ImportResult::Deferred);
        assert_eq!(
            push_to_import(PushResult::Accepted { ordinal: Ordinal(7) }),
            ImportResult::Accepted { ordinal: Ordinal(7) }
        );
        assert_eq!(import_to_push(ImportResult::Deferred), Some(PushResult::Deferred));
        assert_eq!(
            import_to_push(ImportResult::Conflicted { ordinal: Ordinal(3), id: None, revision: None, reason: "dup id".into() }),
            None,
            "Conflicted is the one arm push cannot express"
        );
    }

    /// Backpressure must be REPRESENTABLE as a successful ack, because rc1 insists it is "soft and
    /// temporal, not an error" and distinct from the hard 422. If this shape could only be built by
    /// returning an `Err`, the type would be forcing the conflation the spec spends a paragraph
    /// forbidding.
    #[test]
    fn a_backpressured_ack_is_a_success_not_an_error() {
        let ack = ImportAck {
            accepted_through: Ordinal(2),
            credit: 0,
            retry_after: Some(5),
            results: vec![
                ImportResult::Accepted { ordinal: Ordinal(1) },
                ImportResult::Conflicted { ordinal: Ordinal(2), id: None, revision: None, reason: "id taken".into() },
                ImportResult::Deferred,
            ],
            complete: false,
            tallies: ImportReport { imported: 1, skipped: 0, conflicts: vec![] },
        };
        let res: Result<BdpResult<ImportAck>, BdpError> = Ok(BdpResult::ok(ack));
        let ack = res.unwrap().value.unwrap();

        // `accepted_through` is the last PROCESSED record, not the last SUCCESS. Record 2 was
        // Conflicted — rejected — and still counts, so a resuming importer re-offers from 3 and
        // never sees record 2 again. Pinning this because the two readings differ ONLY when a
        // conflict is present, which makes the wrong one silently fine in testing.
        assert_eq!(ack.accepted_through, Ordinal(2));
        assert_eq!(ack.tallies.imported, 1, "one written, though two were processed");
        assert_eq!(ack.credit, 0, "hold and retry — still not an error");
        assert!(!ack.complete, "ExportEnd was not consumed on this call");
    }

    /// A history export refuses either narrowing; a current-state export labels each one
    /// separately.
    #[test]
    fn export_labels_filtered_and_projected_separately_and_refuses_a_narrowed_history() {
        let sel = Selector(RawJson(Bytes::from_static(b"[]")));
        let none = Filter::default();
        let some = Filter(vec![ListCondition::Has { field: FieldPath(vec!["body".into()]) }]);

        for (f, s) in [(&some, None), (&none, Some(&sel)), (&some, Some(&sel))] {
            match export_projection(f, s, true) {
                Err(BdpError::Unprocessable(_)) => {}
                other => panic!("a narrowed history must refuse; got {other:?}"),
            }
        }
        assert_eq!(export_projection(&none, None, true).unwrap(), (false, false));

        assert_eq!(export_projection(&some, None, false).unwrap(), (true, false));
        assert_eq!(export_projection(&none, Some(&sel), false).unwrap(), (false, true));
        assert_eq!(export_projection(&some, Some(&sel), false).unwrap(), (true, true));
        assert_eq!(export_projection(&none, None, false).unwrap(), (false, false));
    }

    #[test]
    fn only_numbers_that_read_back_unchanged_are_accepted() {
        for ok in [
            "0", "-0", "-0.0", "1", "1.0", "1.50", "100e-2", "1E+3", "0.1", "-2.5e-10",
            "9007199254740993", "-9223372036854775808", "18446744073709551615", "1.7976931348623157e308",
            r#"{"s":"123456789012345678901234567890","t":"\\\"1e999"}"#,
        ] {
            assert!(reject_inexact_numbers("body", ok.as_bytes()).is_ok(), "{ok}");
        }
        for bad in [
            "18446744073709551616", "-9223372036854775809", "123456789012345678901234567890",
            "0.1000000000000000000001", "3.141592653589793238", "1e400", "1e-400",
            "12345678901234567890.0", r#"{"a":[1,{"b":18446744073709551616}]}"#,
        ] {
            assert!(reject_inexact_numbers("body", bad.as_bytes()).is_err(), "{bad}");
        }
    }

    #[test]
    fn restore_refuses_a_projected_stream_and_accepts_a_filtered_one() {
        let begin = |filtered, projected| {
            vec![ExportRecord::Begin(ExportBegin { change_ordinal: None,
                cursor: Cursor(Bytes::from_static(b"cut-1")),
                filtered,
                projected,
            })]
        };
        assert!(reject_projected_restore(&begin(false, false)).is_ok());
        assert!(reject_projected_restore(&begin(true, false)).is_ok());
        assert!(reject_projected_restore(&begin(false, true)).is_err());
        assert!(reject_projected_restore(&begin(true, true)).is_err());
    }

    /// THE REFUSAL FOLLOWS THE ADVERTISEMENT, which is the whole point of #461 giving `ExportCaps`
    /// a `selector` field — before it, a scope could not SAY whether it projected, so a refusal had
    /// to claim an advertised absence with no field to advertise.
    ///
    /// Three arms, and the middle one is the one that would rot if the flag were hardcoded: with
    /// `selector: true` the selector is HONORED, so a backend that later implements one stops
    /// refusing without this function changing. Hardcoding `false` would make the wrong pairing
    /// writable; deriving it makes the drift unrepresentable.
    #[test]
    fn the_selector_refusal_is_derived_from_the_advertisement() {
        let sel = Selector(RawJson(Bytes::from_static(b"[]")));
        let off = vec![PrimitiveCapabilities::Export(ExportCaps { revisions: true, selector: false })];
        let on = vec![PrimitiveCapabilities::Export(ExportCaps { revisions: true, selector: true })];

        // no selector supplied → nothing to refuse, whatever is advertised
        assert!(reject_unsupported_selector(SelectorSite::Export, None, &off).is_ok());

        // advertised false + a selector → refused, at `invalid-parameter` (not limit-exceeded)
        match reject_unsupported_selector(SelectorSite::Export, Some(&sel), &off) {
            Err(BdpError::InvalidParameter { param, .. }) => assert_eq!(param, "select"),
            other => panic!("an unadvertised selector must be an invalid parameter; got {other:?}"),
        }

        // THE DERIVATION ARM: advertised true + a selector → HONORED. Fails if the flag is ever
        // hardcoded back to a literal.
        assert!(
            reject_unsupported_selector(SelectorSite::Export, Some(&sel), &on).is_ok(),
            "a scope advertising a selector must not have one refused for it"
        );
    }
}

/// RC6 Request.arguments. Decode before a generic JSON map can discard repeated keys.
pub fn named_arguments(bytes: &[u8]) -> Result<serde_json::Map<String, serde_json::Value>, BdpError> {
    use serde::{de, Deserialize};
    type Args = serde_json::Map<String, serde_json::Value>;
    struct Names;
    impl<'de> de::Visitor<'de> for Names {
        type Value = Args;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a named argument object")
        }
        fn visit_map<A: de::MapAccess<'de>>(self, mut input: A) -> Result<Args, A::Error> {
            let mut args = Args::new();
            while let Some(key) = input.next_key::<String>()? {
                if args.contains_key(&key) {
                    return Err(de::Error::custom("duplicate argument name"));
                }
                args.insert(key, input.next_value()?);
            }
            Ok(args)
        }
    }
    fn decode<'de, D: de::Deserializer<'de>>(d: D) -> Result<Args, D::Error> {
        d.deserialize_map(Names)
    }
    #[derive(Deserialize)]
    struct Envelope {
        #[serde(deserialize_with = "decode")]
        arguments: Args,
    }
    serde_json::from_slice::<Envelope>(bytes)
        .map(|v| v.arguments)
        .map_err(|e| BdpError::Unprocessable(e.to_string()))
}
