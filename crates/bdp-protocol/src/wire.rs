//! Wire DTOs (serde) for the BDP JSON representation at v0.2.3, plus conversions
//! to and from the runtime-native `bdp_primitives` types.
//!
//! DTOs live HERE, not in `bdp-primitives`: the shared trait stays free of serde/wire concerns, and
//! this crate owns the whole impedance-matching layer.
//!
//! The v0.2.3 wire is ROOT-ADDRESSED and the envelope is FIXED AND CLOSED. A representation is
//! `rep<T>`: `{id, type, body, …}` with `authority`, `metadata`, `provenance`, `createdAt` and
//! `storageClass` optional. There is no `Bead | Generic` discrimination any more — that was the
//! pre-0.2.2 shape, and the externally-tagged wrapper it forced (`{"Bead": …}`) was never
//! conformant. One shape serves every resource, which is the whole point of the uniform envelope.
//!
//! Three friction points the old spike carried are GONE, and it is worth saying why:
//!   * the `Bead`/`Generic` tag — the envelope is uniform, so there is nothing to tag;
//!   * the fabricated `storageClass` — it is a real optional envelope member now;
//!   * `properties` vs `body` — the body is `body`, at the root, with no remapping.

use std::sync::Arc;

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use bdp_primitives as p;

// ---- raw JSON passthrough -------------------------------------------------------

fn raw_to_value(r: &p::RawJson) -> Box<RawValue> {
    let s = std::str::from_utf8(&r.0).unwrap_or("").trim();
    let text = if s.is_empty() { "{}" } else { s };
    RawValue::from_string(text.to_string())
        .unwrap_or_else(|_| RawValue::from_string("null".to_string()).unwrap())
}

fn value_to_raw(v: &RawValue) -> p::RawJson {
    p::RawJson(Bytes::copy_from_slice(v.get().as_bytes()))
}

fn opt_raw_to_value(r: &Option<p::RawJson>) -> Option<Box<RawValue>> {
    match r {
        Some(j) if !j.0.is_empty() => Some(raw_to_value(j)),
        _ => None,
    }
}

// Inside an INTERNALLY-TAGGED enum (`#[serde(tag = "kind")]`) serde buffers the content before
// dispatching on the tag, and that buffer cannot reproduce a `RawValue` — deserializing one fails
// with "invalid type: newtype struct". So the tagged arms below carry `serde_json::Value` instead of
// raw bytes. The round-trip stays faithful for what they hold (filter operands and JSON Patch
// documents): only byte-level formatting is lost, never structure or order of the patch ops.

fn raw_to_json(r: &p::RawJson) -> serde_json::Value {
    if r.0.is_empty() {
        return serde_json::Value::Null;
    }
    serde_json::from_slice(&r.0).unwrap_or(serde_json::Value::Null)
}

fn json_to_raw(v: &serde_json::Value) -> p::RawJson {
    p::RawJson(Bytes::from(serde_json::to_vec(v).unwrap_or_else(|_| b"null".to_vec())))
}

// ---- ResourceId <-> { scope?, id, rev? } ---------------------------------------

// `PartialEq, Eq` so the types that embed one can derive them — all three members are plain
// owned strings, so structural equality is the right equality here.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WireResourceId {
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub scope: Option<String>,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub rev: Option<String>,
}

impl WireResourceId {
    /// A `/sys` resource of the operating scope — `scope` absent, no revision.
    ///
    /// Absence is the spec's `null` arm of the Scope decoder ring, i.e. "the operating scope", and
    /// it is the honest answer here: a binding behind a proxy does not know its own public base URL.
    pub fn well_known(id: &str) -> Self {
        Self { scope: None, id: id.to_string(), rev: None }
    }
    pub fn from_trait(r: &p::ResourceId) -> Self {
        Self {
            // `core.lumen#Scope` admits EXACTLY THREE readings, and an internal store name is not
            // one of them: absent/`null` (the operating scope), a `BdpScope` URL (another store),
            // or the literal `"uri"` (the id is itself an absolute URI).
            //
            // `Scope::Named` IS AN INTERNAL NAME WITH NO LEGAL WIRE SPELLING, and it used to
            // serialize as itself — so a served `list` emitted `"scope": "bdp"`, which is none of
            // the three. A client reading it would try to resolve `"bdp"` as a scope URL and fail.
            // `get` and `revisions` were unaffected because they ECHO the caller's `ResourceId`
            // (`Scope::This`); only the paths where a backend MINTS the scope for its own resources
            // — `list` and `export` — leaked the name.
            //
            // Fixed HERE rather than at the ~20 construction sites across the backends, because
            // every wire id passes through this function, so the fix is provably complete, and
            // because the name is meaningful INSIDE a store even though it cannot be said on the
            // wire. `Named` means "the operating scope, by its internal name", so absent is its
            // only available and its correct rendering: these resources are in the scope the caller
            // addressed. A genuine cross-scope reference cannot be a name in the first place — it
            // has to carry the other store's URL, which this binding does not know about itself
            // (it may sit behind a proxy under any prefix).
            //
            // Schema-invisible by default, which is why it survived: `AbsoluteUri` is
            // `{type: string, format: "uri"}` and 2020-12 makes `format` annotation-only unless a
            // validator opts in, so `"bdp"` satisfied the `BdpScope` arm as a plain string. The
            // cross-check now asserts formats and reds on exactly this.
            scope: match &r.scope {
                p::Scope::This | p::Scope::Named(_) => None,
                p::Scope::Web => Some("uri".to_string()),
            },
            id: r.id.0.to_string(),
            rev: r.rev.as_ref().map(|rv| rv.0.to_string()),
        }
    }
    /// An `authority`, which unlike a resource's own id may name ANOTHER scope: its URL is kept.
    pub fn from_authority(r: &p::ResourceId) -> Self {
        let mut wire = Self::from_trait(r);
        if let p::Scope::Named(n) = &r.scope {
            if p::is_absolute_uri(&n.0) {
                wire.scope = Some(n.0.to_string());
            }
        }
        wire
    }
    pub fn to_trait(&self) -> p::ResourceId {
        p::ResourceId {
            scope: match self.scope.as_deref() {
                None => p::Scope::This,
                // The literal `"uri"` arm: the id is itself an absolute URI.
                Some("uri") | Some("web") | Some("WEB") => p::Scope::Web,
                Some(other) => p::Scope::Named(p::ScopeName(Arc::from(other))),
            },
            id: p::Id(Arc::from(self.id.as_str())),
            rev: self.rev.as_ref().map(|s| p::Rev(Arc::from(s.as_str()))),
        }
    }
}

// ---- Provenance -----------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireProvenance {
    pub principals: Vec<Box<RawValue>>,
    /// 0.2.3 dropped the `"revive"` basis with the resurrection vestige.
    pub inception: String,
    #[serde(rename = "committedAt")]
    pub committed_at: String,
    #[serde(rename = "previousRevision", skip_serializing_if = "Option::is_none", default)]
    pub previous_revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub message: Option<String>,
}

impl WireProvenance {
    pub fn from_trait(pr: &p::Provenance) -> Self {
        Self {
            principals: pr.principals.iter().map(|pp| raw_to_value(&pp.0)).collect(),
            inception: match pr.inception {
                p::Inception::Create => "create",
                p::Inception::Import => "import",
                p::Inception::Revive => "revive",
                p::Inception::Unknown => "unknown",
            }
            .to_string(),
            committed_at: pr.committed_at.0.to_string(),
            previous_revision: pr.previous_revision.as_ref().map(|r| r.0.to_string()),
            message: pr.message.clone(),
        }
    }
    pub fn to_trait(&self) -> p::Provenance {
        p::Provenance {
            principals: self.principals.iter().map(|v| p::Principal(value_to_raw(v))).collect(),
            inception: match self.inception.as_str() {
                "create" => p::Inception::Create,
                "import" => p::Inception::Import,
                "revive" => p::Inception::Revive,
                // An older peer may still send `"revive"`; it reads back as Unknown.
                _ => p::Inception::Unknown,
            },
            committed_at: p::Timestamp(Arc::from(self.committed_at.as_str())),
            message: self.message.clone(),
            previous_revision: self.previous_revision.as_ref().map(|s| p::Rev(Arc::from(s.as_str()))),
        }
    }
}

// ---- rep<any> — the one representation shape ------------------------------------

/// `rep<any>` on the wire. The members are FIXED and CLOSED: a domain type contributes only `body`,
/// never a new envelope member. `id`, `type` and `body` are always present; the rest is optional and
/// omitted when absent, so a reader can tell "no metadata" from "empty metadata".
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireRep {
    pub id: WireResourceId,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub authority: Option<WireResourceId>,
    /// The type PATH (`PathString`) — `issue/task` for a bead, `text/plain` for content.
    #[serde(rename = "type")]
    pub r#type: String,
    pub body: Box<RawValue>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub metadata: Option<Box<RawValue>>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub provenance: Option<WireProvenance>,
    #[serde(rename = "createdAt", skip_serializing_if = "Option::is_none", default)]
    pub created_at: Option<String>,
    #[serde(
        rename = "storageClass",
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "de_storage_class"
    )]
    pub storage_class: Option<String>,
    /// `true` on a tombstone (rc2 `rep.retired?`). Omitted when absent, so a live revision carries
    /// no `retired` key at all rather than `false` — which is what `retired?: bool` means and what
    /// lets a reader tell "not a tombstone" from "this service does not report retirement".
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub retired: Option<bool>,
}

/// Read a `StorageClass` as a bare string OR as a `{"kind": …}` object — LIBERAL IN, STRICT OUT.
///
/// RULED, AND THE TOLERANCE IS RE-GROUNDED RATHER THAN SILENTLY KEPT.
///
/// `StorageClass` is a union of three PAYLOAD-LESS arms (`Durable | Ephemeral | Intrinsic`). This
/// comment used to say the type "does not state how that lowers to JSON" and that two readings were
/// therefore live — which is why a `{"kind": …}` object was accepted at all.
///
/// Ruled 2026-12-01: the generator lowers a nullary-tag union to a bare string ENUM
/// deliberately (`lumen-to-jsonschema.py`), the generated schema's
/// `["durable","ephemeral","intrinsic"]` is the authoritative wire form, and `{"kind": …}` is the
/// lowering for a union WITH payloads. So there is no ambiguity any more, and the ground this
/// tolerance stood on is gone.
///
/// IT IS KEPT ON A DIFFERENT AND NARROWER GROUND: one known live deployment
/// (https://bdp.example.com) over-tags this member, and refusing it costs the reference client
/// every read from the only genuinely foreign BDP service anyone has pointed at — over a
/// service-set envelope member that no decision in this crate depends on. That is a statement about
/// ONE PEER'S DEFECT, not about the spec, and it expires when that peer is fixed rather than when
/// someone rules.
///
/// This crate EMITS only the bare string, which is conformant. The nightly cross-check deliberately
/// carries NO exemption for this and reds on that peer every run — the leniency lives here, on the
/// read path, and is not allowed to launder itself into the instrument that measures conformance.
fn de_storage_class<'de, D>(d: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let v: Option<serde_json::Value> = serde::Deserialize::deserialize(d)?;
    Ok(match v {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) => Some(s),
        Some(serde_json::Value::Object(mut m)) => match m.remove("kind") {
            Some(serde_json::Value::String(s)) => Some(s),
            _ => {
                return Err(serde::de::Error::custom(
                    "`storageClass` was an object with no string `kind`; expected either a bare \
                     string (\"durable\"/\"ephemeral\"/\"intrinsic\") or {\"kind\": \"…\"}",
                ))
            }
        },
        Some(other) => {
            return Err(serde::de::Error::custom(format!(
                "`storageClass` must be a bare string or {{\"kind\": \"…\"}}, got {other}"
            )))
        }
    })
}

fn storage_class_str(sc: p::StorageClass) -> &'static str {
    match sc {
        p::StorageClass::Durable => "durable",
        p::StorageClass::Ephemeral => "ephemeral",
        p::StorageClass::Intrinsic => "intrinsic",
    }
}

fn storage_class_from(s: &str) -> Option<p::StorageClass> {
    match s {
        "durable" => Some(p::StorageClass::Durable),
        "ephemeral" => Some(p::StorageClass::Ephemeral),
        "intrinsic" => Some(p::StorageClass::Intrinsic),
        _ => None, // an unknown class is dropped rather than guessed
    }
}

impl WireRep {
    /// A served `authority` is absolute (core.lumen#TypeRef, bdp#794). One that names no scope
    /// belongs to the serving scope, whose URL is `base`.
    pub fn served_from(mut self, base: &str) -> Self {
        if let Some(a) = self.authority.as_mut() {
            if a.scope.is_none() && !base.is_empty() {
                a.scope = Some(base.to_string());
            }
        }
        self
    }

    pub fn from_trait(r: &p::Resource) -> Self {
        Self {
            id: WireResourceId::from_trait(&r.id),
            authority: r.authority.as_ref().map(WireResourceId::from_authority),
            r#type: r.r#type.0.to_string(),
            body: raw_to_value(&r.body),
            metadata: opt_raw_to_value(&r.metadata),
            provenance: r.provenance.as_ref().map(WireProvenance::from_trait),
            created_at: r.created_at.as_ref().map(|t| t.0.to_string()),
            storage_class: r.storage_class.map(|sc| storage_class_str(sc).to_string()),
            retired: r.retired,
        }
    }

    pub fn to_trait(&self) -> p::Resource {
        p::Resource {
            id: self.id.to_trait(),
            authority: self.authority.as_ref().map(|a| a.to_trait()),
            r#type: p::Kind(Arc::from(self.r#type.as_str())),
            body: value_to_raw(&self.body),
            metadata: self.metadata.as_deref().map(value_to_raw),
            provenance: self.provenance.as_ref().map(|pr| pr.to_trait()),
            created_at: self.created_at.as_ref().map(|s| p::Timestamp(Arc::from(s.as_str()))),
            storage_class: self.storage_class.as_deref().and_then(storage_class_from),
            retired: self.retired,
        }
    }
}

// ---- CreateBody — the create/put request body -----------------------------------

/// The `create` / `put` body: the WHOLE rep envelope, because the two ops answer it DIFFERENTLY.
///
/// `create` input is CLOSED — an envelope member Core does not define is REFUSED, not ignored, which
/// `deny_unknown_fields` enforces here. That does not reach inside `body`/`metadata`, which Core
/// does not interpret.
///
/// EVERY SERVICE-SET ENVELOPE MEMBER IS DECLARED HERE, for one reason: with `deny_unknown_fields`
/// and no field, a member is refused on BOTH ops, which is right for `create` and wrong for `put`.
/// Declaring it moves the decision out of serde and into the two handlers, where the asymmetry is
/// stated rather than inherited. core.lumen:198 generalized (ruled 2026-11-26): `retired` is
/// "refused on `create` and ignored on `put`", and the ignore side reaches the envelope — so `put`
/// ignores `id`, `provenance`, `createdAt`, `storageClass` and `retired`, and `create` refuses all
/// five.
///
/// `id` and `storageClass` were the two this struct did NOT declare, and they are exactly the two a
/// `get` emits that `put` then choked on: a representation this server produced, refused by its own
/// `put` with "unknown field `id`". See `tests/roundtrip.rs`.
/// A caller-proposed identity at `create` — TAGGED, so a reader branches on `kind` rather than
/// inferring the arm from which field is present.
///
/// Ruled 2026-11-28, gastownhall/bdp#472, MERGED at e96a7f04: `RequestedId = { kind:
/// "exact" | "prefix", value: string }`, carried in the create BODY and not on the query string,
/// and it is "the one proposal channel" — #472 refuses a bare `id` on `create` precisely BECAUSE
/// the proposal rides here, so refusing one does not break `clientProposedId`.
///
/// Cite that wording rather than a line number: it has been byte-stable across all four shas the
/// sentence has lived at, where the line number is guaranteed by nothing. WHO decided and
/// WHETHER it binds (the merge) are separate facts, and a commit sha establishes only that the
/// words exist somewhere — `merge-base --is-ancestor` is what establishes force.
///
/// `kind` is a plain `String`, not a Rust enum, so an unknown value is a 400 this binding issues
/// naming both arms rather than a deserialization error surfacing as `malformed-request`. Same
/// reason the closedness check runs ahead of the strict parse.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WireRequestedId {
    pub kind: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireCreateBody {
    /// Present only so the two ops can answer DIFFERENTLY, which rc2 requires: `retired` is
    /// service-managed and "refused on `create` and ignored on `put`". With `deny_unknown_fields`
    /// and no field, both refused — right for `create`, wrong for `put`. The field is never read
    /// into the trait body; `do_create` faults on it and `do_put` drops it.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub retired: Option<bool>,
    /// The identity. On `put` it is REDUNDANT — the URL is authoritative — so a body `id` naming the
    /// same resource is ignored and one naming a different resource faults 400; `create` refuses it
    /// outright (a proposed id rides the sibling `requestedId`). `rev` inside it is ignored on both: guards ride the
    /// request line, never the body, so a round-tripped `rev` is not a silent `If-Match`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub id: Option<WireResourceId>,
    /// The caller-proposed identity (#472). Read by `create`; IGNORED by `put`, which takes its
    /// identity from the URL — so a `get` → `put` round-trip of a body carrying one is safe.
    #[serde(rename = "requestedId", skip_serializing_if = "Option::is_none", default)]
    pub requested_id: Option<WireRequestedId>,
    /// Service-determined ("how the resource is kept"), and the member `rep<T>` declares that
    /// core.lumen:1133's immutable-envelope list does NOT name — so a reader implementing that list
    /// as a blacklist leaves `/storageClass` writable. Refused on `create`, ignored on `put`.
    #[serde(
        rename = "storageClass",
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "de_storage_class"
    )]
    pub storage_class: Option<String>,
    /// DECLARED FOR THE SAME REASON AS `retired`, and it was the instance I missed: these two were
    /// refused only because `deny_unknown_fields` did not recognise them — **incidentally**, at the
    /// right status for the wrong reason. The day a revision of the spec puts them in the
    /// representation they become KNOWN members and are silently accepted again, which is exactly
    /// the trap `retired` is declared to avoid. I diagnosed the class and guarded one member of it.
    ///
    /// Never read into the trait body; `do_create` faults on all three because they are
    /// service-managed. Typed as raw JSON because nothing here interprets them.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub provenance: Option<Box<RawValue>>,
    #[serde(rename = "createdAt", skip_serializing_if = "Option::is_none", default)]
    pub created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub authority: Option<WireResourceId>,
    #[serde(rename = "type")]
    pub r#type: String,
    pub body: Box<RawValue>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub metadata: Option<Box<RawValue>>,
}

impl WireCreateBody {
    pub fn from_trait(b: &p::CreateBody) -> Self {
        Self {
            // Never emitted by this client: a write cannot set any of the five.
            retired: None,
            id: None,
            // Nor a proposal: that is made by the caller of `create`, not reconstructed from a
            // trait body that has already been admitted.
            requested_id: None,
            storage_class: None,
            provenance: None,
            created_at: None,
            authority: b.authority.as_ref().map(WireResourceId::from_authority),
            r#type: b.r#type.0.to_string(),
            body: raw_to_value(&b.body),
            metadata: opt_raw_to_value(&b.metadata),
        }
    }
    pub fn into_trait(self) -> p::CreateBody {
        p::CreateBody {
            authority: self.authority.as_ref().map(|a| a.to_trait()),
            r#type: p::Kind(Arc::from(self.r#type.as_str())),
            body: value_to_raw(&self.body),
            metadata: self.metadata.as_deref().map(value_to_raw),
        }
    }
}

// ---- the write Envelope — the ONE place an envelope appears on a write -----------

/// The OPTIONAL, advertised body-form spill (`POST /{id}/-/{put|patch|delete}`, media type
/// `application/vnd.bdp.envelope+json`). It exists only for a guard too large for the URL budget,
/// and it is the ONE place a write carries an envelope around its payload. For `put` it carries the
/// FULL representation, never a bare body. The `If-Match`/`If-None-Match` guards keep riding their
/// headers even here — only `precondition` spills.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireEnvelope {
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub precondition: Option<Box<RawValue>>,
    /// `put` only — the full representation.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub representation: Option<WireCreateBody>,
    /// `patch` only — the JSON Patch.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub patch: Option<Box<RawValue>>,
}

/// `application/vnd.bdp.envelope+json` — the body-form spill media type.
pub const ENVELOPE_MEDIA_TYPE: &str = "application/vnd.bdp.envelope+json";
/// `application/json-patch+json` — REQUIRED for a direct `patch`; another type faults 415, so RFC
/// 7396 merge-patch is never silently applied.
pub const JSON_PATCH_MEDIA_TYPE: &str = "application/json-patch+json";

// ---- ServiceDescriptor — the discovery signpost (GET /) -------------------------

/// A thin signpost: the protocol version and typed links to the rest. The fixed PATHS are
/// load-bearing; these links are the optional convenience that mirrors them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireServiceDescriptor {
    /// `version`, NOT `bdp` — rc2 `ServiceDescriptor` (L1583): "The BDP protocol version this
    /// scope speaks — a full SemVer; negotiation reads `major.minor.patch`." This field was named
    /// `bdp`, which no revision of the spec has ever called it.
    pub version: String,
    /// The exact spec commit/tag this scope was built against — diagnostic only, never used for
    /// compatibility. rc2 gives build provenance a home, so it does not have to ride in `version`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub base: Option<String>,
    /// A NAMED-FIELD OBJECT, not an RFC 8288 `{rel, href}` array. The array form is the `Link`
    /// HEADER mirror and only that (rc2 `ServiceLinks`, and D.6 lists `Link` among the reply
    /// headers). This body carried the header's shape, which is the kind of divergence that reads
    /// as correct because the data is all present and the relation names are right — only the
    /// container was wrong, and a client decoding `links.serviceMeta` found an array.
    pub links: WireServiceLinks,
}

/// rc2 `ServiceLinks`. "A relation's absence means the service does not offer it", so every field
/// is optional and omitted rather than emitted empty.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WireServiceLinks {
    #[serde(rename = "serviceDesc", skip_serializing_if = "Option::is_none", default)]
    pub service_desc: Option<String>,
    #[serde(rename = "serviceMeta", skip_serializing_if = "Option::is_none", default)]
    pub service_meta: Option<String>,
    #[serde(rename = "serviceDoc", skip_serializing_if = "Option::is_none", default)]
    pub service_doc: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub changes: Option<String>,
}

/// One RFC 8288 link — for the `Link` HEADER mirror only, never for the descriptor body.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireLink {
    pub rel: String,
    pub href: String,
}

/// The relation names D.2 fixes. `service-desc` and `service-meta` are the RFC 8631 registered
/// relations; the changefeed uses the BDP extension relation, never a bare `changes` token.
pub const REL_SERVICE_DESC: &str = "service-desc";
pub const REL_SERVICE_META: &str = "service-meta";
pub const REL_CHANGES: &str = "tag:bdp.dev,2026:rel/changes";

// ---- Filter — the flat-AND grammar, on the query string -------------------------
// `list.where` and the `precondition` write guard are the SAME grammar (0.2.3 renamed `ListFilter`
// to `Filter` for exactly this reason), so one lowering serves both: URL-encoded JSON in a query
// parameter. Encoding it once here is what keeps the read filter and the state guard from drifting.

/// `core.lumen#TypeRef`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireTypeRef {
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub authority: Option<WireResourceId>,
    pub r#type: String,
}

// An unknown member is refused: dropping one could widen the filter.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub enum WireCondition {
    #[serde(rename = "compare")]
    Compare { field: Vec<String>, op: String, value: serde_json::Value },
    #[serde(rename = "matches")]
    Matches { field: Vec<String>, pattern: String, using: String },
    #[serde(rename = "has")]
    Has { field: Vec<String> },
    #[serde(rename = "missing")]
    Missing { field: Vec<String> },
    #[serde(rename = "contains")]
    Contains { field: Vec<String>, value: serde_json::Value },
    #[serde(rename = "contains-any")]
    ContainsAny { field: Vec<String>, values: Vec<serde_json::Value> },
    #[serde(rename = "excludes")]
    Excludes { field: Vec<String>, value: serde_json::Value },
    #[serde(rename = "is-type")]
    IsType {
        r#type: WireTypeRef,
        /// `"exact"` or `"is-a"`; absent means `"is-a"`.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        r#match: Option<String>,
    },
    #[serde(rename = "not")]
    Not { condition: Box<WireCondition> },
}

fn op_str(op: p::CompareOp) -> &'static str {
    match op {
        p::CompareOp::Eq => "eq",
        p::CompareOp::Ne => "ne",
        p::CompareOp::Lt => "lt",
        p::CompareOp::Le => "le",
        p::CompareOp::Gt => "gt",
        p::CompareOp::Ge => "ge",
        p::CompareOp::In => "in",
    }
}

fn op_from(s: &str) -> Option<p::CompareOp> {
    Some(match s {
        "eq" => p::CompareOp::Eq,
        "ne" => p::CompareOp::Ne,
        "lt" => p::CompareOp::Lt,
        "le" => p::CompareOp::Le,
        "gt" => p::CompareOp::Gt,
        "ge" => p::CompareOp::Ge,
        "in" => p::CompareOp::In,
        _ => return None,
    })
}

fn match_str(m: p::MatchKind) -> &'static str {
    match m {
        p::MatchKind::Substring => "substring",
        p::MatchKind::Glob => "glob",
        p::MatchKind::Regex => "regex",
    }
}

fn match_from(s: &str) -> Option<p::MatchKind> {
    Some(match s {
        "substring" => p::MatchKind::Substring,
        "glob" => p::MatchKind::Glob,
        "regex" => p::MatchKind::Regex,
        _ => return None,
    })
}

impl WireCondition {
    pub fn from_trait(c: &p::ListCondition) -> Self {
        use p::ListCondition as C;
        let f = |fp: &p::FieldPath| fp.0.clone();
        match c {
            C::Compare { field, op, value } => WireCondition::Compare {
                field: f(field),
                op: op_str(*op).to_string(),
                value: raw_to_json(value),
            },
            C::Matches { field, pattern, using } => WireCondition::Matches {
                field: f(field),
                pattern: pattern.clone(),
                using: match_str(*using).to_string(),
            },
            C::Has { field } => WireCondition::Has { field: f(field) },
            C::Missing { field } => WireCondition::Missing { field: f(field) },
            C::Contains { field, value } => {
                WireCondition::Contains { field: f(field), value: raw_to_json(value) }
            }
            C::ContainsAny { field, values } => WireCondition::ContainsAny {
                field: f(field),
                values: values.iter().map(raw_to_json).collect(),
            },
            C::Excludes { field, value } => {
                WireCondition::Excludes { field: f(field), value: raw_to_json(value) }
            }
            C::IsType { r#type, r#match } => WireCondition::IsType {
                r#type: WireTypeRef {
                    authority: r#type.authority.as_ref().map(WireResourceId::from_authority),
                    r#type: r#type.r#type.0.clone(),
                },
                r#match: Some(
                    match r#match {
                        p::TypeMatch::Exact => "exact",
                        p::TypeMatch::IsA => "is-a",
                    }
                    .to_string(),
                ),
            },
            C::Not { condition } => {
                WireCondition::Not { condition: Box::new(WireCondition::from_trait(condition)) }
            }
            // No wire form: whoever receives the condition resolves it against their own URL.
            C::ServedFrom { condition, .. } => WireCondition::from_trait(condition),
        }
    }

    /// `None` for a condition this crate cannot represent faithfully — dropped rather than
    /// mis-encoded, since a silently-weakened filter would return rows the caller excluded.
    pub fn into_trait(self) -> Option<p::ListCondition> {
        use p::ListCondition as C;
        let fp = p::FieldPath;
        Some(match self {
            WireCondition::Compare { field, op, value } => {
                let op = op_from(&op)?;
                // `in` tests membership of a set, so its value is an array.
                if op == p::CompareOp::In && !value.is_array() {
                    return None;
                }
                C::Compare { field: fp(field), op, value: json_to_raw(&value) }
            }
            WireCondition::Matches { field, pattern, using } => C::Matches {
                field: fp(field),
                pattern,
                using: match_from(&using)?,
            },
            WireCondition::Has { field } => C::Has { field: fp(field) },
            WireCondition::Missing { field } => C::Missing { field: fp(field) },
            WireCondition::Contains { field, value } => {
                C::Contains { field: fp(field), value: json_to_raw(&value) }
            }
            WireCondition::ContainsAny { field, values } => C::ContainsAny {
                field: fp(field),
                values: values.iter().map(json_to_raw).collect(),
            },
            WireCondition::Excludes { field, value } => {
                C::Excludes { field: fp(field), value: json_to_raw(&value) }
            }
            WireCondition::IsType { r#type, r#match } => C::IsType {
                r#type: p::TypeRef {
                    authority: r#type.authority.as_ref().map(WireResourceId::to_trait),
                    r#type: p::RelativeId(r#type.r#type),
                },
                r#match: match r#match.as_deref() {
                    None | Some("is-a") => p::TypeMatch::IsA,
                    Some("exact") => p::TypeMatch::Exact,
                    Some(_) => return None,
                },
            },
            WireCondition::Not { condition } => {
                C::Not { condition: Box::new(condition.into_trait()?) }
            }
        })
    }
}

/// Encode a `Filter` as the compact JSON that rides a query parameter (`?where=`, `?precondition=`).
/// The caller percent-encodes it.
pub fn filter_to_json(f: &p::Filter) -> String {
    let wire: Vec<WireCondition> = f.0.iter().map(WireCondition::from_trait).collect();
    serde_json::to_string(&wire).unwrap_or_else(|_| "[]".to_string())
}

/// Decode a query parameter back to a `Filter`. A condition this crate cannot represent makes the
/// whole decode fail rather than silently widen the filter.
pub fn filter_from_json(s: &str) -> Result<p::Filter, String> {
    let wire: Vec<WireCondition> =
        serde_json::from_str(s).map_err(|e| format!("filter is not valid: {e}"))?;
    let mut out = Vec::with_capacity(wire.len());
    for c in wire {
        match c.into_trait() {
            Some(cond) => out.push(cond),
            None => return Err("filter carries a condition this peer cannot represent".into()),
        }
    }
    Ok(p::Filter(out))
}

// ---- BDP-* protocol-meta headers (D.5 / D.6) ------------------------------------
// The body is the value alone; the context rides in the headers. One header per member, each at
// most once, hyphens never underscores.

pub fn protocol_to_headers(meta: &p::ProtocolMeta) -> Vec<(String, String)> {
    let mut h = Vec::new();
    // D.6: the resource's Rev is a STRONG entity-tag, double-quoted, so `If-Match: "<Rev>"` is a
    // conformant ETag check. A `rev` IS an ETag by construction (opaque, equality-only), which is
    // why there is no BDP-Rev beside it.
    if let Some(rev) = &meta.rev {
        h.push(("ETag".into(), format!("\"{}\"", rev.0)));
    }
    if let Some(head) = meta.head {
        h.push(("BDP-Head".into(), head.to_string()));
    }
    if let Some(txn) = &meta.transaction {
        h.push(("BDP-Transaction".into(), txn.0.to_string()));
    }
    // base64url (no padding): the same encoding works in the header and in `?after=`.
    if let Some(cur) = &meta.cursor {
        h.push(("BDP-Cursor".into(), crate::http::b64url_encode(&cur.0)));
    }
    // One `BDP-Warning` line per warning (HTTP multi-value; no comma ambiguity).
    for w in &meta.warnings {
        h.push(("BDP-Warning".into(), format!("{}: {}", w.code, w.detail)));
    }
    h
}

pub fn protocol_from_headers(resp: &crate::http::HttpResponse) -> p::ProtocolMeta {
    let mut m = p::ProtocolMeta::default();
    if let Some(v) = resp.header_value("etag") {
        m.rev = Some(p::Rev(Arc::from(v.trim_matches('"'))));
    }
    if let Some(v) = resp.header_value("bdp-head") {
        m.head = v.parse().ok();
    }
    if let Some(v) = resp.header_value("bdp-transaction") {
        m.transaction = Some(p::Transaction(Arc::from(v)));
    }
    if let Some(v) = resp.header_value("bdp-cursor") {
        // NO ERROR CHANNEL HERE, so a malformed cursor header degrades to `None` — "there is no
        // resumable position" — rather than to a WRONG position, which is what the old lenient
        // decoder produced. `head` directly above already degrades the same way (`.parse().ok()`).
        // A caller that cannot resume stops; a caller handed a corrupted cursor walks off somewhere.
        m.cursor = crate::http::b64url_decode(v).map(|raw| p::Cursor(Bytes::from(raw)));
    }
    m.warnings = resp
        .header_values("bdp-warning")
        .into_iter()
        .map(|s| {
            let (code, detail) = s.split_once(": ").unwrap_or((s, ""));
            p::Warning { code: code.to_string(), detail: detail.to_string() }
        })
        .collect();
    m
}

// ---- Problem (RFC 9457) ---------------------------------------------------------

/// The problem-type URI for a BDP problem code (D.9): one stable `tag:` URI per code. A `tag:` URI
/// (RFC 4151) identifies without being dereferenceable, which RFC 9457 §3.1.1 permits — so this is
/// NOT an `https://` URL that would imply a fetchable document.
pub fn problem_type_uri(code: &str) -> String {
    format!("tag:bdp.dev,2026:problem/{code}")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireProblem {
    /// The stable problem-type URI (RFC 9457 standard member).
    pub r#type: String,
    pub title: String,
    pub status: u16,
    /// BDP EXTENSION member — the machine-readable code a client branches on.
    pub code: String,
    /// BDP EXTENSION member.
    pub retry: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub detail: Option<String>,
    // Further extension members, populated per problem type so a client can branch on the general
    // `code` yet still see the specifics instead of parsing prose out of `detail`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub capability: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub limit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub constraint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub property: Option<String>,
    #[serde(rename = "conflictsWith", skip_serializing_if = "Option::is_none", default)]
    pub conflicts_with: Option<String>,
    /// For `revision-mismatch`: the revision the request expected.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub expected: Option<String>,
    /// For `revision-mismatch`: the revision actually current, when there is one.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub found: Option<String>,
    /// For `resource-erased`: the tombstone revision the id was retired at.
    ///
    /// `expected`/`found`/`revision` are structured for a reason the wire port made plain: a client
    /// that has to recover them by parsing `detail` cannot, so it reconstructs the error with the
    /// fields empty and the peer sees a LESS informative fault than the server raised. That is a
    /// silent Direct-vs-Protocol divergence, which is exactly what this binding exists to rule out.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub revision: Option<String>,
    /// Every OTHER extension member (RFC 9457 §3.2; core.lumen#Problem is open, `...: any`).
    ///
    /// Added for the v0 bridge: a tunnelled `bd serve` fault rides as the member `v0`
    /// ([`p::BdpError::Upstream`]), and a reader has to keep it to recover the exact v0 code. On
    /// the way IN this also keeps any member a peer sent that the fields above do not name, where
    /// it used to be dropped.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extensions: serde_json::Map<String, serde_json::Value>,
}

impl WireProblem {
    /// A Problem with just a code and detail — for faults raised by the binding itself (a bad route,
    /// a wrong media type) rather than by a scope.
    pub fn of(status: u16, code: &str, title: &str, detail: Option<String>) -> Self {
        Self {
            r#type: problem_type_uri(code),
            title: title.to_string(),
            status,
            code: code.to_string(),
            retry: "never".to_string(),
            detail,
            capability: None,
            limit: None,
            constraint: None,
            property: None,
            conflicts_with: None,
            expected: None,
            found: None,
            revision: None,
            extensions: serde_json::Map::new(),
        }
    }

    /// Map a `BdpError` to its (HTTP status, Problem body) per D.8/D.9. Every code here is from the
    /// closed D.9 vocabulary — the pre-0.2.3 ad-hoc spellings (`not-found`, `already-exists`,
    /// `erased`, `unprocessable`, `backend`) are gone.
    pub fn from_error(e: &p::BdpError) -> (u16, Self) {
        let mut out;
        let (status, code, title, detail) = match e {
            p::BdpError::NotFound(id) => {
                (404, "resource-not-found", "Resource not found", Some(id_text(id)))
            }
            // 410 Gone for a RETIRED id, distinct from 404 for one never used.
            p::BdpError::Erased { id, at } => {
                out = Self::of(
                    410,
                    "resource-erased",
                    "Resource erased",
                    Some(format!("{} retired at revision {}", id_text(id), at.0)),
                );
                out.revision = Some(at.0.to_string());
                return (410, out);
            }
            // ONE id-taken status for all three claims: a `create` collision, a retired id, and a
            // live alias name — so a client has one id-taken handler.
            p::BdpError::IdentityTaken(id) => {
                (409, "identity-taken", "Identity already taken", Some(id_text(id)))
            }
            p::BdpError::RevisionMismatch { id, expected, found } => {
                out = Self::of(412, "revision-mismatch", "Revision precondition failed", None);
                out.expected = Some(expected.0.to_string());
                out.found = found.as_ref().map(|r| r.0.to_string());
                out.detail = Some(format!(
                    "{}: expected revision {}, found {}",
                    id_text(id),
                    expected.0,
                    found.as_ref().map(|r| r.0.to_string()).unwrap_or_else(|| "none".into())
                ));
                return (412, out);
            }
            p::BdpError::PreconditionFailed { id, detail } => (
                412,
                "precondition-failed",
                "Precondition failed",
                Some(format!("{}: {detail}", id_text(id))),
            ),
            // 413: an over-budget guard where the scope does not advertise the body-form spill.
            p::BdpError::RequestTooLarge { capability, detail } => {
                out = Self::of(413, "request-too-large", "Request too large", Some(detail.clone()));
                out.capability = Some(capability.clone());
                return (413, out);
            }
            p::BdpError::Conflict(c) => {
                // One `validation-failed` code for the declared-constraint family; the specific
                // constraint is a structured discriminator, so a new constraint type rides the same
                // code instead of proliferating codes.
                //
                // 400, NOT 409, SINCE 2026-11-28. Decision 2, and the prose is now MERGED:
                // gastownhall/bdp PR #466 at `bf3b6b67`, on main. It was implemented a few hours
                // earlier against a written relay of the staged text, recorded then as a
                // relay rather than as the owner's own word — under one shared account an author
                // field proves nothing. The authority now rests on the merged clause, so the relay
                // is history rather than grounds. D.8:2103-2106's membership test excludes 422 (a schema violation is not
                // fixed by shrinking) and positively assigns the "well-formed body simply unusable"
                // case to 400; the 409 this answered rested only on D.8:2084-2085's open "also some
                // Problems" slot, which is a slot and not an assignment.
                //
                // Declaration-neutral: `Conflict` is emitted from create/put/patch, which declare
                // [400,409,422], [400,409,410,412,422] and [400,404,409,410,412,415,422] — all
                // carry 400, so no fault row moves and the rc1 wire freeze is untouched.
                //
                // THREE TREES DISAGREED AND THE RULING LANDED WHERE NONE OF THEM SAT: this tree and
                // another subject both answered 409, the TS suite 422. Our two 409s were ONE shared
                // reading implemented twice, which is why "two trees agree" was refused as evidence.
                out = Self::of(400, "validation-failed", "Constraint violation", None);
                let msg = match c {
                    p::ConstraintViolation::Uniqueness { fromprop, to } => {
                        out.constraint = Some("uniqueness".to_string());
                        out.property = Some(fromprop.clone());
                        out.conflicts_with = Some(to.id.0.to_string());

                        format!("property '{fromprop}' value already held by {}", to.id.0)
                    }
                    p::ConstraintViolation::Cycle { family, from, to } => {
                        out.constraint = Some("cycle".to_string());
        
                        format!("cycle in '{family}': {} -> {}", from.id.0, to.id.0)
                    }
                    p::ConstraintViolation::Cardinality { fromprop, detail } => {
                        out.constraint = Some("cardinality".to_string());
                        out.property = Some(fromprop.clone());
                        format!("{fromprop}: {detail}")
                    }
                    p::ConstraintViolation::Fidelity { property, detail } => {
                        out.constraint = Some("fidelity".to_string());
                        out.property = Some(property.clone());
                        format!("{property}: {detail}")
                    }
                };
                out.detail = Some(msg);
                // THE HTTP STATUS AND THE PROBLEM'S OWN `status` MEMBER ARE SET IN TWO PLACES and
                // can disagree. Moving `Self::of(409, …)` to 400 above left this `return (409, …)`
                // behind, and the result served HTTP 409 with a body reading `"status":400` — a
                // self-contradicting Problem. Caught by `roundtrip.rs` asserting the raw response
                // status rather than the body's claim about itself, which is exactly why that test
                // reads the response and not the envelope.
                return (400, out);
            }
            // 400, NOT 422. Ruled 2026-11-23, on a reading from #432: a malformed or
            // incomplete request body is a MALFORMED request, while 422 is the status core.lumen
            // D.8 describes in its own words as "a request exceeding an advertised capability
            // bound (`limit-exceeded`)". Both codes answering 422 put malformed-request on a
            // status the spec reserves for the other one, distinguishable only by reading `code`.
            //
            // BOTH SENTENCES HERE WERE STALE AND SAID THE OPPOSITE OF THE TREE. D.8 now carries a
            // 400 row naming both codes (core.lumen:2071-2083, "Both `malformed-request` and
            // `invalid-parameter` resolve here"), and `client.rs` maps 400 `invalid-parameter` to
            // `InvalidParameter` — not to `Unprocessable` — discriminating on `code` before the
            // status catch-all. The tolerant `(422, _)` arm stays for a peer still on the old
            // status.
            //
            // THE `param` MEMBER DOES NOT REACH THE WIRE: it is concatenated into `detail` below
            // and `client.rs` rebuilds the error with `param` EMPTY. A round trip therefore loses
            // the structured field and keeps only the prose. Carried as a question —
            // giving the Problem a `param` member would be a wire change, and the core wire is
            // frozen at bdp-core-0.2.3-rc1.
            p::BdpError::InvalidParameter { param, detail } => (
                400,
                "invalid-parameter",
                "Invalid parameter",
                Some(format!("{param}: {detail}")),
            ),
            p::BdpError::Unprocessable(m) => {
                (400, "malformed-request", "Malformed request", Some(m.clone()))
            }
            // An advertised op, a request past its advertised bounds: a REJECTION the client fixes
            // by adjusting the request. Distinct from `capability-not-supported` (not advertised)
            // and from `malformed-request` (not over-bound).
            //
            // 400, NOT 422 — gastownhall/bdp#469 (ACK'd 2026-11-28) drops 422 from the
            // fault surface entirely: *"exceeding the bound declines `400` (`invalid-parameter`),
            // the same status as requesting a BOOLEAN capability advertised `false` — the fault
            // surface does not split them by status"*. The CODE is unchanged: `push`/`import` still
            // say `limit-exceeded` (`400`) in their own normative lines, so a numeric bound keeps
            // its advisory code and only the status moves. A client that discriminated the
            // over-bound case by STATUS must now read `code`, which is what every other 400 in this
            // surface already required.
            //
            // This was the LAST 422 this binding emitted, so after it there is no 422 producer
            // here at all — `http.rs`'s reason-phrase table keeps its row because that table maps
            // statuses generally and is not a declaration that this binding emits one.
            p::BdpError::LimitExceeded { capability, limit, detail } => {
                out = Self::of(400, "limit-exceeded", "Request exceeds advertised limits", Some(detail.clone()));
                out.capability = Some(capability.clone());
                out.limit = Some(limit.clone());
                return (400, out);
            }
            p::BdpError::CursorExpired(_) => {
                (410, "cursor-expired", "Cursor expired", None)
            }
            p::BdpError::Backend(m) => {
                (503, "temporarily-unavailable", "Service temporarily unavailable", Some(m.clone()))
            }
            // A fronted service's fault (the v0 bridge). The code was chosen by the producer's
            // table; the census below checks every code that table can emit. The upstream problem
            // is carried verbatim, never re-shaped.
            p::BdpError::Upstream { status, code, title, detail, extensions } => {
                out = Self::of(*status, code, title, detail.clone());
                // Merged member by member. A name this struct already carries as a field (`code`,
                // `status`, …) is skipped, so an extension can never shadow the Core members the
                // census checks — serde's `flatten` would otherwise emit the key twice.
                if let serde_json::Value::Object(m) = raw_to_json(extensions) {
                    for (k, v) in m {
                        if !PROBLEM_MEMBERS.contains(&k.as_str()) {
                            out.extensions.insert(k, v);
                        }
                    }
                }
                return (*status, out);
            }
        };
        (status, Self::of(status, code, title, detail))
    }
}

/// The member names `WireProblem` carries as named fields. An `Upstream` extension of one of these
/// names is dropped, never merged.
const PROBLEM_MEMBERS: [&str; 15] = [
    "type", "title", "status", "code", "retry", "detail", "instance", "capability", "limit",
    "constraint", "property", "conflictsWith", "expected", "found", "revision",
];

fn id_text(id: &p::ResourceId) -> String {
    match &id.rev {
        Some(r) => format!("{}@{}", id.id.0, r.0),
        None => id.id.0.to_string(),
    }
}

// ---- Capabilities (discovery: GET /sys/capabilities) ----------------------------
// Externally tagged, lowercase op keys. Mirrors `bdp_primitives::PrimitiveCapabilities` so a server
// advertises its scope's REAL `capabilities()` and a `RemoteScope` can PROXY them. The wire must
// carry the advertised set faithfully — including the scope-wide markers, else an unversioned
// scope's unpinned refs look pinned to the client.
// `PrimitiveCapabilities` is `#[non_exhaustive]`: an unknown future variant has no wire arm and is
// DROPPED (`from_trait` returns `None`) rather than mis-encoded.

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum WireCapability {
    // The primitive is `show` on the wire; the Rust names keep `Get`.
    #[serde(rename = "show")]
    Get { #[serde(default)] selector: bool },
    #[serde(rename = "resolve")]
    Resolve {
        #[serde(default)] selector: bool,
        #[serde(rename = "maxBatch", skip_serializing_if = "Option::is_none", default)] max_batch: Option<u32>,
    },
    // The primitive is `enumerate` on the wire; the Rust names keep `List`.
    #[serde(rename = "enumerate")]
    List {
        #[serde(default)] conditions: Vec<String>,
        #[serde(default)] selector: bool,
        #[serde(default)] sort: bool,
        #[serde(rename = "maxLimit", skip_serializing_if = "Option::is_none", default)] max_limit: Option<u32>,
    },
    #[serde(rename = "changes")]
    Changes { #[serde(default)] sse: bool, #[serde(default)] jsonl: bool, #[serde(default)] filter: bool, #[serde(default)] selector: bool },
    #[serde(rename = "pull")]
    Pull { #[serde(default)] sse: bool, #[serde(default)] jsonl: bool, #[serde(default)] filter: bool, #[serde(default)] selector: bool },
    #[serde(rename = "export")]
    Export { #[serde(default)] revisions: bool, #[serde(default)] selector: bool },
    #[serde(rename = "create")]
    Create {
        #[serde(rename = "serverAllocatesId", default)] server_allocates_id: bool,
        #[serde(rename = "clientProposedId", default)] client_proposed_id: bool,
        /// #470 C3. `default` so a peer that predates the ruling and omits it reads as `false`,
        /// which is also the conformant "MAY ignore the header" answer — an older peer is read as
        /// not advertising rather than as malformed.
        #[serde(rename = "idempotencyKey", default)] idempotency_key: bool,
    },
    // The 0.2.3 guards, advertised per write op: `ifMatch` = ifRevision, `ifNoneMatch` = ifAbsent
    // (put only), `precondition` = the Filter state guard, `bodyFormSpill` = the optional body-form
    // for an over-budget guard.
    #[serde(rename = "put")]
    Put {
        #[serde(rename = "ifRevision", default)] if_match: bool,
        #[serde(rename = "ifAbsent", default)] if_none_match: bool,
        #[serde(default)] precondition: bool,
        // Required by the spec and always served; defaulted so an older peer still parses.
        #[serde(default)] revive: bool,
    },
    #[serde(rename = "patch")]
    Patch {
        #[serde(rename = "ifRevision", default)] if_match: bool,
        #[serde(default)] precondition: bool,
    },
    #[serde(rename = "delete")]
    Delete {
        #[serde(rename = "ifRevision", default)] if_match: bool,
        #[serde(default)] precondition: bool,
    },
    #[serde(rename = "apply")]
    Apply {
        #[serde(rename = "maxWrites", skip_serializing_if = "Option::is_none", default)] max_writes: Option<u32>,
        #[serde(default)] acyclicity: bool,
    },
    #[serde(rename = "import")]
    Import {
        #[serde(rename = "historyRestore", default)] history_restore: bool,
        #[serde(skip_serializing_if = "Option::is_none", default)] window: Option<u32>,
    },
    /// `core.lumen#RevisionsCaps` — `{ selector: bool }`; `selector` (whether a `select` projection
    /// is honoured on `revisions`) is REQUIRED since main `a4b7871b`, where rc1's empty `{ }` gained
    /// the field.
    #[serde(rename = "revisions")]
    Revisions {
        selector: bool,
    },
    #[serde(rename = "push")]
    Push {
        #[serde(rename = "maxBatch", skip_serializing_if = "Option::is_none", default)] max_batch: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none", default)] window: Option<u32>,
    },
    #[serde(rename = "evaluate")]
    Evaluate {
        #[serde(rename = "bdpAst", default)] bdp_ast: bool,
        #[serde(rename = "bdpText", default)] bdp_text: bool,
        #[serde(rename = "lumenAst", default)] lumen_ast: bool,
        #[serde(rename = "lumenText", default)] lumen_text: bool,
        #[serde(rename = "stgSpecific", default)] stg_specific: bool,
    },
    #[serde(rename = "call")]
    // core.lumen#CallCaps is an empty record: presence is the whole advertisement.
    Call {},
}

fn condition_to_str(c: &p::ConditionKind) -> &'static str {
    use p::ConditionKind as K;
    match c {
        K::Compare => "compare",
        K::Matches => "matches",
        K::Has => "has",
        K::Missing => "missing",
        K::Contains => "contains",
        K::ContainsAny => "contains-any",
        K::Excludes => "excludes",
        K::IsType => "is-type",
        K::Not => "not",
    }
}

fn condition_from_str(s: &str) -> Option<p::ConditionKind> {
    use p::ConditionKind as K;
    Some(match s {
        "compare" => K::Compare,
        "matches" => K::Matches,
        "has" => K::Has,
        "missing" => K::Missing,
        "contains" => K::Contains,
        "contains-any" => K::ContainsAny,
        "excludes" => K::Excludes,
        "is-type" => K::IsType,
        "not" => K::Not,
        _ => return None, // an unknown condition kind: drop it rather than invent one
    })
}

impl WireCapability {
    /// `None` for an unknown (`#[non_exhaustive]`) future variant this crate hasn't learned.
    pub fn from_trait(c: &p::PrimitiveCapabilities) -> Option<Self> {
        use p::PrimitiveCapabilities as C;
        Some(match c {
            C::Get(g) => WireCapability::Get { selector: g.selector },
            C::Resolve(r) => WireCapability::Resolve { selector: r.selector, max_batch: r.max_batch },
            C::List(l) => WireCapability::List {
                conditions: l.conditions.iter().map(|k| condition_to_str(k).to_string()).collect(),
                selector: l.selector,
                sort: l.sort,
                max_limit: l.max_limit,
            },
            // THE REMAP. A ruling, verified against four passages: reading `/sys/changes` IS
            // `pull` (L668 names the changefeed as one of `pull`'s two targets; L975 routes
            // `pull GET /{channel}, e.g. /sys/changes`; L1574 makes `/sys/changes` a Channel
            // resource with `pullSchema = ChangeEvent`; L1628 presents `pull?` for "the changefeed
            // and declared streams"). There is no narrower primitive for it.
            //
            // The TRAIT keeps `Changes` and only the WIRE says `pull` — a mapping, exactly like
            // `if_match` serializing as `ifRevision` in four places, not a vocabulary unification.
            // Unifying the trait would mean a store implementing `pull`, and `pull` returns
            // `Vec<RawJson>`, so its implementer owns the wire encoding of the channel's element
            // type; the stores depend on `bdp-primitives` and `bdp-jsonpatch` only, by design.
            // This framing was accepted, so `CapKind::Changes` stays meaningful for the Direct
            // subjects and nothing retires on the suite's side.
            C::Changes(x) => WireCapability::Pull { sse: x.sse, jsonl: x.jsonl, filter: x.filter, selector: x.selector },
            C::Pull(x) => WireCapability::Pull { sse: x.sse, jsonl: x.jsonl, filter: x.filter, selector: x.selector },
            C::Export(x) => WireCapability::Export { revisions: x.revisions, selector: x.selector },
            C::Create(x) => WireCapability::Create {
                server_allocates_id: x.server_allocates_id,
                client_proposed_id: x.client_proposed_id,
                idempotency_key: x.idempotency_key,
            },
            C::Put(x) => WireCapability::Put {
                if_match: x.if_match,
                if_none_match: x.if_none_match,
                precondition: x.precondition,
                revive: x.revive,
            },
            C::Patch(x) => WireCapability::Patch {
                if_match: x.if_match,
                precondition: x.precondition,
            },
            C::Delete(x) => WireCapability::Delete {
                if_match: x.if_match,
                precondition: x.precondition,
            },
            C::Apply(x) => WireCapability::Apply { max_writes: x.max_writes, acyclicity: x.acyclicity },
            C::Import(x) => WireCapability::Import { history_restore: x.history_restore, window: x.window },
            C::Revisions(x) => WireCapability::Revisions { selector: x.selector },
            C::Push(x) => WireCapability::Push { max_batch: x.max_batch, window: x.window },
            C::Evaluate(x) => WireCapability::Evaluate {
                bdp_ast: x.bdp_ast, bdp_text: x.bdp_text, lumen_ast: x.lumen_ast, lumen_text: x.lumen_text, stg_specific: x.stg_specific,
            },
            C::Call(_) => WireCapability::Call {},
            _ => return None,
        })
    }

    pub fn into_trait(self) -> p::PrimitiveCapabilities {
        use p::*;
        match self {
            WireCapability::Get { selector } => PrimitiveCapabilities::Get(GetCaps { selector }),
            WireCapability::Resolve { selector, max_batch } => PrimitiveCapabilities::Resolve(ResolveCaps { selector, max_batch }),
            WireCapability::List { conditions, selector, sort, max_limit } => PrimitiveCapabilities::List(ListCaps {
                conditions: conditions.iter().filter_map(|s| condition_from_str(s)).collect(),
                selector,
                sort,
                max_limit,
            }),
            WireCapability::Changes { sse, jsonl, filter, selector } => PrimitiveCapabilities::Changes(ChangesCaps { sse, jsonl, filter, selector }),
            WireCapability::Pull { sse, jsonl, filter, selector } => PrimitiveCapabilities::Pull(PullCaps { sse, jsonl, filter, selector }),
            WireCapability::Export { revisions, selector } => {
                PrimitiveCapabilities::Export(ExportCaps { revisions, selector })
            }
            WireCapability::Create { server_allocates_id, client_proposed_id, idempotency_key } => {
                PrimitiveCapabilities::Create(CreateCaps { server_allocates_id, client_proposed_id, idempotency_key })
            }
            WireCapability::Put { if_match, if_none_match, precondition, revive } => {
                PrimitiveCapabilities::Put(PutCaps { if_match, if_none_match, precondition, revive })
            }
            WireCapability::Patch { if_match, precondition } => {
                PrimitiveCapabilities::Patch(PatchCaps { if_match, precondition })
            }
            WireCapability::Delete { if_match, precondition } => {
                PrimitiveCapabilities::Delete(DeleteCaps { if_match, precondition })
            }
            WireCapability::Apply { max_writes, acyclicity } => PrimitiveCapabilities::Apply(ApplyCaps { max_writes, acyclicity }),
            WireCapability::Import { history_restore, window } => PrimitiveCapabilities::Import(ImportCaps { history_restore, window }),
            WireCapability::Revisions { selector } => PrimitiveCapabilities::Revisions(p::RevisionsCaps { selector }),
            WireCapability::Push { max_batch, window } => PrimitiveCapabilities::Push(p::PushCaps { max_batch, window }),
            WireCapability::Evaluate { bdp_ast, bdp_text, lumen_ast, lumen_text, stg_specific } => PrimitiveCapabilities::Evaluate(EvaluateCaps {
                bdp_ast, bdp_text, lumen_ast, lumen_text, stg_specific,
            }),
            WireCapability::Call {} => PrimitiveCapabilities::Call(CallCaps {}),
        }
    }
}

// ---- the capabilities DOCUMENT: two levels, per core.lumen#Capabilities ------------------------
//
// `Capabilities = { core: CoreCapabilities, scope: ScopeCapabilities, packs? }`. The scope level is
// added here because scope-wide TRAITS are not per-primitive capabilities and flattening them into
// one list is what produced the polarity confusion this change removes.
//
// SHAPE GAP, stated rather than silently left: the spec's `core` half is a RECORD keyed by primitive
// (`{get: …, list?: …}`), while this serializes the trait's `Vec<PrimitiveCapabilities>` as a list of
// singleton objects (`[{"get": …}, {"list": …}]`). Re-shaping it is adjacent to this change and was
// not part of it, so the level is added and the core half is left as it was.

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireScopeCapabilities {
    #[serde(rename = "storageClasses")]
    pub storage_classes: Vec<String>,
    /// `"versioned" | "unversioned"` — stated outright, never inferred.
    #[serde(rename = "revisionModel")]
    pub revision_model: String,
    /// `"permanent" | "reusable"` — likewise stated outright. A required field rather than a
    /// capability marker, because it is a guarantee TIER and not a feature: silence would otherwise
    /// have to mean something, and both readings are dangerous.
    #[serde(rename = "idModel")]
    pub id_model: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub aliases: Option<WireAliasCaps>,
    #[serde(rename = "bodyFormSpill", skip_serializing_if = "Option::is_none", default)]
    pub body_form_spill: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireAliasCaps {
    #[serde(default)]
    pub indexed: bool,
}

/// `/sys/capabilities` AS A REPRESENTATION — which is what the spec has always said it is.
///
/// This was emitted as a BARE `{core, scope}` record, and that is not a resource. core.lumen says
/// four times over that this path is read by `get` on a `/sys` bead (:985 "a `get` on a /sys bead",
/// :1633, :1668 "read it by `get` on the well-known `/sys/capabilities` resource", :2028), and
/// bdp#487 pins `get`'s 200 to `Resource`. So the advertisement rides in `body`, under an `id` and
/// a `type`, like every other resource.
///
/// HOW THIS SURVIVED: the server emitted the bare shape and this crate's client PARSED the bare
/// shape, so the pair agreed and every round-trip test and all nine grid subjects were green —
/// including the six that run real capability discovery over a real socket. It took a FOREIGN
/// server (https://bdp.example.com, which serves the rep correctly) to produce a disagreement.
/// Validated after the fix against the spec's own `core.schema.json`.
///
/// Unknown members are IGNORED rather than refused, deliberately: a peer carrying a `storageClass`
/// spelling this crate does not model, or packs it has never heard of, is not a reason to refuse
/// its advertisement — nothing here needs those fields to decide what the peer offers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireCapabilitiesRep {
    pub id: WireResourceId,
    #[serde(rename = "type")]
    pub r#type: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub authority: Option<WireResourceId>,
    pub body: WireCapabilitiesDoc,
}

/// The literal Core type path of the capabilities resource. The authority carries the "core" role,
/// so there is no `core/` prefix.
pub const CAPABILITIES_TYPE: &str = "capabilities";

/// The commit of the spec text this binding is built against (`scripts/spec-pin`).
pub const SPEC_REVISION: &str = "d6acaefb336f4cfee914c91936147a0bf6a28bd6";

/// The `id` of the core authority: the generated core document (bdp#768).
pub const CORE_AUTHORITY_URL: &str =
    "https://github.com/gastownhall/bdp/blob/main/specs/generated/core.md";

/// The core authority, pinned to the spec revision `GET /` reports. A scope writes it wherever it
/// serves a Core type absolutely.
pub fn core_authority() -> WireResourceId {
    WireResourceId {
        scope: Some("uri".to_string()),
        id: CORE_AUTHORITY_URL.to_string(),
        rev: Some(SPEC_REVISION.to_string()),
    }
}

/// The well-known id of the discovery resource, relative to the scope.
pub const CAPABILITIES_ID: &str = "sys/capabilities";

/// The whole advertisement, as `GET /sys/capabilities` returns it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireCapabilitiesDoc {
    /// A RECORD keyed by primitive, not an array of singletons — rc2 `CoreCapabilities`
    /// (L1621–41): `{ get: GetCaps, list?: ListCaps, pull?, create?, put?, patch?, delete?,
    /// revisions?, export?, import?, push? }`, where "a primitive is supported iff its field is
    /// present". This emitted `[{"get":{…}},{"list":{…}}]`, which carries the same information in
    /// the wrong container — so a client reading `core.get` found nothing and had to scan.
    ///
    /// Typed as a map rather than a struct ON PURPOSE: `WireCapability` is externally tagged, so
    /// each variant already serializes as the exact one-key object the record wants, and the
    /// record IS their merge. That reuses all eleven field sets with their renames
    /// (`ifRevision`, `maxLimit`, `historyRestore`…) instead of restating them in a second place
    /// where they could drift. The membership of this record is also per-package, so a closed
    /// struct would be the wrong shape for the pack capabilities that join it later.
    pub core: serde_json::Map<String, serde_json::Value>,
    pub scope: WireScopeCapabilities,
    /// Other packages' capabilities, carried verbatim.
    ///
    /// core.lumen#Capabilities: the advertisement is "partitioned by package (`core` is the base;
    /// other packages advertise their own)". This client understands none of them, and DROPPING
    /// them on a round-trip would be worse than ignoring them — a proxy that re-serves a document
    /// it parsed would silently strip a peer's whole stdlib advertisement. Opaque `Value`, so it
    /// survives without this crate claiming to interpret it.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub packs: Option<serde_json::Value>,
}

impl WireScopeCapabilities {
    pub fn from_trait(sc: &p::ScopeCapabilities) -> Self {
        Self {
            storage_classes: sc.storage_classes.iter().map(|c| storage_class_str(*c).to_string()).collect(),
            revision_model: match sc.revision_model {
                p::RevisionModel::Versioned => "versioned",
                p::RevisionModel::Unversioned => "unversioned",
            }
            .to_string(),
            id_model: match sc.id_model {
                p::IdModel::Permanent => "permanent",
                p::IdModel::Reusable => "reusable",
            }
            .to_string(),
            aliases: sc.aliases.as_ref().map(|a| WireAliasCaps { indexed: a.indexed }),
            body_form_spill: Some(sc.body_form_spill),
        }
    }

    /// `None` when a required field carries a value this peer does not know. A scope-wide guarantee
    /// tier must NOT be guessed: defaulting an unrecognized `idModel` to either value would hand the
    /// caller a guarantee the server never made, which is exactly the failure a required field with
    /// no implicit default exists to prevent.
    pub fn to_trait(&self) -> Option<p::ScopeCapabilities> {
        Some(p::ScopeCapabilities {
            storage_classes: self.storage_classes.iter().filter_map(|s| storage_class_from(s)).collect(),
            revision_model: match self.revision_model.as_str() {
                "versioned" => p::RevisionModel::Versioned,
                "unversioned" => p::RevisionModel::Unversioned,
                _ => return None,
            },
            id_model: match self.id_model.as_str() {
                "permanent" => p::IdModel::Permanent,
                "reusable" => p::IdModel::Reusable,
                _ => return None,
            },
            aliases: self.aliases.as_ref().map(|a| p::AliasCaps { indexed: a.indexed }),
            body_form_spill: self.body_form_spill.unwrap_or(false),
        })
    }
}

/// Encode a scope's advertised capabilities as rc2's `CoreCapabilities` RECORD.
///
/// NOT EVERY KEY THIS CAN EMIT IS IN rc2's RECORD, and that is flagged rather than silently
/// remapped. rc2 defines eleven fields; this binding also advertises `changes` (the `/sys/changes`
/// changefeed), which has no field there because reading that channel IS `pull`. Remapping
/// `changes` → `pull` would be the obvious move and it is NOT taken here: it changes which
/// capability a `RemoteScope` re-advertises (`remote_forwards` matches `Changes`), so it would
/// redden the conformance probe for a reason that has nothing to do with the container shape
/// that was ruled on. Same family as `resolve`/`apply`/`evaluate`/`call` occupying core's vocabulary
/// — one question, owed one ruling, not four local guesses.
/// rc2's `CoreCapabilities` (core.lumen L1623–1641) is a CLOSED record of exactly these eleven
/// fields. Ruled 2026-11-25: a key outside this set is non-conformant in the `core`
/// record, whatever the scope implements.
///
/// Note what the set is NOT. It is not the thirteen core primitives: `call` and `cancel` are
/// primitives whose capability records are PACKAGED rather than core, so they are absent here and
/// correctly so. And `resolve` / `apply` / `evaluate` are not primitives at all — by ruling,
/// resolve is retired by the explicit `sys/aliases` prefix and apply deferred to stdlib `batch`, and
/// `evaluate` is stdlib `eval`/`query`. A scope may still carry those capabilities in the trait;
/// they simply have no home in `core`, and a package-level home does not exist in this binding yet.
///
/// SUPERSEDED FOR `call` (2026-12-06, the v0 bridge): RC3 (`bdp-core-0.2.3-rc3`, commit
/// `36310f14` "advertise call/cancel in CoreCapabilities") moved BOTH into `CoreCapabilities`, so
/// the "packaged" reading above is rc1/rc2 history. `call` is added here because this binding now
/// routes it; `cancel` is NOT, because nothing here offers it and no trait variant can produce it
/// (the producibility check below would rightly fail). Recorded on gastownhall/bdp#671.
pub const CORE_CAPABILITY_FIELDS: [&str; 12] = [
    "show", "enumerate", "pull", "create", "put", "patch", "delete", "revisions", "export", "import",
    "push", "call",
];

/// The hold is LIFTED: `changes` no longer reaches this filter, because `from_trait` now encodes
/// `C::Changes` as the `pull` key. Nothing is held back, so the emitted record is exactly the
/// eleven.
fn is_core_capability_field(key: &str) -> bool {
    CORE_CAPABILITY_FIELDS.contains(&key)
}

pub fn caps_to_wire(caps: &[p::PrimitiveCapabilities]) -> serde_json::Map<String, serde_json::Value> {
    let mut out = serde_json::Map::new();
    for cap in caps {
        let Some(wire) = WireCapability::from_trait(cap) else { continue };
        // An externally tagged variant is exactly `{"<key>": {…}}`, so this lifts the one pair out
        // rather than re-deriving the key from the variant.
        if let Ok(serde_json::Value::Object(one)) = serde_json::to_value(&wire) {
            for (k, v) in one {
                // The record is closed, so a non-core key is DROPPED rather than emitted. The
                // filter sits here, in the producer of the `core` record, so it holds for every
                // caller — the binding's `/sys/capabilities` route, which pre-filters to its
                // routed ops, and `bd caps`, which does not.
                if is_core_capability_field(&k) {
                    out.insert(k, v);
                }
            }
        }
    }
    out
}

/// Decode rc2's `CoreCapabilities` record back to the trait form, re-wrapping each field as the
/// singleton its variant decodes from.
pub fn caps_from_wire(
    wire: serde_json::Map<String, serde_json::Value>,
) -> Vec<p::PrimitiveCapabilities> {
    wire.into_iter()
        .filter_map(|(k, v)| {
            let mut one = serde_json::Map::new();
            one.insert(k, v);
            // An unknown key is DROPPED, not an error: rc2's record is open at the package level
            // (other packages' capabilities join it), so a field this reader does not know is a
            // capability it does not have rather than a malformed document.
            serde_json::from_value::<WireCapability>(serde_json::Value::Object(one)).ok()
        })
        .map(WireCapability::into_trait)
        .collect()
}

// ---- ChangeEvent ----------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireChangeEvent {
    pub ordinal: u64,
    pub at: String,
    pub subject: WireResourceId,
    #[serde(rename = "subjectType", skip_serializing_if = "Option::is_none", default)]
    pub subject_type: Option<String>,
    pub op: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub content: Option<WireChangeContent>,
    pub transaction: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub cause: Option<String>,
    #[serde(rename = "causedBy", skip_serializing_if = "Option::is_none", default)]
    pub caused_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub provenance: Option<WireProvenance>,
}

/// The change payload for an Updated event — the ENCODING axis, orthogonal to lifecycle: a full
/// post-image or a patch delta.
///
/// Written as a struct with an explicit `kind` discriminator rather than a `#[serde(tag = "kind")]`
/// enum, because serde's internal tagging buffers the arm's whole content before dispatching and
/// that buffer cannot reproduce a nested `RawValue` — and `WireRep.body` is one. The buffering is
/// TRANSITIVE, so moving the raw bytes one level down does not escape it. The emitted JSON is
/// byte-identical to the internally-tagged form (`{"kind":"full","representation":{…}}`), which is
/// what the binding actually specifies; only the Rust encoding differs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireChangeContent {
    /// `"full"` | `"patch"`.
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub representation: Option<WireRep>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub patch: Option<serde_json::Value>,
}

impl WireChangeContent {
    fn full(rep: WireRep) -> Self {
        Self { kind: "full".into(), representation: Some(rep), patch: None }
    }
    fn patch(patch: serde_json::Value) -> Self {
        Self { kind: "patch".into(), representation: None, patch: Some(patch) }
    }
}

fn op_to_str(op: p::ChangeOp) -> &'static str {
    match op {
        p::ChangeOp::Create => "created",
        p::ChangeOp::Update => "updated",
        p::ChangeOp::Delete => "deleted",
    }
}

fn op_from_str(s: &str) -> p::ChangeOp {
    match s {
        "created" => p::ChangeOp::Create,
        "deleted" => p::ChangeOp::Delete,
        _ => p::ChangeOp::Update,
    }
}

impl WireChangeEvent {
    /// See [`WireRep::served_from`].
    pub fn served_from(mut self, base: &str) -> Self {
        if let Some(content) = self.content.as_mut() {
            content.representation = content.representation.take().map(|r| r.served_from(base));
        }
        self
    }

    pub fn from_trait(e: &p::ChangeEvent) -> Self {
        Self {
            ordinal: e.ordinal.0,
            at: e.at.0.to_string(),
            subject: WireResourceId::from_trait(&e.subject),
            subject_type: e.subject_kind.as_ref().map(|k| k.0.to_string()),
            op: op_to_str(e.op).to_string(),
            content: e.content.as_ref().map(|c| match c {
                p::ChangeContent::Full { representation } => {
                    WireChangeContent::full(WireRep::from_trait(representation))
                }
                p::ChangeContent::Patch { patch } => WireChangeContent::patch(raw_to_json(&patch.0)),
            }),
            transaction: e.transaction.0.to_string(),
            cause: e.cause.as_ref().map(|c| c.0.to_string()),
            caused_by: e.caused_by.as_ref().map(|c| c.0.to_string()),
            provenance: e.provenance.as_ref().map(WireProvenance::from_trait),
        }
    }

    pub fn into_trait(self) -> p::ChangeEvent {
        p::ChangeEvent {
            ordinal: p::Ordinal(self.ordinal),
            at: p::Timestamp(Arc::from(self.at.as_str())),
            subject: self.subject.to_trait(),
            subject_kind: self.subject_type.as_deref().map(|s| p::Kind(Arc::from(s))),
            op: op_from_str(&self.op),
            // The `kind` discriminator decides the arm; a payload that does not match it is
            // dropped rather than guessed at, since a wrong arm would be read as real content.
            content: self.content.and_then(|c| match (c.kind.as_str(), c.representation, c.patch) {
                ("full", Some(rep), _) => {
                    Some(p::ChangeContent::Full { representation: rep.to_trait() })
                }
                ("patch", _, Some(patch)) => {
                    Some(p::ChangeContent::Patch { patch: p::JsonPatch(json_to_raw(&patch)) })
                }
                _ => None,
            }),
            transaction: p::Transaction(Arc::from(self.transaction.as_str())),
            cause: self.cause.as_deref().map(|c| p::Cause(Arc::from(c))),
            caused_by: self.caused_by.as_deref().map(|c| p::Cause(Arc::from(c))),
            provenance: self.provenance.as_ref().map(|pr| pr.to_trait()),
        }
    }
}

/// `delete` returns a bare `Rev`, and the normative rule is that it lowers to a minimal
/// self-describing object `{"rev": <Rev>}`, NOT a raw JSON string.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireRev {
    pub rev: String,
}

/// `core.lumen#DeleteResult` — the wire body of `delete`, a SUPERSET of the bare `{"rev":…}`
/// (`core.lumen#RevResult`). `rev` is the target's tombstone revision (minted now, or the existing
/// one on an idempotent re-delete); it is ABSENT under `dryRun`, and likewise absent on an
/// `unversioned` scope, which keeps no tombstone revision to report — the empty-string `rev` this
/// path used to emit was neither a `Rev` nor a valid omission. `cascaded` lists the `cascade`-typed
/// structural dependents reaped (empty unless the scope offers `cascade` and the request set it);
/// `dryRun` echoes the request. The `ETag` mirrors `rev`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireDeleteResult {
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub rev: Option<String>,
    pub cascaded: Vec<serde_json::Value>,
    #[serde(rename = "dryRun")]
    pub dry_run: bool,
}

/// rc2's `Page<T>` — the windowed floor every read offers: "one request, one page, nothing held
/// open."
///
/// THE `<T>` IS NOTATIONAL AND DOES NOT REACH THE WIRE (ruled 2026-11-25): the type parameters
/// throughout core.lumen are a notational convention, and the exact schema of the inner payload is
/// GENERIC AT THE PROTOCOL LAYER. Which is why `format` is simply `page` or `jsonl` — the transport
/// selector says how the window is framed and says nothing about what is in it.
///
/// So rc1's `items: [any]` becoming rc2's `items: [T]` is not a wire change, and I had it recorded
/// here as though it were one. The wire shape is and was `{items, cursor, head}`. This struct stays
/// generic in Rust because the ELEMENT type is useful to the compiler, not because the protocol
/// distinguishes `Page<ExportRecord>` from `Page<Resource>` — it does not.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WirePage<T> {
    pub items: Vec<T>,
    /// Where to resume; opaque, base64url as every `Cursor` is. **OMITTED when there is nothing
    /// to resume from** — absence is the head marker, not a null sentinel.
    ///
    /// THIS USED TO SERIALIZE `null`, and the reasoning was recorded here: rc2's `Page` declared
    /// `cursor: Cursor` as REQUIRED while the prose said "null/absent once `head`", so a
    /// present-but-null field was the one reading that satisfied both, where omitting it satisfied
    /// only the prose. That was a defensible reading of a contradiction, and I raised the
    /// contradiction rather than guessing further: under the pinned schema NO final page could
    /// conform, because `null` failed `Cursor`'s `type: "string"` and omission failed requiredness.
    ///
    /// bdp#492 settled it (spec `main` `a3540816`): `cursor?: Cursor`, `required = ["items"]`, and
    /// the description now reads "Present while the stream continues; ABSENT once `head` is
    /// reached". So the ruling went to ABSENCE, and `Cursor` is still `type: "string"` with no null
    /// member — which means the fix landed on THIS side, not in the schema. Dropping the
    /// cross-check's exemption without changing this field would have hidden a real
    /// non-conformance behind a green run.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub cursor: Option<String>,
    /// The channel holding the whole sequence. Carried only on the FIRST answer of `enumerate` or
    /// `revisions`, when values remain beyond `items` or the caller asked for `limit: 0`; it is
    /// read at `/{id}/-/pull`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub channel: Option<WireResourceId>,
    /// Caught up to the live edge? Only a live source says so.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub head: Option<bool>,
}

// ---- import: the acknowledgement -------------------------------------------------

/// The fate of one offered record — `core.lumen#ImportResult`, which the generated schema lowers as
/// a `kind`-DISCRIMINATED union (`discriminator.propertyName = "kind"`), NOT an externally-tagged
/// one. The arms are `{kind:"accepted",ordinal}`, `{kind:"deduped",ordinal}`, the bare string const
/// `"deferred"`, and `{kind:"conflicted",ordinal,reason,id?,revision?}` — lowercase `kind` values,
/// and `deferred` is a STRING, not an object. ImportResult mirrors `PushResult`, which lowers the
/// same way.
///
/// THIS USED TO SERIALIZE EXTERNALLY-TAGGED (`{"Accepted":{ordinal}}`, PascalCase), on a reading of
/// "rc1's union arms" rather than of the generated schema — the lowering the wire must match. The
/// derive round-tripped against itself, so the drift was invisible until a foreign client
/// (`bd`, bdp#815-adjacent) read it against the schema. serde's derive cannot express this shape
/// anyway: one arm is a bare string while the rest are `kind`-tagged objects, so Serialize and
/// Deserialize are hand-written. See the module's `check-output-against-source` discipline — a
/// generator checked only against itself proves nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireImportResult {
    Accepted { ordinal: u64 },
    Deduped { ordinal: u64 },
    Deferred,
    Conflicted {
        ordinal: u64,
        id: Option<WireResourceId>,
        revision: Option<String>,
        reason: String,
    },
}

impl Serialize for WireImportResult {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        match self {
            // `deferred` is a bare string const, not `{kind:"deferred"}` — the schema's one arm with
            // no payload lowers to `{"const":"deferred"}`.
            WireImportResult::Deferred => s.serialize_str("deferred"),
            WireImportResult::Accepted { ordinal } => {
                let mut m = s.serialize_map(Some(2))?;
                m.serialize_entry("kind", "accepted")?;
                m.serialize_entry("ordinal", ordinal)?;
                m.end()
            }
            WireImportResult::Deduped { ordinal } => {
                let mut m = s.serialize_map(Some(2))?;
                m.serialize_entry("kind", "deduped")?;
                m.serialize_entry("ordinal", ordinal)?;
                m.end()
            }
            WireImportResult::Conflicted { ordinal, id, revision, reason } => {
                // `id`/`revision` are context: OMITTED when absent, never sent null (same rule as
                // `WireImportConflict`).
                let n = 3 + id.is_some() as usize + revision.is_some() as usize;
                let mut m = s.serialize_map(Some(n))?;
                m.serialize_entry("kind", "conflicted")?;
                m.serialize_entry("ordinal", ordinal)?;
                if let Some(id) = id {
                    m.serialize_entry("id", id)?;
                }
                if let Some(rev) = revision {
                    m.serialize_entry("revision", rev)?;
                }
                m.serialize_entry("reason", reason)?;
                m.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for WireImportResult {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;
        // The object arms share `kind`; the string arm is handled before them. `untagged` tries the
        // string first, then the `kind`-tagged object.
        #[derive(Deserialize)]
        #[serde(tag = "kind", rename_all = "lowercase")]
        enum Obj {
            Accepted {
                ordinal: u64,
            },
            Deduped {
                ordinal: u64,
            },
            Conflicted {
                ordinal: u64,
                #[serde(default)]
                id: Option<WireResourceId>,
                #[serde(default)]
                revision: Option<String>,
                reason: String,
            },
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Str(String),
            Obj(Obj),
        }
        match Raw::deserialize(d)? {
            Raw::Str(s) if s == "deferred" => Ok(WireImportResult::Deferred),
            Raw::Str(s) => {
                Err(D::Error::custom(format!("unknown ImportResult const `{s}`; expected `deferred`")))
            }
            Raw::Obj(Obj::Accepted { ordinal }) => Ok(WireImportResult::Accepted { ordinal }),
            Raw::Obj(Obj::Deduped { ordinal }) => Ok(WireImportResult::Deduped { ordinal }),
            Raw::Obj(Obj::Conflicted { ordinal, id, revision, reason }) => {
                Ok(WireImportResult::Conflicted { ordinal, id, revision, reason })
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WireImportReport {
    pub imported: u64,
    pub skipped: u64,
    #[serde(default)]
    pub conflicts: Vec<WireImportConflict>,
}

/// Keyed on `ordinal`, with `id`/`revision` as context (ruled 2026-11-26). Both context members
/// are omitted when absent rather than sent null: a record malformed before its id could be read
/// has no id to report, and only a history restore carries a revision.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireImportConflict {
    pub ordinal: u64,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub id: Option<WireResourceId>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub revision: Option<String>,
    pub reason: String,
}

/// `core.lumen#ImportAck`. `retryAfter` and `complete` are omitted when absent/false, per rc1's
/// `retryAfter?` / `complete?`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireImportAck {
    #[serde(rename = "acceptedThrough")]
    pub accepted_through: u64,
    pub credit: u64,
    #[serde(rename = "retryAfter", skip_serializing_if = "Option::is_none", default)]
    pub retry_after: Option<u64>,
    pub results: Vec<WireImportResult>,
    #[serde(skip_serializing_if = "std::ops::Not::not", default)]
    pub complete: bool,
    pub tallies: WireImportReport,
}

impl WireImportAck {
    pub fn from_trait(a: &p::ImportAck) -> Self {
        Self {
            accepted_through: a.accepted_through.0,
            credit: a.credit,
            retry_after: a.retry_after,
            results: a.results.iter().map(WireImportResult::from_trait).collect(),
            complete: a.complete,
            tallies: WireImportReport {
                imported: a.tallies.imported,
                skipped: a.tallies.skipped,
                conflicts: a
                    .tallies
                    .conflicts
                    .iter()
                    .map(|c| WireImportConflict {
                        ordinal: c.ordinal.0,
                        id: c.id.as_ref().map(WireResourceId::from_trait),
                        revision: c.revision.as_ref().map(|r| r.0.to_string()),
                        reason: c.reason.clone(),
                    })
                    .collect(),
            },
        }
    }

    pub fn into_trait(self) -> p::ImportAck {
        p::ImportAck {
            accepted_through: p::Ordinal(self.accepted_through),
            credit: self.credit,
            retry_after: self.retry_after,
            results: self.results.into_iter().map(WireImportResult::into_trait).collect(),
            complete: self.complete,
            tallies: p::ImportReport {
                imported: self.tallies.imported,
                skipped: self.tallies.skipped,
                conflicts: self
                    .tallies
                    .conflicts
                    .into_iter()
                    .map(|c| p::ImportConflict {
                        ordinal: p::Ordinal(c.ordinal),
                        id: c.id.map(|i| i.to_trait()),
                        revision: c.revision.map(|r| p::Rev(std::sync::Arc::from(r.as_str()))),
                        reason: c.reason,
                    })
                    .collect(),
            },
        }
    }
}

#[cfg(test)]
mod import_conflict_tests {
    use super::*;

    fn rid(id: &str) -> p::ResourceId {
        p::ResourceId::head(p::Scope::This, p::Id(std::sync::Arc::from(id)))
    }

    /// THE TWO SHAPES THE OLD KEY COULD NOT REPRESENT, which is why `ordinal` is the key
    /// (ruled 2026-11-26) and `id`/`revision` are context.
    ///
    /// `ImportConflict` was `{ id, reason }`. That cannot express a record malformed before its id
    /// could be read, and it cannot express two failures at one id — it has no coordinate to tell
    /// them apart, so a conflict list keyed on id silently collapses them. Both are asserted here
    /// because both are unrepresentable under the old type: this is the red half of the change,
    /// written so the reason for the key survives the change itself.
    /// THE PROSE TIE, MADE DETECTABLE. main `#459` gives `ImportReport.conflicts` and
    /// `ImportResult.Conflicted` the same four members, and ties them with a NORMATIVE LINE rather
    /// than a type reference, because Lumen union arms have no type-ref form.
    ///
    /// A coupling held by prose is a coupling that can drift silently — and this exact pair already
    /// drifted once, which is the whole reason for the re-key: `conflicts` was `{ id, reason }`
    /// while `Conflicted` was `{ ordinal, reason }`, two shapes for one concept that nobody had to
    /// reconcile. So this asserts the member sets AGREE on the wire. It cannot dedup the spec; it
    /// can fail the moment the spec's prose tie stops holding, which is the next best thing.
    ///
    /// THE TRIGGER I WROTE HERE HAS BEEN ANSWERED, so this paragraph is rewritten rather than
    /// left predicting. By ruling (2026-11-27): **Lumen has no blessed type-reference arm
    /// today**, so the inline arm plus the normative tie IS the blessed form and `#459` stands as
    /// authored. The two-struct-plus-equality design is therefore not an interim measure — it is
    /// the right shape indefinitely.
    ///
    /// The distinction that settles why is better than the rule I argued:
    /// collapsing the two DOWNSTREAM hides a coupling that has already drifted, while making them
    /// one definition UPSTREAM would eliminate it. Prevention where you own the definition;
    /// detection where you only mirror it. The grammar denies prevention, so detection is the job.
    ///
    /// A future flattening arm (`Conflicted is ImportConflict`, keeping the `kind` discriminant) is
    /// sketched but not normative and needs a §6.5 ACK. It is **wire-preserving**, so even
    /// when it lands this assertion stays true and this test stays valid; only its REASON would
    /// weaken, from "the spec ties them in prose" to "my own two structs must agree". Rewrite that
    /// sentence then; do not delete the test.
    #[test]
    fn conflicted_and_importconflict_carry_the_same_members_on_the_wire() {
        let keys = |v: serde_json::Value| -> Vec<String> {
            let mut k: Vec<String> = v.as_object().expect("an object").keys().cloned().collect();
            k.sort();
            k
        };

        let conflict = WireImportConflict {
            ordinal: 7,
            id: Some(WireResourceId::from_trait(&rid("a"))),
            revision: Some("r1".into()),
            reason: "because".into(),
        };
        let arm = WireImportResult::Conflicted {
            ordinal: 7,
            id: Some(WireResourceId::from_trait(&rid("a"))),
            revision: Some("r1".into()),
            reason: "because".into(),
        };

        // The arm is `kind`-tagged and FLAT (not externally tagged): its members sit beside the
        // `kind` discriminant, so strip `kind` before comparing against `ImportConflict`.
        let without_kind = |v: &serde_json::Value| -> Vec<String> {
            let mut k: Vec<String> =
                v.as_object().expect("a `kind`-tagged object").keys().filter(|k| *k != "kind").cloned().collect();
            k.sort();
            k
        };
        let arm_json = serde_json::to_value(&arm).unwrap();
        assert_eq!(
            arm_json.get("kind").and_then(|v| v.as_str()),
            Some("conflicted"),
            "the conflicted arm carries the kind discriminant: {arm_json}"
        );

        assert_eq!(
            keys(serde_json::to_value(&conflict).unwrap()),
            without_kind(&arm_json),
            "`ImportConflict` and `ImportResult::Conflicted` must agree member-for-member (beside \
             the `kind` discriminant); the spec ties them in prose, so this is the only place the \
             tie can be checked"
        );

        // and both omit absent context rather than sending null, so the agreement holds in the
        // shape that actually travels for a malformed record
        let bare_conflict = WireImportConflict { ordinal: 1, id: None, revision: None, reason: "x".into() };
        let bare_arm = WireImportResult::Conflicted { ordinal: 1, id: None, revision: None, reason: "x".into() };
        let bare_arm_json = serde_json::to_value(&bare_arm).unwrap();
        assert_eq!(keys(serde_json::to_value(&bare_conflict).unwrap()), without_kind(&bare_arm_json));
        assert_eq!(without_kind(&bare_arm_json), vec!["ordinal".to_string(), "reason".to_string()],
            "absent context is omitted on both: {bare_arm_json}");
        assert!(!bare_arm_json.to_string().contains("null"),
            "absent context is omitted, not sent as null: {bare_arm_json}");
    }

    /// Pin the exact lowering of `ImportResult` to the generated schema's `kind`-discriminated
    /// union: `{kind:"accepted"|"deduped"|"conflicted", ...}` with LOWERCASE kinds, and the bare
    /// string const `"deferred"`. This is the assertion the derive could not make — it round-tripped
    /// against itself while disagreeing with the schema the wire must match.
    #[test]
    fn import_result_lowers_kind_discriminated_lowercase() {
        use serde_json::json;
        let v = |r: &WireImportResult| serde_json::to_value(r).unwrap();

        assert_eq!(v(&WireImportResult::Accepted { ordinal: 4 }), json!({"kind":"accepted","ordinal":4}));
        assert_eq!(v(&WireImportResult::Deduped { ordinal: 5 }), json!({"kind":"deduped","ordinal":5}));
        // deferred is a STRING const, not an object
        assert_eq!(v(&WireImportResult::Deferred), json!("deferred"));
        assert_eq!(
            v(&WireImportResult::Conflicted { ordinal: 6, id: None, revision: None, reason: "nope".into() }),
            json!({"kind":"conflicted","ordinal":6,"reason":"nope"})
        );

        // and each lowering reads back to the same arm
        for arm in [
            WireImportResult::Accepted { ordinal: 4 },
            WireImportResult::Deduped { ordinal: 5 },
            WireImportResult::Deferred,
            WireImportResult::Conflicted { ordinal: 6, id: None, revision: None, reason: "nope".into() },
        ] {
            let round: WireImportResult = serde_json::from_value(v(&arm)).unwrap();
            assert_eq!(round, arm, "arm round-trips through its schema lowering");
        }
    }

    #[test]
    fn a_conflict_needs_no_id_and_two_may_share_one() {
        let ack = p::ImportAck {
            accepted_through: p::Ordinal(3),
            credit: 0,
            retry_after: None,
            results: Vec::new(),
            complete: true,
            tallies: p::ImportReport {
                imported: 0,
                skipped: 0,
                conflicts: vec![
                    // malformed before an id could be read: context absent, key present
                    p::ImportConflict {
                        ordinal: p::Ordinal(1),
                        id: None,
                        revision: None,
                        reason: "unparseable record".into(),
                    },
                    // two distinct failures at the SAME id, told apart only by ordinal
                    p::ImportConflict {
                        ordinal: p::Ordinal(2),
                        id: Some(rid("a")),
                        revision: Some(p::Rev(std::sync::Arc::from("r1"))),
                        reason: "revision already present".into(),
                    },
                    p::ImportConflict {
                        ordinal: p::Ordinal(3),
                        id: Some(rid("a")),
                        revision: Some(p::Rev(std::sync::Arc::from("r2"))),
                        reason: "out of order".into(),
                    },
                ],
            },
        };

        let json = serde_json::to_string(&WireImportAck::from_trait(&ack)).unwrap();
        // the key always rides; absent context is OMITTED, not null
        assert!(json.contains(r#"{"ordinal":1,"reason":"unparseable record"}"#), "{json}");
        assert!(!json.contains("null"), "absent context must be omitted, not sent as null: {json}");

        let back: WireImportAck = serde_json::from_str(&json).unwrap();
        let back = back.into_trait();
        assert_eq!(back.tallies.conflicts, ack.tallies.conflicts, "conflicts round-trip intact");

        // and the two same-id conflicts survive as TWO, which is the collapse the old key allowed
        let at_a: Vec<_> = back
            .tallies
            .conflicts
            .iter()
            .filter(|c| c.id.as_ref().map(|i| i.id.0.to_string()) == Some("a".to_string()))
            .collect();
        assert_eq!(at_a.len(), 2, "two failures at one id must stay two");
        assert_ne!(at_a[0].ordinal, at_a[1].ordinal, "told apart by ordinal");
    }
}

impl WireImportResult {
    fn from_trait(r: &p::ImportResult) -> Self {
        match r {
            p::ImportResult::Accepted { ordinal } => Self::Accepted { ordinal: ordinal.0 },
            p::ImportResult::Deduped { ordinal } => Self::Deduped { ordinal: ordinal.0 },
            p::ImportResult::Deferred => Self::Deferred,
            p::ImportResult::Conflicted { ordinal, id, revision, reason } => {
                Self::Conflicted {
                    ordinal: ordinal.0,
                    id: id.as_ref().map(WireResourceId::from_trait),
                    revision: revision.as_ref().map(|r| r.0.to_string()),
                    reason: reason.clone(),
                }
            }
        }
    }

    fn into_trait(self) -> p::ImportResult {
        match self {
            Self::Accepted { ordinal } => p::ImportResult::Accepted { ordinal: p::Ordinal(ordinal) },
            Self::Deduped { ordinal } => p::ImportResult::Deduped { ordinal: p::Ordinal(ordinal) },
            Self::Deferred => p::ImportResult::Deferred,
            Self::Conflicted { ordinal, id, revision, reason } => {
                p::ImportResult::Conflicted {
                    ordinal: p::Ordinal(ordinal),
                    id: id.map(|i| i.to_trait()),
                    revision: revision.map(|r| p::Rev(std::sync::Arc::from(r.as_str()))),
                    reason,
                }
            }
        }
    }
}

/// Lift `ImportStrategy` off the QUERY STRING.
///
/// The strategy does not ride the body, and that is forced rather than chosen: rc1 defines
/// `import`'s request as the export stream itself (`source: snapshot<ExportRecord>`, served
/// `application/jsonl`), so the body is exactly the stream and there is nowhere in it for a
/// strategy to live. It therefore rides the request line, the same place this binding already puts
/// `create`'s proposed id and every write guard.
///
/// Each flag is parsed STRICTLY — exactly `true` or `false`. A misspelled `dryRun=yes` silently
/// read as `false` would WRITE a bulk load the caller asked to have validated and discarded, which
/// is the worst outcome available on this route.
pub fn import_strategy_from_query(
    q: &std::collections::HashMap<String, String>,
) -> Result<p::ImportStrategy, String> {
    fn flag(q: &std::collections::HashMap<String, String>, name: &str) -> Result<bool, String> {
        match q.get(name).map(|s| s.as_str()) {
            None => Ok(false),
            Some("true") => Ok(true),
            Some("false") => Ok(false),
            Some(other) => Err(format!("{name}: must be exactly `true` or `false`, got `{other}`")),
        }
    }
    Ok(p::ImportStrategy {
        dedup: flag(q, "dedup")?,
        allow_stale: flag(q, "allowStale")?,
        dry_run: flag(q, "dryRun")?,
        id_root: q.get("idRoot").cloned(),
    })
}

// ---- export: the JSONL bulk read ------------------------------------------------

/// The media type a bulk read is served as — `core.lumen#export`, `success = { status = 200,
/// contentType = "application/jsonl" }`.
pub const JSONL_MEDIA_TYPE: &str = "application/jsonl";

/// The opening line. `core.lumen#ExportBegin` requires BOTH `scope` (an absolute HTTP URL) and
/// `cursor` (the changefeed cut), and names `kind` as what tells a begin line from a resource line.
///
/// `scope` is a PROTOCOL-level fact — the scope's own base URL — so it is filled at this boundary
/// from the server's public base or the request's `Host`, not by the store. The trait's
/// `ExportBegin` carries only the cursor, so a round-trip back through `RemoteScope` drops `scope`:
/// the WIRE is conformant in both directions, the Rust type simply has nowhere to keep it. Giving
/// the trait the member is the fix, and it is deliberately not done here — it would touch every
/// backend for a field nothing in this workspace reads yet.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireExportBegin {
    pub kind: BeginKind,
    pub scope: String,
    /// The cut, base64url as every `Cursor` is on this wire.
    pub cursor: String,
    /// `where` narrowed the set. Omitted when false.
    #[serde(skip_serializing_if = "std::ops::Not::not", default)]
    pub filtered: bool,
    /// `select` cut the records down; not importable. Omitted when false.
    #[serde(skip_serializing_if = "std::ops::Not::not", default)]
    pub projected: bool,
}

/// The closing line — `core.lumen#ExportEnd`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireExportEnd {
    pub kind: EndKind,
    pub count: u64,
}

/// A one-variant enum rather than a `String`, so `kind` is CHECKED by the deserializer. This is what
/// makes the untagged dispatch below sound: an `export-end` line cannot deserialize as a begin, and
/// nothing can deserialize as either by carrying a `kind` of its own invention.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum BeginKind {
    #[serde(rename = "export-begin")]
    ExportBegin,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum EndKind {
    #[serde(rename = "export-end")]
    ExportEnd,
}

/// One line of an export stream.
///
/// The dispatch is HAND-WRITTEN, on `kind`, and `#[serde(untagged)]` is not an option here —
/// it looked like the obvious encoding and it cannot work. Untagged buffers each line into serde's
/// private `Content` tree before trying the arms, and `Box<RawValue>` cannot be rebuilt from that
/// buffer (it needs the original input text). `WireRep.body` is a `RawValue`, so the `Record` arm
/// failed for EVERY well-formed resource line while both markers decoded perfectly — a
/// marker-only export would have round-tripped and looked like proof.
///
/// So the discriminator is read first and the arm is parsed from the original text. That also makes
/// the rule the spec states the rule the code runs: `kind` present and known picks a marker, `kind`
/// absent is a resource line, and `kind` present but unknown is an ERROR rather than a resource
/// line — a future marker this reader does not understand must not be mistaken for a resource.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum WireExportRecord {
    Begin(WireExportBegin),
    End(WireExportEnd),
    Record(WireRep),
}

impl<'de> Deserialize<'de> for WireExportRecord {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;

        #[derive(Deserialize)]
        struct KindPeek {
            #[serde(default)]
            kind: Option<String>,
        }

        // Capture the line verbatim, then parse the chosen arm from that same text, so `RawValue`
        // still borrows real input instead of a buffered tree.
        let raw: Box<RawValue> = Box::<RawValue>::deserialize(d)?;
        let peek: KindPeek = serde_json::from_str(raw.get()).map_err(D::Error::custom)?;
        match peek.kind.as_deref() {
            Some("export-begin") => serde_json::from_str(raw.get())
                .map(Self::Begin)
                .map_err(D::Error::custom),
            Some("export-end") => {
                serde_json::from_str(raw.get()).map(Self::End).map_err(D::Error::custom)
            }
            Some(other) => Err(D::Error::custom(format!(
                "unknown export line kind `{other}`; a marker this reader does not understand is \
                 not a resource record"
            ))),
            None => serde_json::from_str(raw.get())
                .map(Self::Record)
                .map_err(D::Error::custom),
        }
    }
}

impl WireExportRecord {
    /// `scope_base` is the absolute base URL to stamp on a begin line.
    pub fn from_trait(r: &p::ExportRecord, scope_base: &str) -> Self {
        match r {
            p::ExportRecord::Begin(b) => Self::Begin(WireExportBegin {
                kind: BeginKind::ExportBegin,
                scope: scope_base.to_string(),
                cursor: crate::http::b64url_encode(&b.cursor.0),
                filtered: b.filtered,
                projected: b.projected,
            }),
            p::ExportRecord::Record(res) => {
                Self::Record(WireRep::from_trait(res).served_from(scope_base))
            }
            p::ExportRecord::End(e) => {
                Self::End(WireExportEnd { kind: EndKind::ExportEnd, count: e.count })
            }
        }
    }

    pub fn into_trait(self) -> p::ExportRecord {
        match self {
            Self::Begin(b) => p::ExportRecord::Begin(p::ExportBegin {
                // Empty on a malformed cursor — `ExportBegin.cursor` is not optional, and empty
                // is its "nothing to resume from" value. Same choice as `protocol_from_headers`:
                // no resumable position beats a wrong one.
                cursor: p::Cursor(Bytes::from(
                    crate::http::b64url_decode(&b.cursor).unwrap_or_default(),
                )),
                filtered: b.filtered,
                projected: b.projected,
            }),
            Self::Record(rep) => p::ExportRecord::Record(rep.to_trait()),
            Self::End(e) => p::ExportRecord::End(p::ExportEnd { count: e.count }),
        }
    }
}

/// Encode an export as JSONL — one record per `\n`-terminated line, the terminator included, so the
/// last line is not special-cased by a reader splitting on newlines.
pub fn export_to_jsonl(records: &[p::ExportRecord], scope_base: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for r in records {
        let wire = WireExportRecord::from_trait(r, scope_base);
        out.extend_from_slice(&serde_json::to_vec(&wire).unwrap_or_else(|_| b"{}".to_vec()));
        out.push(b'\n');
    }
    out
}

/// Decode a JSONL export body.
///
/// BLANK LINES ARE SKIPPED, not decoded: a trailing `\n` on the final record makes a trailing empty
/// field inevitable, and treating it as a line would fail every well-formed stream. Any OTHER
/// unparsable line is an error and never silently dropped — a dropped resource line would make a
/// short export look whole, which is precisely what `ExportEnd.count` exists to catch.
pub fn export_from_jsonl(body: &[u8]) -> Result<Vec<p::ExportRecord>, String> {
    let text = std::str::from_utf8(body).map_err(|e| format!("export body is not UTF-8: {e}"))?;
    let mut out = Vec::new();
    for (i, line) in text.split('\n').enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let wire: WireExportRecord = serde_json::from_str(line)
            .map_err(|e| format!("export line {}: {e}", i + 1))?;
        out.push(wire.into_trait());
    }
    Ok(out)
}

/// D.9's Core register — SEVENTEEN codes, transcribed from merged spec main (#473 at `12232597`).
///
/// MODULE LEVEL AND `pub(crate)` BECAUSE THERE ARE TWO PRODUCERS. The census in this file's test
/// module guards `WireProblem::from_error`; `server.rs`'s guards its own HTTP-layer emit sites.
/// Both read these three, so the spec sentence is transcribed once. A second copy in `server.rs`
/// would be a register that can drift from this one, and a register is the one thing where
/// duplication buys nothing — it is a transcription, not an independent instrument, so two copies
/// are two chances to be wrong rather than two chances to disagree usefully.
///
/// The provenance, the three-way split and what the counts catch are documented at the census in
/// `mod tests` below. Do not add a code here without reading that.
// PUBLIC and not test-only since the v0 bridge: `core_code` below resolves a RECEIVED code against
// it at runtime (`RemoteScope::call`), and a backend's fault table can be checked against it.
pub const CORE_D9: [&str; 19] = [
    "malformed-request", "invalid-parameter", "unauthenticated", "forbidden",
    "resource-not-found", "resource-erased", "revision-mismatch",
    "precondition-failed", "identity-taken", "referential-integrity", "validation-failed",
    "cursor-expired", "request-too-large", "unsupported-media-type", "limit-exceeded",
    "rate-limited", "capability-not-supported",
    "channel-not-pullable", "channel-not-pushable",
];

/// The five codes #473 MOVED OUT of Core's D.9 — and that no pack registers, measured 2026-11-29.
///
/// Named rather than merely omitted so that emitting one fails as "not Core's to emit" instead of
/// the indistinguishable "not a D.9 code", which reads as a typo and sends the next reader hunting
/// for a misspelling.
#[cfg(test)]
pub(crate) const PACK_CODES: [&str; 5] = [
    "type-not-installed",
    "callable-not-found", "callable-unavailable", "mode-not-supported", "mode-refused",
];

/// `temporarily-unavailable` — a Core `ProblemCode` (#615) that is only sent in the 5xx band,
/// which stays off-surface. Kept apart so the censuses can hold it to that.
/// `CORE_D9` plus this is the whole closed `ProblemCode` set.
pub const OFF_SURFACE_5XX: [&str; 1] = ["temporarily-unavailable"];

/// A code RECEIVED off the wire, as the `&'static str` [`p::BdpError::Upstream`] requires — or
/// `None` when it is not one this binding may carry: not Core's, or the off-surface convention
/// outside the 5xx band. The lookup is what keeps `Upstream`'s "only a literal some table chose"
/// property on the client hop, where the code arrives at runtime.
pub fn core_code(code: &str, status: u16) -> Option<&'static str> {
    CORE_D9
        .iter()
        .find(|c| **c == code)
        .or_else(|| OFF_SURFACE_5XX.iter().find(|c| **c == code && (500..600).contains(&status)))
        .copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::HttpResponse;

    /// The registers against `ProblemCode` in core.lumen at d6acaefb, transcribed.
    #[test]
    fn the_registers_cover_exactly_the_specs_problem_codes() {
        let spec = [
            "malformed-request", "invalid-parameter", "unauthenticated", "forbidden",
            "resource-not-found", "resource-erased", "revision-mismatch", "precondition-failed",
            "identity-taken", "referential-integrity", "validation-failed", "cursor-expired",
            "request-too-large", "unsupported-media-type", "limit-exceeded", "rate-limited",
            "capability-not-supported", "channel-not-pullable", "channel-not-pushable",
            "temporarily-unavailable",
        ];
        let mut ours: Vec<&str> = CORE_D9.iter().chain(OFF_SURFACE_5XX.iter()).copied().collect();
        ours.sort_unstable();
        let mut want = spec.to_vec();
        want.sort_unstable();
        assert_eq!(ours, want);
    }

    fn raw(s: &str) -> p::RawJson {
        p::RawJson(Bytes::from(s.as_bytes().to_vec()))
    }

    fn sample() -> p::Resource {
        p::Resource {
            id: p::ResourceId::pinned(p::Scope::This, p::Id(Arc::from("note-1")), p::Rev(Arc::from("rev-3"))),
            authority: Some(p::ResourceId::head(p::Scope::This, p::Id(Arc::from("pkg:issue")))),
            r#type: p::Kind(Arc::from("issue/task")),
            body: raw(r#"{"status":"open"}"#),
            metadata: Some(raw(r#"{"src":"test"}"#)),
            provenance: Some(p::Provenance {
                principals: vec![],
                inception: p::Inception::Create,
                committed_at: p::Timestamp(Arc::from("2026-11-23T00:00:00Z")),
                message: None,
                previous_revision: None,
            }),
            created_at: Some(p::Timestamp(Arc::from("2026-11-23T00:00:00Z"))),
            storage_class: Some(p::StorageClass::Durable),
            // A LIVE revision: `retired` absent, not `Some(false)` — the wire omits the key
            // entirely, which is what `retired?: bool` means.
            retired: None,
        }
    }

    #[test]
    fn rep_is_one_root_addressed_shape_with_no_arm_tag() {
        let json = serde_json::to_string(&WireRep::from_trait(&sample())).unwrap();
        // Root-addressed: `type` and `body` sit at the root, with no `Bead`/`Generic` wrapper and no
        // `properties` remapping.
        assert!(json.starts_with('{'), "no externally-tagged arm wrapper: {json}");
        assert!(!json.contains("\"Bead\"") && !json.contains("\"Generic\""));
        assert!(!json.contains("properties"));
        assert!(json.contains(r#""type":"issue/task""#));
        assert!(json.contains(r#""body":{"status":"open"}"#));
        assert!(json.contains(r#""storageClass":"durable""#));

        let back: WireRep = serde_json::from_str(&json).unwrap();
        let r = back.to_trait();
        assert_eq!(&*r.r#type.0, "issue/task");
        assert_eq!(&*r.id.id.0, "note-1");
        assert_eq!(r.id.rev.as_ref().unwrap().0.as_ref(), "rev-3");
        assert_eq!(&*r.authority.unwrap().id.0, "pkg:issue");
        assert_eq!(r.storage_class, Some(p::StorageClass::Durable));
    }

    #[test]
    fn optional_envelope_members_are_omitted_not_defaulted() {
        // "absent" and "empty" are different: a reader must be able to tell.
        let mut r = sample();
        r.metadata = None;
        r.provenance = None;
        r.created_at = None;
        r.storage_class = None;
        r.authority = None;
        let json = serde_json::to_string(&WireRep::from_trait(&r)).unwrap();
        for absent in ["metadata", "provenance", "createdAt", "storageClass", "authority"] {
            assert!(!json.contains(absent), "{absent} must be omitted, got {json}");
        }
        let back: WireRep = serde_json::from_str(&json).unwrap();
        assert!(back.to_trait().metadata.is_none());
    }

    #[test]
    fn create_body_is_closed_and_refuses_an_unknown_envelope_member() {
        // `create` input is CLOSED: an envelope member Core does not define is refused, not ignored.
        let ok = r#"{"type":"issue","body":{"a":1}}"#;
        assert!(serde_json::from_str::<WireCreateBody>(ok).is_ok());
        let bad = r#"{"type":"issue","body":{"a":1},"kind":"issue"}"#;
        assert!(
            serde_json::from_str::<WireCreateBody>(bad).is_err(),
            "an unknown envelope member must be refused"
        );
        // ...but the closure does NOT reach inside `body`, which Core does not interpret.
        let nested = r#"{"type":"issue","body":{"anything":{"at":"all"}}}"#;
        assert!(serde_json::from_str::<WireCreateBody>(nested).is_ok());
    }

    /// THE EXPECTED `(status, code)` FOR EVERY `BdpError`, as an EXHAUSTIVE match with no `_` arm.
    ///
    /// This function is the guard, and it exists because the census below was NOT one. The `cases`
    /// vec listed EIGHT of the twelve variants and the test called itself "the closed D.9
    /// vocabulary", so it reported itself as this binding's emitted fault set while excluding four
    /// of them: `Conflict`, `InvalidParameter`, `LimitExceeded` and `CursorExpired`.
    ///
    /// The two omissions that matter are the two that moved in the RC3 pass. `InvalidParameter` is
    /// the variant the whole fault-vocabulary pass ADDS — a peer found the identical hole in
    /// another sweep, which is what sent me looking. `LimitExceeded`'s status I changed MYSELF earlier
    /// today, 422 → 400 for #469, and nothing in this census checked it either way.
    ///
    /// WHY THE HOLE SURVIVED: `WireProblem::from_error` is already an exhaustive match, so adding a
    /// variant is a compile error there and the MAPPING always gets written. A `vec![]` of samples
    /// is demanded by nothing, so the TESTING does not. The enforced work gets done and the census
    /// quietly does not, which is the whole shape — a check whose subject is "every fault this
    /// binding emits" has to be denominated by the compiler, not by whoever last edited a list.
    fn expected_fault(e: &p::BdpError) -> (u16, &'static str) {
        match e {
            p::BdpError::NotFound(_) => (404, "resource-not-found"),
            p::BdpError::Erased { .. } => (410, "resource-erased"),
            p::BdpError::IdentityTaken(_) => (409, "identity-taken"),
            p::BdpError::RevisionMismatch { .. } => (412, "revision-mismatch"),
            p::BdpError::PreconditionFailed { .. } => (412, "precondition-failed"),
            p::BdpError::RequestTooLarge { .. } => (413, "request-too-large"),
            // 400 since #466 — one code for the declared-constraint family, the specific constraint
            // riding as a structured discriminator.
            p::BdpError::Conflict(_) => (400, "validation-failed"),
            p::BdpError::InvalidParameter { .. } => (400, "invalid-parameter"),
            p::BdpError::Unprocessable(_) => (400, "malformed-request"),
            // 400 since #469, keeping the `limit-exceeded` CODE: the fault surface no longer splits
            // an over-bound request from any other 400 by status.
            p::BdpError::LimitExceeded { .. } => (400, "limit-exceeded"),
            p::BdpError::CursorExpired(_) => (410, "cursor-expired"),
            p::BdpError::Backend(_) => (503, "temporarily-unavailable"),
            // The ONE variant whose code is not fixed by the variant: the producer's table chose
            // it. Read back off the sample here, so what the census checks is that every sample's
            // (status, code) — and the samples are EVERY answer `bdp_v0::fault_code` can give,
            // below — survives the three-way classification.
            p::BdpError::Upstream { status, code, .. } => (*status, code),
            // NO `_` ARM, deliberately. Adding a variant to `BdpError` must fail to compile HERE,
            // in the test module, so whoever adds it states its status and code rather than
            // inheriting silence.
        }
    }

    /// EVERY `BdpError` VARIANT'S NAME, as a second exhaustive match with no `_` arm.
    ///
    /// The census compares the SET of variants sampled against the set expected, and this is what
    /// turns a sample back into its variant so the set can be built. A peer's finding, measuring this
    /// construction against another tree: a count pin plus code-distinctness is correct only where
    /// samples map 1:1 to variants, and mine do NOT — `Conflict` is sampled three times, once per
    /// `ConstraintViolation` arm, because the `from_error` arm matches all three and sets a
    /// different structured discriminator for each. Against that shape:
    ///   * a count pin of 14 is satisfied by dropping a variant and adding a fourth `Conflict`;
    ///   * code-distinctness is FALSE outright, since all three `Conflict` samples carry
    ///     `validation-failed`.
    /// A SET fixes both: a dropped sample shrinks it and the assertion names which, a duplicate
    /// cannot restore it, and a variant sampled N times counts once — the case a count structurally
    /// cannot express. My pair would have had to be weakened the moment I added the two missing
    /// constraint samples, which is the tell that it was the wrong instrument rather than a
    /// too-tight one.
    fn variant_name(e: &p::BdpError) -> &'static str {
        match e {
            p::BdpError::NotFound(_) => "NotFound",
            p::BdpError::Erased { .. } => "Erased",
            p::BdpError::IdentityTaken(_) => "IdentityTaken",
            p::BdpError::RevisionMismatch { .. } => "RevisionMismatch",
            p::BdpError::PreconditionFailed { .. } => "PreconditionFailed",
            p::BdpError::RequestTooLarge { .. } => "RequestTooLarge",
            p::BdpError::Conflict(_) => "Conflict",
            p::BdpError::InvalidParameter { .. } => "InvalidParameter",
            p::BdpError::Unprocessable(_) => "Unprocessable",
            p::BdpError::LimitExceeded { .. } => "LimitExceeded",
            p::BdpError::CursorExpired(_) => "CursorExpired",
            p::BdpError::Backend(_) => "Backend",
            p::BdpError::Upstream { .. } => "Upstream",
            // NO `_` ARM. A new variant fails to compile here and at `expected_fault`, so it must
            // be named twice and added to EXPECTED_VARIANTS below — which the set assertion then
            // demands a sample for.
        }
    }

    /// The twelve variants the census must sample. Hand-written, and the one thing here the
    /// compiler cannot derive — Rust has no way to enumerate an enum's variants without a macro,
    /// so this is the residue. A new variant reddens both matches above first and names itself,
    /// which is what makes forgetting this list hard rather than silent.
    const EXPECTED_VARIANTS: [&str; 13] = [
        "NotFound", "Erased", "IdentityTaken", "RevisionMismatch", "PreconditionFailed",
        "RequestTooLarge", "Conflict", "InvalidParameter", "Unprocessable", "LimitExceeded",
        "CursorExpired", "Backend", "Upstream",
    ];

    /// `CreateCaps.idempotencyKey` SURVIVES THE WIRE IN BOTH DIRECTIONS, asserted with the flag
    /// TRUE.
    ///
    /// #470 C3 added the field, and every scope here advertises it FALSE — which the ruling
    /// permits ("a scope that does not advertise it MAY ignore the header"). That is exactly why
    /// this test sets it TRUE: the capability round-trip beside it builds its fixtures from
    /// `Default`, so every boolean in it is `false`, and a field dropped in either serde direction
    /// round-trips `false → false` and passes. A new boolean capability is invisible to a
    /// default-valued fixture, which is the shape that lets one go in unplumbed.
    ///
    /// Both directions and the wire SPELLING, because a camelCase rename is the other way this goes
    /// wrong: a peer reads `idempotencyKey` and a Rust field named `idempotency_key` serializes as
    /// `idempotency_key` without the rename, so the advertisement would be silently absent to every
    /// client while round-tripping perfectly against itself.
    #[test]
    fn create_caps_idempotency_key_survives_the_wire() {
        let caps = p::CreateCaps {
            server_allocates_id: true,
            client_proposed_id: false,
            idempotency_key: true,
        };
        let wire = WireCapability::from_trait(&p::PrimitiveCapabilities::Create(caps.clone()));
        let json = serde_json::to_string(&wire).unwrap();
        assert!(
            json.contains(r#""idempotencyKey":true"#),
            "the wire spelling is camelCase `idempotencyKey`, not the Rust field name: {json}"
        );

        let back: WireCapability = serde_json::from_str(&json).unwrap();
        match back.into_trait() {
            p::PrimitiveCapabilities::Create(c) => {
                assert!(c.idempotency_key, "advertised true must come back true: {json}");
                assert!(c.server_allocates_id, "and its neighbours are not disturbed");
                assert!(!c.client_proposed_id);
            }
            other => panic!("round-tripped into the wrong capability: {other:?}"),
        }

        // ...and FALSE is what an older peer that omits the key reads as, which is also the
        // conformant "does not advertise" answer rather than a parse failure.
        let older = r#"{"create":{"serverAllocatesId":true,"clientProposedId":true}}"#;
        let w: std::collections::BTreeMap<String, serde_json::Value> =
            serde_json::from_str(older).unwrap();
        assert!(w.contains_key("create"), "fixture shape");
        let as_cap: WireCapability =
            serde_json::from_value(serde_json::json!({"create": w["create"].clone()})).unwrap();
        match as_cap.into_trait() {
            p::PrimitiveCapabilities::Create(c) => assert!(
                !c.idempotency_key,
                "a peer predating #470 omits the field and must read as NOT advertising it"
            ),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn problem_codes_are_the_closed_d9_vocabulary_with_tag_uris() {
        // One sample per variant, all twelve. The compiler cannot force a vec to be complete, so
        // the length is pinned below against the arms of `expected_fault` — which it CAN force.
        let mut cases: Vec<p::BdpError> = vec![
            p::BdpError::NotFound(rid("x")),
            p::BdpError::Erased { id: rid("x"), at: p::Rev(Arc::from("r1")) },
            p::BdpError::IdentityTaken(rid("x")),
            p::BdpError::RevisionMismatch { id: rid("x"), expected: p::Rev(Arc::from("r1")), found: None },
            p::BdpError::PreconditionFailed { id: rid("x"), detail: "no".into() },
            p::BdpError::RequestTooLarge { capability: "put".into(), detail: "big".into() },
            // ALL THREE `ConstraintViolation` ARMS, because `from_error` matches all three and
            // sets a different structured discriminator for each (`uniqueness`/`cycle`/
            // `cardinality`) with different companion fields. Sampling one exercised a third of
            // the arm while the census claimed the closed vocabulary. These three share the
            // `validation-failed` CODE — one code for the declared-constraint family — which is
            // exactly why the set is keyed on the VARIANT and the discriminators are asserted
            // separately below.
            p::BdpError::Conflict(p::ConstraintViolation::Uniqueness {
                fromprop: "owner".into(),
                to: rid("other"),
            }),
            p::BdpError::Conflict(p::ConstraintViolation::Cycle {
                family: "blocks".into(),
                from: rid("a"),
                to: rid("b"),
            }),
            p::BdpError::Conflict(p::ConstraintViolation::Cardinality {
                fromprop: "owner".into(),
                detail: "too many".into(),
            }),
            p::BdpError::Conflict(p::ConstraintViolation::Fidelity {
                property: "body".into(),
                detail: "inexact".into(),
            }),
            p::BdpError::InvalidParameter { param: "where".into(), detail: "bad root".into() },
            p::BdpError::Unprocessable("bad".into()),
            p::BdpError::LimitExceeded {
                capability: "push".into(),
                limit: "maxBatch".into(),
                detail: "over".into(),
            },
            p::BdpError::CursorExpired(p::Cursor(Bytes::from_static(b"c"))),
            p::BdpError::Backend("down".into()),
        ];
        // `Upstream` (the v0 bridge): ONE SAMPLE PER DISTINCT ANSWER of the producer's own table,
        // over every status it could be handed. So the guard is denominated by the table, not by a
        // hand-picked list: a new row in `bdp_v0::fault_code` that reaches for a pack code or an
        // unregistered one is sampled here automatically and fails the classification below.
        let mut upstream: Vec<(u16, &'static str)> = (100..=599).map(bdp_v0::fault_code).collect();
        upstream.sort_unstable();
        upstream.dedup();
        for (status, code) in upstream {
            cases.push(p::BdpError::Upstream {
                status,
                code,
                title: "v0 fault".into(),
                detail: None,
                // `code` here is the shadowing attempt: it must NOT replace the Core code.
                extensions: p::RawJson(Bytes::from_static(br#"{"v0":{"code":"x"},"code":"x"}"#)),
            });
        }
        // D.9's register, TWENTY-THREE codes, in the spec's own order so this diffs against
        // core.lumen:2138-2144 line by line. Reconciled against MERGED main (23d34444) 2026-11-28.
        //
        // IT WAS WRONG IN BOTH DIRECTIONS AND THE COUNT HID IT. The array held 22 and was described
        // as "the D.9 list, as the spec spells it": it carried `resource-pruned`, which appears
        // ZERO times anywhere in core.lumen, and omitted BOTH `channel-not-pullable` and
        // `channel-not-pushable`, which D.9 registers and D.8 pairs with 405 for a pull/push on the
        // wrong channel direction. Two missing and one spurious nets to one short, so "22 vs 23"
        // understated it — a net count conceals offsetting errors, and this array had one of each.
        //
        // A live gate parse (23 pre-#473, 18 after) is what prompted the check; it inferred
        // "one code missing" from the net, which is what a net supports. The composition needed the
        // diff.
        //
        // NO BEHAVIOURAL EXPOSURE TODAY, and it is worth saying which direction each error could
        // have bitten. The spurious entry only ever PERMITTED a code the spec does not register, so
        // it could never fail a conformant emission. The two omissions are the dangerous half: had
        // this binding emitted either channel code, the assertion below would have rejected it as
        // "not a D.9 code" — a false failure against the spec's own register. It does not emit them
        // (no `BdpError` variant carries them; the only mention in this workspace is a doc comment
        // on `push`), so the gap stayed latent.
        //
        // #473 MERGED (12232597; spec main 50f8c084), so the split this comment promised is below.
        // ONE ARRAY BECAME THREE REGISTERS, and I had predicted two — I wrote "18 Core codes + 5
        // pack codes" and the merged text reads 17 + 5 + 1:
        //
        //   * SEVENTEEN Core D.9 codes. Counted off merged main, not off my old array minus five.
        //   * FIVE codes that LEFT Core — `type-not-installed` to the Types pack, and the four
        //     call-dispatch codes to the call pack, because "`call`/`cancel` advertise under their
        //     own package, not `core`".
        //   * `temporarily-unavailable`, which left the register ENTIRELY rather than staying in
        //     Core: D.8 now says the whole 5xx band is off-surface, and that this code is "the
        //     blessed convention shape for a deliberate backpressure signal, but it is off-surface
        //     like the rest of the band — not a declared row and not a registered D.9 code".
        //
        // 17 + 5 + 1 = 23, which is exactly the old array, so the arithmetic reconciles and the
        // SHAPE is what changed. My "18" came from subtracting the five pack codes from 23 and
        // keeping everything else in Core — the operation the old flat array invites, since a flat
        // list of accepted strings has nowhere to record that one member is accepted for a
        // different reason than the rest.
        //
        // THE SPLIT TIGHTENS THE GUARD rather than merely restating it. The old array ACCEPTED all
        // five pack codes on the Core fault path. This binding answers `Route::Call(_)` with
        // `not_offered` (405 `capability-not-supported`) and has no `BdpError` variant carrying a
        // call-pack code, so emitting one would have been a defect the assertion waved through.
        // Now it fails, and with a message that says which register the code belongs to.
        //
        // `temporarily-unavailable` is asserted as off-surface, not unioned into the register:
        // `BdpError::Backend` is this binding's catch-all and emits it at 503, which is conformant
        // as a convention shape and is NOT evidence of a declared row. A client "MUST treat any
        // 5xx as a generic, possibly-retryable transport/server failure, NEVER a protocol outcome
        // to branch on", so this one is deliberately held apart from the codes that ARE branchable.
        //
        // WHY THIS IS HAND-TRANSCRIBED AND NOT DERIVED: D.9's register has exactly ONE producer,
        // and it is a prose comment block in core.lumen. Checked across every generated artefact
        // on spec main — `core.openapi.json`, the five `*.schema.json`, the four `*.callables.json`
        // — and none carries the code register; `core.md` has two tag-URI mentions and is rendered
        // FROM core.lumen, so it is the same producer, not a second one. There is nothing to diff
        // against, which is why the counts below are pinned rather than computed.
        //
        // CORE_D9 IS NOW DERIVABLE AND IS STILL TRANSCRIBED ON PURPOSE. #479 (merged
        // `373fc0bc`) declared `ProblemCode` as a closed type, so D.9's Core register lowers to a
        // JSON enum and a consumer can derive it. Measured on main at `06bbecc0`: 17 members.
        //
        // The other two arrays do NOT become derivable, which I had claimed and was wrong about:
        //
        //   /$defs/ProblemCode      17 members          -> CORE_D9 derivable
        //   PACK_CODES              0 of 5 in ANY enum  -> waits on two packs that do not exist
        //   OFF_SURFACE_5XX         0 of 1 in ANY enum  -> underivable BY CONSTRUCTION, since
        //                                                  #473 made it a convention shape and
        //                                                  not a declared code. Never add it back
        //                                                  to a type to make it derivable.
        //
        // WHY THE TRANSCRIPTION AND THE PIN STAY EVEN FOR THE DERIVABLE ONE. Deriving does not
        // remove the need to be right; it RELOCATES trust to the source type, which nothing in the
        // derivation can check. Widen `ProblemCode` and a derived `CORE_D9` silently gains the five
        // pack codes, the pack arm below stops discriminating, and the result still looks correct
        // because it faithfully reflects the authoritative artefact. A pinned count fires exactly
        // where a derivation cannot. So: keep the pin BESIDE any derivation rather than replacing
        // it, and check the type is still closed at seventeen before generating from it.
        //
        // The description that governs this is `06bbecc0` (#483): "it never widens to admit a pack
        // code. Where a scope offers packs, a pack-owned code appears in this member but is
        // declared and validated by that pack's own `ProblemCode`, not Core's." Foreclosure first,
        // then the wire fact of where a pack code appears — which an earlier draft would have
        // dropped, and a review restored.
        //
        // The four retractions behind these two paragraphs — a wrong interval, a half-read clause,
        // a remediation banked as confirmation, and a retraction read back as a clarification —
        // are in `git log` for this file and not retold here. The durable half of all of them is
        // the sentence above about relocated trust; the rest was my measurement, not the spec.
        // AND THE VALIDATION THAT WOULD CONFIRM A WRONG ARRAY — a reviewer's catch, 2026-11-29, worth
        // more than the fix. The obvious way to check this list is to grep the D.9 block for each
        // code. That returns 23 of 23 PRESENT, because the block's closing parenthetical NAMES the
        // five pack codes and `temporarily-unavailable` in the course of saying they have moved
        // out. Presence in the prose is not membership in the register. The first check reported
        // all 23 and would have vouched for the old flat array; parsing only the enumeration gives
        // 17. I reproduced both numbers off merged main before trusting either.
        //
        // WHAT THIS CENSUS DOES NOT COVER, and it is a PRODUCER BOUNDARY rather than an oversight —
        // a peer's finding on another tree, which I then measured on mine. This test drives
        // `WireProblem::from_error` and nothing else, so the three registers below guard the TRAIT
        // producer only. `server.rs` emits at the HTTP layer through its own helpers
        // (`refused_member`, `bad_param`, `not_offered`) and six direct `problem(...)` sites, none
        // of which pass through `from_error` and none of which this classification sees.
        //
        // MEASURED 2026-11-29 — every `WireProblem::of(` in server.rs, 8 sites, 5 distinct
        // (code, status) pairs:
        //
        //   capability-not-supported  405      invalid-parameter  400     malformed-request  400
        //   resource-not-found        404      invalid-parameter  415
        //
        // All five codes are CORE_D9 members, so the direct path is conformant — and it is
        // conformant UNGUARDED. That is correct-by-luck in the exact sense noted above: nothing here
        // would catch it if a new HTTP-layer refusal reached for a pack code or an unregistered one,
        // and the call pack's codes are precisely what a `call` route would naturally emit. A peer's
        // tree has the mirror image: `mode-refused` is emitted at that HTTP layer and is invisible to
        // that trait-level array, which is why that stale 23 was latent rather than live.
        //
        // EXTENDING IT MEANS A BEHAVIOURAL CENSUS OVER THE ROUTES, not a literal scan of server.rs
        // — the codes sit inside shared helpers, so a scanner counts one site either way
        // ([[helper-hides-the-literal]], and the 8-vs-5 split above is that gap in miniature). The
        // roundtrip suite already drives most of these refusals individually; what is missing is
        // the SET assertion over them. Not built here, and named rather than left implied.
        //
        // So the two routes that agree on 17 are NOT independent — both parse the enumeration, one
        // by a hand-chosen line range and one anchored on the D.9 header and the parenthetical that
        // ends it. The anchored one is what removes the line-number fragility, and it diffs against
        // CORE_D9 member-for-member with no difference in either direction. Concordance between
        // two readings of one artefact is corroboration only of the reading.
        //
        // PACK_CODES is a NEGATIVE list for this surface, not a mirror of someone else's register:
        // this is a Core binding and must never emit a pack code, which holds whether or not any
        // pack ever registers them. That framing is load-bearing rather than pedantic, because
        // MEASURED 2026-11-29 ON MERGED MAIN, NO PACK REGISTERS THEM. The published packs are
        // issue, memory, ops and stdlib; there is no `packs/types/types.lumen` and nothing for a
        // call pack anywhere, and across all of `specs/` these five codes occur only in #473's own
        // removal notice ("`type-not-installed` moves to the Types pack; …") plus its generated
        // rendering, plus two incidental prose mentions in `types.md`. Two of the five —
        // `callable-not-found` and `callable-unavailable` — appear in that one sentence and nowhere
        // else. They are in no register and bound to no status row.
        //
        // And the gap hides behind the notice that creates it: because the sentence NAMES all five,
        // a membership grep over the D.9 block reports every code present, which is exactly the
        // 23-of-23 that a reviewer got over a register of 17. The prose that de-registers them is
        // indistinguishable from prose that registers them.
        //
        // So this array cannot be a mirror even in principle today, and pointing it at the pack
        // appendices is further off than "being drafted" suggests: writing the call pack's
        // appendix means creating the call pack. Flagged for the spec shape and for the peer whose
        // used-but-unregistered check is blinded by the same flat array. Nothing here waits on it.
        // THE REGISTERS LIVE AT MODULE LEVEL (see `CORE_D9` above this test module), because
        // `server.rs`'s own census reads the same three. One transcription, two producers: a
        // second copy over there would be a register that can drift from this one, and a register
        // is the one thing where duplication buys nothing — it is a transcription of a single
        // spec sentence, not an independent instrument.
        assert_eq!(
            CORE_D9.len() + PACK_CODES.len() + OFF_SURFACE_5XX.len(),
            25,
            "the three registers must still account for every code the single pre-#473 array held, \
             so a code cannot be dropped from Core without landing in one of the other two. WHAT \
             THIS CATCHES: a member lost in the split. WHAT IT CANNOT: a member moved to the WRONG \
             register, which preserves the total — the per-register counts below are what pin that, \
             and only reading merged core.lumen pins those"
        );
        assert_eq!(CORE_D9.len(), 19);
        // EACH OF THE THREE ARMS BELOW WAS RUN TO FAILURE, 2026-11-29, because a green suite says
        // only that the split compiles. Breaks applied to BOTH `expected_fault` and `from_error`
        // together — changing the census alone fires the earlier `prob.code` equality and never
        // reaches this classification, which is the trap of breaking a layer you do not enter:
        //
        //   1. `Unprocessable` emitting `mode-refused` (a Core arm taking a pack code)
        //        -> the PACK_CODES panic, and nothing earlier.
        //   2. `Backend` emitting `temporarily-unavailable` at 400 instead of 503
        //        -> the off-surface status assertion.
        //   3. `CursorExpired` emitting `cursor-expired` at 503 instead of 410
        //        -> the registered-code-must-be-branchable assertion.
        //
        // AND THE PART THAT MAKES (1) EVIDENCE OF A GAP RATHER THAN OF A WORKING TEST: the
        // pre-#473 flat array was restored over the SAME break and the test reported `ok`. A
        // single `contains` over 23 strings accepted `mode-refused` on the Core fault path,
        // because the array held it. Measured, not reasoned.
        //
        // For (2) and (3) the old check's silence is structural rather than measured, and the
        // distinction is worth keeping: the pre-#473 assertion was `contains(&prob.code)` with no
        // `status` term anywhere in it, so it was incapable of catching a status move. That is
        // readable from the expression and was not run.
        let mut seen_variants: Vec<&str> = Vec::new();
        let mut conflict_shapes: Vec<(Option<String>, bool, bool)> = Vec::new();
        for err in &cases {
            let (want_status, want_code) = expected_fault(err);
            let (status, prob) = WireProblem::from_error(err);
            assert_eq!(status, want_status, "{want_code} status");
            assert_eq!(prob.code, want_code, "{want_code} code");
            // THREE-WAY CLASSIFICATION. The old single `contains` could only say "is not a D.9
            // code", which is the wrong diagnosis for two of the three ways this can now fail.
            let code = prob.code.as_str();
            if PACK_CODES.contains(&code) {
                panic!(
                    "{code} left Core's D.9 in #473 and is not Core's to emit; the Core fault path \
                     must not carry it. `call` IS routed since the v0 bridge (2026-12-06), and its \
                     faults still go out through Core's register only — `Upstream`'s code comes \
                     from a table this census samples whole — so reaching here means a variant \
                     took a pack code rather than Core's. NOT 'belongs to a pack register' — measured \
                     2026-11-29, no pack registers it: the Types and call packs do not exist in \
                     the spec tree and these codes appear under specs/ only in #473's own removal \
                     notice"
                );
            } else if OFF_SURFACE_5XX.contains(&code) {
                assert_eq!(
                    status, 503,
                    "{code} is the blessed CONVENTION shape for deliberate backpressure, not a \
                     registered code and not a declared row. It is conformant in the 5xx band and \
                     nowhere else — emitting it at a 4xx would claim a branchable protocol outcome \
                     that D.8 says does not exist"
                );
            } else {
                assert!(
                    CORE_D9.contains(&code),
                    "{code} is in none of the three registers: not Core's D.9, not a pack code \
                     moved out by #473, and not the off-surface 5xx convention"
                );
                assert!(
                    status < 500,
                    "{code} is a REGISTERED D.9 code, so it must carry a status a client can \
                     branch on; D.8 puts the whole 5xx band off-surface and requires a client to \
                     treat any 5xx as a generic retryable failure, so a registered code emitted \
                     there is unbranchable by construction"
                );
            }
            // A stable `tag:` URI per code — never a dereferenceable https URL.
            assert_eq!(prob.r#type, format!("tag:bdp.dev,2026:problem/{want_code}"));
            assert!(!prob.r#type.starts_with("http"));
            if let p::BdpError::Upstream { .. } = err {
                assert_eq!(
                    prob.extensions,
                    *serde_json::json!({ "v0": { "code": "x" } }).as_object().unwrap(),
                    "the upstream problem must ride verbatim under `v0`, and an extension named \
                     like a Core member (`code`) must be dropped, never merged"
                );
                let wire = serde_json::to_value(&prob).unwrap();
                assert_eq!(wire["code"], serde_json::json!(want_code), "an extension cannot shadow `code`");
            }
            seen_variants.push(variant_name(err));
            // EVERY `Conflict` SAMPLE'S EMITTED SHAPE, read off the problem `from_error` PRODUCED
            // rather than off the sample that produced it.
            //
            // THE REFACTOR TO RESIST, stated because this line is right for a reason its author did
            // not hold when writing it: reading `prob.constraint` here is load-bearing, and reading
            // the same information off the SAMPLE instead would look simpler, read as equivalent,
            // and remove the need for the `Option` below. It is not equivalent. The sample always
            // knows which `ConstraintViolation` arm it is, so a shape derived from the sample is
            // derived from the INPUT and an arm that forgot to set its discriminator would still
            // produce the correct row. Only the emitted side can be silent. I read it off `prob`
            // because that was the value in hand, not because I held this reason — and a check that
            // is right for a reason its author did not hold is one the next person refactors away,
            // also not holding it.
            //
            // `constraint` is kept as an `Option` rather than filtered to `Some`: an arm that
            // forgets its discriminator then shows up as `None` and NAMES itself, where filtering
            // would make it merely vanish and be indistinguishable from a dropped sample.
            if variant_name(err) == "Conflict" {
                conflict_shapes.push((
                    prob.constraint.clone(),
                    prob.property.is_some(),
                    prob.conflicts_with.is_some(),
                ));
            }
        }

        // THE SET, not a count. A dropped sample shrinks it and the assertion NAMES which variant
        // went missing; a duplicate cannot restore it; and `Conflict`, sampled three times, counts
        // once. Both directions are reported, because a sample for a variant nobody expected is
        // also worth knowing about.
        let mut seen_sorted: Vec<&str> = seen_variants.clone();
        seen_sorted.sort_unstable();
        seen_sorted.dedup();
        let mut want_sorted: Vec<&str> = EXPECTED_VARIANTS.to_vec();
        want_sorted.sort_unstable();
        let missing: Vec<&&str> = want_sorted.iter().filter(|v| !seen_sorted.contains(v)).collect();
        let unexpected: Vec<&&str> = seen_sorted.iter().filter(|v| !want_sorted.contains(v)).collect();
        assert!(
            missing.is_empty() && unexpected.is_empty(),
            "the census must sample every `BdpError` variant. Missing: {missing:?}. Unexpected: \
             {unexpected:?}. A variant that is MAPPED and NAMED but never sampled is never \
             actually emitted by a test, and both exhaustive matches above still compile without \
             it — which is the gap a count pin cannot see once a variant is sampled more than once"
        );

        // THE THREE `Conflict` SAMPLES EARN THEIR KEEP ONLY IF THEY DIFFER, and the SET above
        // cannot tell: it tolerates multi-sampling by design — which is what makes it right for
        // `Conflict` — so `Conflict` counts once however many samples carry it, and dropping one of
        // the three leaves the set silent. That is the set's own blind spot, and this is where it
        // is closed.
        //
        // THE WHOLE EMITTED SHAPE, not just the discriminator. The three arms differ in their
        // COMPANION FIELDS as well: `uniqueness` sets `property` and `conflicts_with`, `cardinality`
        // sets `property` alone, and `cycle` sets neither (its `family`/`from`/`to` ride the detail
        // prose). An arm that keeps its discriminator and drops a companion field is a changed WIRE
        // SHAPE, and checking `constraint` alone passed it — the point about an unexercised arm
        // being an unexercised shape rather than a duplicate of its siblings, which applies to the
        // companion fields exactly as it does to the arm.
        //
        // ONE ASSERTION, THREE DEFECTS, because the values are read off what `from_error` EMITS:
        //   * a DROPPED SAMPLE — one row short;
        //   * a SILENT ARM that forgets its discriminator — a `None` row, naming itself rather than
        //     merely vanishing;
        //   * a DROPPED COMPANION FIELD — the shape's booleans change.
        conflict_shapes.sort();
        let want_shapes: Vec<(Option<String>, bool, bool)> = vec![
            (Some("cardinality".to_string()), true, false),
            (Some("cycle".to_string()), false, false),
            (Some("fidelity".to_string()), true, false),
            (Some("uniqueness".to_string()), true, true),
        ];
        assert_eq!(
            conflict_shapes, want_shapes,
            "each `ConstraintViolation` arm must emit its own shape under the shared \
             `validation-failed` code — (constraint, has_property, has_conflicts_with). A `None` \
             constraint is an arm that forgot its discriminator; a missing row is an unsampled arm; \
             changed booleans are a changed wire shape"
        );
    }

    #[test]
    fn id_taken_and_revision_mismatch_keep_distinct_statuses() {
        // One id-taken handler (409) vs optimistic concurrency (412) vs the state guard (412 with a
        // different code) — a client must be able to tell all three apart.
        let (s1, p1) = WireProblem::from_error(&p::BdpError::IdentityTaken(rid("a")));
        let (s2, p2) = WireProblem::from_error(&p::BdpError::RevisionMismatch {
            id: rid("a"),
            expected: p::Rev(Arc::from("r1")),
            found: None,
        });
        let (s3, p3) = WireProblem::from_error(&p::BdpError::PreconditionFailed {
            id: rid("a"),
            detail: "x".into(),
        });
        assert_eq!((s1, p1.code.as_str()), (409, "identity-taken"));
        assert_eq!((s2, p2.code.as_str()), (412, "revision-mismatch"));
        assert_eq!((s3, p3.code.as_str()), (412, "precondition-failed"));
        assert_eq!(p2.expected.as_deref(), Some("r1"), "the expected revision is structured");
        assert_ne!(p2.code, p3.code, "both are 412; the code is what distinguishes them");
    }

    #[test]
    fn the_core_record_drops_every_key_outside_rc2s_closed_eleven() {
        use p::*;
        // A scope advertising the NON-CORE vocabulary, so the filter is exercised against keys
        // that must not survive rather than the subset one store happens to hold.
        //
        // This fixture used to claim it covered "everything this crate can encode". It did not:
        // `Changes` was missing, and `Changes` is the one capability that is RENAMED on the way
        // out rather than dropped, so it was the single entry this fixture most needed. The claim
        // is what kept anyone from noticing — see
        // `the_changes_capability_is_renamed_outbound_and_is_not_a_key_a_client_may_send`, which
        // covers the rename in both directions. Keep the two apart: this one is about keys that
        // must vanish, that one about a key that must change its name.
        let core = vec![
            PrimitiveCapabilities::Get(GetCaps::default()),
            PrimitiveCapabilities::Resolve(ResolveCaps::default()),
            PrimitiveCapabilities::Apply(ApplyCaps::default()),
            PrimitiveCapabilities::Evaluate(EvaluateCaps::default()),
            // `call` WAS the packaged one here, and RC3 (`36310f14`) moved it into
            // `CoreCapabilities`. It stays in this fixture as the key that must now SURVIVE, under
            // the spec's member name `async` — the `asyncSupported` spelling this enum used was
            // from no spec revision.
            PrimitiveCapabilities::Call(CallCaps {}),
        ];
        let wire = caps_to_wire(&core);
        let mut keys: Vec<&str> = wire.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, vec!["call", "show"], "only the core fields survive: {keys:?}");
        assert_eq!(wire["call"], serde_json::json!({}), "CallCaps is an empty record");

        // THE LOOP THAT WAS HERE WAS TAUTOLOGICAL, and my first repair of it still was.
        //
        // It read "for every capability the enum knows" while iterating `wire.keys()` — the five
        // -entry fixture's output, whose exact value the assertion above already pins to
        // `["get"]`. I widened it to every variant, which fixed the comment's claim and not the
        // check: `caps_to_wire` emits a key ONLY if `is_core_capability_field` accepts it, so a
        // loop asserting every emitted key is core **checks a filter's output against the
        // filter's own predicate.** It cannot fail at any fixture size. Forcing a red-green is
        // what showed it — the perturbation would not even compile, and chasing why exposed the
        // circularity rather than a vacuous fixture.
        //
        // Replaced with the two checks that CAN fail:
        let all = vec![
            PrimitiveCapabilities::Get(GetCaps::default()),
            PrimitiveCapabilities::Resolve(ResolveCaps::default()),
            PrimitiveCapabilities::List(ListCaps::default()),
            PrimitiveCapabilities::Changes(ChangesCaps::default()),
            PrimitiveCapabilities::Pull(PullCaps::default()),
            PrimitiveCapabilities::Export(ExportCaps::default()),
            PrimitiveCapabilities::Create(CreateCaps::default()),
            PrimitiveCapabilities::Put(PutCaps::default()),
            PrimitiveCapabilities::Patch(PatchCaps::default()),
            PrimitiveCapabilities::Delete(DeleteCaps::default()),
            PrimitiveCapabilities::Apply(ApplyCaps::default()),
            PrimitiveCapabilities::Import(ImportCaps::default()),
            PrimitiveCapabilities::Evaluate(EvaluateCaps::default()),
            PrimitiveCapabilities::Call(CallCaps::default()),
            PrimitiveCapabilities::Revisions(RevisionsCaps::default()),
            PrimitiveCapabilities::Push(PushCaps::default()),
        ];
        let emitted = caps_to_wire(&all);

        // (1) NOT VACUOUS: advertising every variant must emit several fields. Fails if the
        //     mapping ever drops everything — the failure mode the old loop looked like it
        //     guarded and did not.
        assert!(
            emitted.len() > 1,
            "a scope advertising every variant must emit several core fields, got {:?}",
            emitted.keys().collect::<Vec<_>>()
        );

        // (2) THE INVERSE, which is the direction that can actually be wrong: every entry in the
        //     closed vocabulary must be PRODUCIBLE by some variant. A whitelist naming a field no
        //     variant can emit is a key clients are told to expect and never see — the
        //     registered-but-unproducible shape, one layer down from the D.9 version of it.
        for field in CORE_CAPABILITY_FIELDS {
            assert!(
                emitted.contains_key(field),
                "`{field}` is in the closed vocabulary and no capability variant produces it; \
                 emitted: {:?}",
                emitted.keys().collect::<Vec<_>>()
            );
        }
    }

    /// THE REMAPPED FEED, both directions — found by following a peer's live hit.
    ///
    /// A peer's gate caught a RETIRED primitive still advertising itself: `changes` was remapped
    /// onto `pull` earlier today and its wire advertisement outlived it. We had retired that whole
    /// class as hypothetical. It was live in a peer's wire, and only a measurement found it.
    ///
    /// So: does it hold here? The fixture above claims it advertises "everything this crate can
    /// encode" and OMITS `Changes` — the one capability that is renamed on the way out, which is
    /// exactly the one that fixture needed. Two directions, because they fail differently.
    #[test]
    fn the_changes_capability_is_renamed_outbound_and_is_not_a_key_a_client_may_send() {
        use p::*;
        // OUTBOUND: the trait keeps `Changes`; the wire must say `pull` and must never say
        // `changes`. This is the assertion the closed-eleven fixture could not make.
        let wire = caps_to_wire(&[PrimitiveCapabilities::Changes(ChangesCaps {
            sse: true,
            jsonl: false,
            filter: true,
            selector: false,
        })]);
        let keys: Vec<&str> = wire.keys().map(String::as_str).collect();
        assert_eq!(keys, vec!["pull"], "a Changes advertisement must emit the `pull` key: {keys:?}");
        assert!(!wire.contains_key("changes"), "`changes` is not a field of rc2's closed record");
        // and the field set rode across with it, so this is a rename and not a bare presence flag
        let pull = &wire["pull"];
        assert_eq!(pull.get("sse").and_then(serde_json::Value::as_bool), Some(true));
        assert_eq!(pull.get("filter").and_then(serde_json::Value::as_bool), Some(true));

        // INBOUND: `changes` is not in the closed record, so it is not a key a conformant peer can
        // send. `WireCapability::Changes` is still a decodable variant here, which is the consumer
        // -side mirror of the peer's producer-side finding: an arm outliving the vocabulary it
        // served. Pinned as the CURRENT behaviour, not endorsed — a closed record means an
        // unrecognised member is non-conformant, and accepting it lets a peer tell this client
        // something rc2 forbids and be believed.
        let decoded: Result<WireCapability, _> =
            serde_json::from_str(r#"{"changes":{"sse":true,"jsonl":false,"filter":false,"selector":false}}"#);
        assert!(
            matches!(decoded, Ok(WireCapability::Changes { .. })),
            "KNOWN: the decoder still has a `changes` arm; if this ever starts failing, rc2 \
             tightened the consumer and that is the fix, not a regression"
        );
    }

    /// `/sys/capabilities` IS A REPRESENTATION, and the bare record must not parse as one.
    ///
    /// The defect this pins was invisible for weeks because the server emitted a bare
    /// `{core, scope}` and this crate's client parsed a bare `{core, scope}`. They agreed, so every
    /// round-trip test and all nine grid subjects passed — six of them running real capability
    /// discovery over a real socket. A FOREIGN server serving the spec's shape
    /// (https://bdp.example.com) was the first thing that could disagree.
    ///
    /// Both directions, because only the pair is load-bearing: the rep must round-trip AND the old
    /// bare shape must be REFUSED. Without the second half this passes on a client that accepts
    /// either, which is exactly the leniency that would re-hide the defect.
    #[test]
    fn capabilities_are_a_representation_and_the_bare_record_is_refused() {
        use p::*;
        let core = vec![PrimitiveCapabilities::Get(GetCaps { selector: false })];
        let scope = ScopeCapabilities {
            storage_classes: vec![],
            revision_model: RevisionModel::Unversioned,
            id_model: IdModel::Reusable,
            aliases: None,
            body_form_spill: false,
        };
        let rep = WireCapabilitiesRep {
            id: WireResourceId::well_known(CAPABILITIES_ID),
            r#type: CAPABILITIES_TYPE.to_string(),
            authority: None,
            body: WireCapabilitiesDoc {
                core: caps_to_wire(&core),
                scope: WireScopeCapabilities::from_trait(&scope),
                packs: None,
            },
        };
        let json = serde_json::to_string(&rep).unwrap();
        assert!(json.contains(r#""id":{"id":"sys/capabilities"}"#), "{json}");
        assert!(json.contains(r#""type":"capabilities""#), "{json}");
        assert!(json.contains(r#""body":{"#), "the advertisement rides in `body`: {json}");
        assert!(!json.contains("packs"), "absent packs is absent, not empty: {json}");

        let back: WireCapabilitiesRep = serde_json::from_str(&json).unwrap();
        assert!(back.body.core.contains_key("show"), "core survives the envelope");

        // The old bare shape is NOT a representation.
        let bare = r#"{"core":{"show":{"selector":false}},"scope":{"revisionModel":"unversioned","idModel":"reusable","storageClasses":[]}}"#;
        assert!(
            serde_json::from_str::<WireCapabilitiesRep>(bare).is_err(),
            "the pre-fix bare record must be refused, not accepted alongside the rep"
        );

        // A peer's unmodelled members are IGNORED, not fatal: a peer carries `packs` and a
        // `storageClass` object this crate does not model, and nothing here reads either to decide
        // what the peer offers.
        let foreign = r#"{"id":{"scope":"https://example.test/","id":"sys/capabilities"},
            "type":"core/capabilities","storageClass":{"kind":"intrinsic"},
            "body":{"core":{"show":{"selector":true}},
                    "scope":{"revisionModel":"unversioned","idModel":"reusable","storageClasses":[]},
                    "packs":{"stdlib":{"query":{}}}}}"#;
        let peer: WireCapabilitiesRep =
            serde_json::from_str(foreign).expect("a peer's richer document still parses");
        assert!(peer.body.packs.is_some(), "packs is carried through, not dropped");
        assert!(peer.body.core.contains_key("show"));
    }

    #[test]
    fn the_capabilities_document_carries_both_levels_and_refuses_to_guess() {
        use p::*;
        let core = vec![
            PrimitiveCapabilities::Get(GetCaps { selector: true }),
            PrimitiveCapabilities::Put(PutCaps { if_match: true, if_none_match: true, precondition: true, revive: true }),
            PrimitiveCapabilities::Delete(DeleteCaps { if_match: false, precondition: true }),
        ];
        let scope = ScopeCapabilities {
            storage_classes: vec![StorageClass::Durable],
            revision_model: RevisionModel::Unversioned,
            id_model: IdModel::Reusable,
            aliases: None,
            body_form_spill: false,
        };
        let doc = WireCapabilitiesDoc {
            core: caps_to_wire(&core),
            scope: WireScopeCapabilities::from_trait(&scope),
            packs: None,
        };
        let json = serde_json::to_string(&doc).unwrap();
        // Both levels present, and the scope-wide traits are STATED, not implied by presence.
        assert!(json.contains(r#""revisionModel":"unversioned""#), "{json}");
        assert!(json.contains(r#""idModel":"reusable""#), "{json}");

        let back: WireCapabilitiesDoc = serde_json::from_str(&json).unwrap();
        let sc = back.scope.to_trait().expect("known values decode");
        assert_eq!(sc.revision_model, RevisionModel::Unversioned);
        assert_eq!(sc.id_model, IdModel::Reusable);
        assert!(!sc.retains_retirement_record(), "retains neither record");
        // The delete guard the id model obliges survived the wire.
        let del = caps_from_wire(back.core)
            .into_iter()
            .find_map(|c| match c {
                PrimitiveCapabilities::Delete(d) => Some(d),
                _ => None,
            })
            .expect("delete advertised");
        assert!(del.precondition, "a reusable scope's delete guard must cross the wire");

        // AN UNKNOWN SCOPE-WIDE VALUE IS A HARD FAILURE, not a default. Guessing would hand the
        // caller a guarantee the server never made — the reason these are required fields.
        let mut bad = back.scope.clone();
        bad.id_model = "something-new".to_string();
        assert!(bad.to_trait().is_none(), "an unrecognized idModel must refuse to decode");
        let mut bad2 = back.scope.clone();
        bad2.revision_model = "eventually".to_string();
        assert!(bad2.to_trait().is_none(), "an unrecognized revisionModel must refuse to decode");
    }

    #[test]
    fn a_filter_roundtrips_through_its_query_string_form() {
        // One lowering serves `list.where` AND the `precondition` guard — that is why 0.2.3 renamed
        // `ListFilter` to `Filter`, and why drift here would desynchronize the two.
        let f = p::Filter(vec![
            p::ListCondition::Compare {
                field: p::FieldPath(vec!["body".into(), "status".into()]),
                op: p::CompareOp::Eq,
                value: raw(r#""open""#),
            },
            p::ListCondition::IsType { r#type: p::TypeRef::bare("issue"), r#match: p::TypeMatch::IsA },
            p::ListCondition::Has { field: p::FieldPath(vec!["metadata".into(), "src".into()]) },
        ]);
        let encoded = filter_to_json(&f);
        let back = filter_from_json(&encoded).expect("decodes");
        assert_eq!(back.0.len(), 3);
        match &back.0[0] {
            p::ListCondition::Compare { field, op, .. } => {
                assert_eq!(field.0, vec!["body".to_string(), "status".to_string()]);
                assert_eq!(*op, p::CompareOp::Eq);
            }
            other => panic!("expected Compare, got {other:?}"),
        }
        match &back.0[1] {
            p::ListCondition::IsType { r#type, r#match } => {
                assert_eq!(*r#type, p::TypeRef::bare("issue"));
                assert_eq!(*r#match, p::TypeMatch::IsA);
            }
            other => panic!("expected IsType, got {other:?}"),
        }
        // A filter this peer cannot represent FAILS rather than silently widening.
        assert!(filter_from_json(r#"[{"kind":"compare","field":["a"],"op":"nonesuch","value":1}]"#).is_err());
    }

    #[test]
    fn conditions_are_spelled_as_the_spec_spells_them() {
        let spec = r#"[{"kind":"contains-any","field":["body","tags"],"values":["a"]},
            {"kind":"is-type","type":{"type":"issue"}},
            {"kind":"is-type","type":{"authority":{"scope":"uri","id":"https://example.test/t"},"type":"issue"},"match":"exact"}]"#;
        let f = filter_from_json(spec).expect("the spec's shapes decode");
        let encoded = filter_to_json(&f);
        assert!(encoded.contains(r#""kind":"contains-any""#), "{encoded}");
        assert!(encoded.contains(r#"{"kind":"is-type","type":{"type":"issue"},"match":"is-a"}"#), "{encoded}");
        for old in [
            r#"[{"kind":"containsAny","field":["body","tags"],"values":["a"]}]"#,
            r#"[{"kind":"isType","type":"issue","exact":false}]"#,
            r#"[{"kind":"is-type","type":"issue"}]"#,
            r#"[{"kind":"is-type","type":{"type":"issue"},"exact":true}]"#,
            r#"[{"kind":"is-type","type":{"type":"issue"},"match":"prefix"}]"#,
        ] {
            assert!(filter_from_json(old).is_err(), "{old}");
        }
    }

    #[test]
    fn protocol_context_roundtrips_through_headers() {
        let meta = p::ProtocolMeta {
            rev: Some(p::Rev(Arc::from("rev-9"))),
            head: Some(true),
            transaction: Some(p::Transaction(Arc::from("txn-1"))),
            cursor: Some(p::Cursor(Bytes::from_static(b"\x00\xffcur"))),
            warnings: vec![
                p::Warning { code: "a".into(), detail: "one".into() },
                p::Warning { code: "b".into(), detail: "two".into() },
            ],
        };
        let headers = protocol_to_headers(&meta);
        // The rev rides as a STRONG, quoted ETag, so `If-Match: "<Rev>"` is a conformant check.
        assert!(headers.iter().any(|(k, v)| k == "ETag" && v == "\"rev-9\""));
        assert!(!headers.iter().any(|(k, _)| k == "BDP-Rev"), "no redundant BDP-Rev");
        assert_eq!(headers.iter().filter(|(k, _)| k == "BDP-Warning").count(), 2);
        // Header names use hyphens, never underscores.
        assert!(headers.iter().all(|(k, _)| !k.contains('_')));

        let resp = HttpResponse { status: 200, headers, body: vec![] };
        let back = protocol_from_headers(&resp);
        assert_eq!(back.rev.unwrap().0.as_ref(), "rev-9");
        assert_eq!(back.head, Some(true));
        assert_eq!(back.transaction.unwrap().0.as_ref(), "txn-1");
        assert_eq!(back.cursor.unwrap().0.as_ref(), b"\x00\xffcur");
        assert_eq!(back.warnings.len(), 2);
    }

    #[test]
    fn change_events_roundtrip_with_their_lifecycle_and_content_axes() {
        let ev = p::ChangeEvent {
            ordinal: p::Ordinal(7),
            at: p::Timestamp(Arc::from("2026-11-23T00:00:00Z")),
            subject: rid("note-1"),
            subject_kind: Some(p::Kind(Arc::from("issue/task"))),
            op: p::ChangeOp::Update,
            content: Some(p::ChangeContent::Full { representation: sample() }),
            transaction: p::Transaction(Arc::from("txn-1")),
            cause: Some(p::Cause(Arc::from("cause-1"))),
            caused_by: None,
            provenance: None,
        };
        let json = serde_json::to_string(&WireChangeEvent::from_trait(&ev)).unwrap();
        assert!(json.contains(r#""op":"updated""#));
        assert!(json.contains(r#""kind":"full""#), "the content axis is tagged: {json}");
        let back: WireChangeEvent = serde_json::from_str(&json).unwrap();
        let e = back.into_trait();
        assert_eq!(e.op, p::ChangeOp::Update);
        assert_eq!(e.ordinal.0, 7);
        assert!(matches!(e.content, Some(p::ChangeContent::Full { .. })));

        // A delete carries explicit provenance and NO post-image.
        let del = p::ChangeEvent { op: p::ChangeOp::Delete, content: None, ..ev };
        let json = serde_json::to_string(&WireChangeEvent::from_trait(&del)).unwrap();
        assert!(json.contains(r#""op":"deleted""#));
        assert!(!json.contains("content"));
    }

    fn rid(id: &str) -> p::ResourceId {
        p::ResourceId::head(p::Scope::This, p::Id(Arc::from(id)))
    }

    // ---- export JSONL framing ---------------------------------------------------

    fn export_stream() -> Vec<p::ExportRecord> {
        vec![
            p::ExportRecord::Begin(p::ExportBegin {
                cursor: p::Cursor(Bytes::from_static(b"cut-7")), filtered: false, projected: false }),
            p::ExportRecord::Record(sample()),
            p::ExportRecord::End(p::ExportEnd { count: 1 }),
        ]
    }

    #[test]
    fn an_export_round_trips_through_jsonl() {
        let body = export_to_jsonl(&export_stream(), "http://example.test");
        // One `\n`-terminated line per record, terminator included.
        assert_eq!(body.iter().filter(|b| **b == b'\n').count(), 3);
        let back = export_from_jsonl(&body).expect("a stream this encoder wrote must decode");
        assert_eq!(back.len(), 3);
        assert!(matches!(back[0], p::ExportRecord::Begin(_)));
        assert!(matches!(back[1], p::ExportRecord::Record(_)));
        assert!(matches!(back[2], p::ExportRecord::End(p::ExportEnd { count: 1 })));
        // The decoded stream still satisfies the reader's obligation.
        assert_eq!(p::ExportRecord::check_terminated(&back), Ok(1));
        // The cursor survives the base64url hop — a begin line whose cut is mangled sends a
        // resuming consumer to the wrong place in the changefeed.
        match &back[0] {
            p::ExportRecord::Begin(b) => assert_eq!(&b.cursor.0[..], b"cut-7"),
            other => panic!("expected a begin line, got {other:?}"),
        }
    }

    #[test]
    fn the_begin_line_carries_the_scope_the_spec_requires() {
        let body = export_to_jsonl(&export_stream(), "http://example.test");
        let first = String::from_utf8(body.split(|b| *b == b'\n').next().unwrap().to_vec()).unwrap();
        assert!(first.contains(r#""kind":"export-begin""#), "{first}");
        assert!(first.contains(r#""scope":"http://example.test""#), "{first}");
    }

    /// THE PLAUSIBLE WRONG WAY, and the reason `kind` is a one-variant enum rather than a `String`.
    /// With `#[serde(untagged)]` serde tries the arms in order, so a `String` `kind` would let an
    /// `export-end` line deserialize as `Begin` — the END MARKER READ AS THE OPENING LINE. That
    /// stream would then end on a resource record, `check_terminated` would refuse a whole export,
    /// and the failure would surface as a truncation fault with no truncation. One of the two
    /// markers decoding as the other is the specific confusion this asserts against, not merely
    /// that decoding succeeds.
    #[test]
    fn an_end_marker_never_decodes_as_a_begin_marker() {
        let end = r#"{"kind":"export-end","count":3}"#;
        match serde_json::from_str::<WireExportRecord>(end).expect("an end line must decode") {
            WireExportRecord::End(e) => assert_eq!(e.count, 3),
            other => panic!("an export-end line decoded as {other:?}"),
        }
        let begin = r#"{"kind":"export-begin","scope":"http://h","cursor":"YQ"}"#;
        match serde_json::from_str::<WireExportRecord>(begin).expect("a begin line must decode") {
            WireExportRecord::Begin(b) => assert_eq!(b.scope, "http://h"),
            other => panic!("an export-begin line decoded as {other:?}"),
        }
        // And an invented `kind` matches neither marker, so it cannot ride in as one.
        assert!(serde_json::from_str::<WireExportRecord>(r#"{"kind":"export-middle"}"#).is_err());
    }

    /// The other plausible wrong way: a resource line is told from a marker by the ABSENCE of
    /// `kind`, so a rep must not match a marker arm, and a marker must not match the rep arm.
    #[test]
    fn a_resource_line_is_told_from_a_marker_by_carrying_no_kind() {
        let rep = serde_json::to_string(&WireRep::from_trait(&sample())).unwrap();
        assert!(!rep.contains(r#""kind""#), "a rep must carry no kind: {rep}");
        match serde_json::from_str::<WireExportRecord>(&rep).expect("a rep line must decode") {
            WireExportRecord::Record(_) => {}
            other => panic!("a resource line decoded as {other:?}"),
        }
    }

    /// A trailing `\n` on the last record makes a trailing empty field unavoidable, so blank lines
    /// are skipped — but ONLY blank ones. A dropped resource line would make a short export look
    /// whole, and `ExportEnd.count` exists precisely because that is undetectable otherwise.
    #[test]
    fn blank_lines_are_skipped_but_a_bad_line_is_an_error() {
        let body = b"\n{\"kind\":\"export-end\",\"count\":0}\n\n";
        assert_eq!(export_from_jsonl(body).unwrap().len(), 1);
        let bad = b"{\"kind\":\"export-end\",\"count\":0}\nnot json\n";
        let err = export_from_jsonl(bad).expect_err("a malformed line must not be dropped");
        assert!(err.contains("line 2"), "the error must name the line: {err}");
    }
}
