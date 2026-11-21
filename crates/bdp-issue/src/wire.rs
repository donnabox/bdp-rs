//! v0.2.3 `rep<T>` wire DTOs (serde) + conversions to/from `bdp_primitives`.
//!
//! The NEW shape (spec `lydia/cli-spec-v0.2`): a resource splits into a uniform protocol
//! ENVELOPE and a typed BODY. `rep<T> = { id, authority?, type, body, metadata?, provenance?,
//! createdAt?, storageClass? }`. Root-addressed: a patch/selector names `/body/status`, `/type`,
//! `/metadata/…` literally — NO `/properties` remapping.
//!
//! Backend ⇄ wire mapping (⚑Q1 in WIRE-CONTRACT.md):
//!   backend `kind` (a kind-path string)      ⟷  wire `type`  (PathString, e.g. "issue/bug")
//!   backend `type` (a ref<package>)          ⟷  wire `authority`  (omitted when the id is empty)
//!   backend `properties` (raw JSON object)   ⟷  wire `body`
//!   backend `metadata`                       ⟷  wire `metadata`
//!
//! `WireResourceId` / `WireProvenance` are reused from the pin-agnostic `bdp_protocol::wire`
//! (they carry no rep<T>-vs-old-shape opinion — just `{scope?,id,rev?}` and the provenance bag).

use std::sync::Arc;

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use bdp_primitives as p;
pub use bdp_protocol::wire::{WireProvenance, WireResourceId};

// ---- raw JSON helpers (mirror bdp_protocol::wire's passthrough) ------------------

fn raw_to_value(r: &p::RawJson) -> Box<RawValue> {
    let s = std::str::from_utf8(&r.0).unwrap_or("").trim();
    let text = if s.is_empty() { "{}" } else { s };
    RawValue::from_string(text.to_string())
        .unwrap_or_else(|_| RawValue::from_string("null".to_string()).unwrap())
}

fn value_to_raw(v: &RawValue) -> p::RawJson {
    p::RawJson(Bytes::copy_from_slice(v.get().as_bytes()))
}

/// `{"ephemeral":{}}` — this backend's storage class (volatile, local, not durable).
fn ephemeral_storage_class() -> Box<RawValue> {
    RawValue::from_string(r#"{"ephemeral":{}}"#.to_string()).unwrap()
}

/// The sentinel backend `type` ref standing for an ABSENT authority (ad-hoc / duck-typed): a
/// `This`-scoped ref with an empty id. Emitted as no `authority` on the wire.
pub fn absent_authority() -> p::ResourceId {
    p::ResourceId::head(p::Scope::This, p::Id(Arc::from("")))
}

fn is_absent_authority(r: &p::ResourceId) -> bool {
    r.id.0.is_empty()
}

// ---- rep<T> (get / list element) ------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireRep {
    pub id: WireResourceId,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub authority: Option<WireResourceId>,
    pub r#type: String, // PathString — the kind path, e.g. "issue/bug"
    pub body: Box<RawValue>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub metadata: Option<Box<RawValue>>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub provenance: Option<WireProvenance>,
    #[serde(rename = "createdAt", skip_serializing_if = "Option::is_none", default)]
    pub created_at: Option<String>,
    #[serde(rename = "storageClass", skip_serializing_if = "Option::is_none", default)]
    pub storage_class: Option<Box<RawValue>>,
}

impl WireRep {
    /// Build a `rep<T>` from a backend `Representation`. `body_override` (when `Some`) replaces the
    /// stored properties — the pack passes the computed-materialized body (isBlocked, …) here.
    pub fn from_bead(rep: &p::Representation, body_override: Option<Box<RawValue>>) -> Self {
        match rep {
            p::Representation::Bead { id, kind, r#type, created_at, properties, metadata, provenance } => {
                let authority = if is_absent_authority(r#type) {
                    None
                } else {
                    Some(WireResourceId::from_trait(r#type))
                };
                WireRep {
                    id: WireResourceId::from_trait(id),
                    authority,
                    r#type: kind.0.to_string(),
                    body: body_override.unwrap_or_else(|| raw_to_value(properties)),
                    metadata: Some(raw_to_value(metadata)),
                    provenance: Some(WireProvenance::from_trait(provenance)),
                    created_at: Some(created_at.0.to_string()),
                    storage_class: Some(ephemeral_storage_class()),
                }
            }
            // A generic (content) resource — folded to a rep with the text/binary body inline.
            p::Representation::Resource { id, content_type, body, provenance } => {
                let body_json = match body {
                    p::Body::Text(t) => RawValue::from_string(
                        serde_json::to_string(t).unwrap_or_else(|_| "\"\"".to_string()),
                    ).unwrap(),
                    p::Body::Binary(b) => RawValue::from_string(
                        serde_json::to_string(&String::from_utf8_lossy(b).into_owned())
                            .unwrap_or_else(|_| "\"\"".to_string()),
                    ).unwrap(),
                };
                WireRep {
                    id: WireResourceId::from_trait(id),
                    authority: None,
                    r#type: content_type.0.to_string(),
                    body: body_json,
                    metadata: None,
                    provenance: Some(WireProvenance::from_trait(provenance)),
                    created_at: None,
                    storage_class: Some(ephemeral_storage_class()),
                }
            }
            other => WireRep {
                id: WireResourceId::from_trait(other.id()),
                authority: None,
                r#type: "unknown".to_string(),
                body: RawValue::from_string("null".to_string()).unwrap(),
                metadata: None,
                provenance: None,
                created_at: None,
                storage_class: None,
            },
        }
    }
}

// ---- create / put request bodies ------------------------------------------------

/// `requestedId` — an exact `{id}` or a prefix `{prefix}` the server mints the leaf under.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WireRequestedId {
    Exact { id: String },
    Prefix { prefix: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireCreate {
    #[serde(rename = "requestedId", skip_serializing_if = "Option::is_none", default)]
    pub requested_id: Option<WireRequestedId>,
    pub r#type: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub authority: Option<WireResourceId>,
    pub body: Box<RawValue>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub metadata: Option<Box<RawValue>>,
}

impl WireCreate {
    /// The proposed id (exact ids only; a prefix mints server-side, handled by the server) and the
    /// backend `CreateBody`.
    pub fn into_body(self) -> (Option<p::Id>, p::CreateBody) {
        let proposed = match &self.requested_id {
            Some(WireRequestedId::Exact { id }) => Some(p::Id(Arc::from(id.as_str()))),
            _ => None, // Prefix / absent → server allocates (prefix sugar flagged, not wired)
        };
        (proposed, self.create_body())
    }

    pub fn create_body(&self) -> p::CreateBody {
        p::CreateBody {
            kind: p::Kind(Arc::from(self.r#type.as_str())),
            r#type: self.authority.as_ref().map(|a| a.to_trait()).unwrap_or_else(absent_authority),
            properties: value_to_raw(&self.body),
            metadata: self.metadata.as_deref().map(value_to_raw).unwrap_or_default(),
        }
    }
}

/// `put` body — same as create minus the id (the id is the URL).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WirePut {
    pub r#type: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub authority: Option<WireResourceId>,
    pub body: Box<RawValue>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub metadata: Option<Box<RawValue>>,
}

impl WirePut {
    pub fn create_body(&self) -> p::CreateBody {
        p::CreateBody {
            kind: p::Kind(Arc::from(self.r#type.as_str())),
            r#type: self.authority.as_ref().map(|a| a.to_trait()).unwrap_or_else(absent_authority),
            properties: value_to_raw(&self.body),
            metadata: self.metadata.as_deref().map(value_to_raw).unwrap_or_default(),
        }
    }
}

// ---- call: Request / Reply / Outcome (⚑Q4/Q5) -----------------------------------

/// `Request.arguments[*]` — a name/value pair. `value` is raw JSON (a ref arg is `{"id":"…"}`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireArg {
    pub name: String,
    pub value: Box<RawValue>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireRequest {
    #[serde(default)]
    pub arguments: Vec<WireArg>,
    #[serde(rename = "idempotencyKey", skip_serializing_if = "Option::is_none", default)]
    pub idempotency_key: Option<String>,
    #[serde(rename = "causedBy", skip_serializing_if = "Option::is_none", default)]
    pub caused_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub provenance: Option<WireProvenance>,
}

impl WireRequest {
    /// Look up an argument by name, returning its raw JSON value.
    pub fn arg(&self, name: &str) -> Option<&RawValue> {
        self.arguments.iter().find(|a| a.name == name).map(|a| a.value.as_ref())
    }
    /// A ref-typed argument → its id string (accepts `{"id":"x"}` or a bare `"x"`).
    pub fn arg_ref_id(&self, name: &str) -> Option<String> {
        let v = self.arg(name)?;
        let parsed: serde_json::Value = serde_json::from_str(v.get()).ok()?;
        match parsed {
            serde_json::Value::String(s) => Some(s),
            serde_json::Value::Object(m) => m.get("id").and_then(|x| x.as_str()).map(str::to_string),
            _ => None,
        }
    }
    /// A string-typed argument.
    pub fn arg_str(&self, name: &str) -> Option<String> {
        let v = self.arg(name)?;
        let parsed: serde_json::Value = serde_json::from_str(v.get()).ok()?;
        match parsed {
            serde_json::Value::String(s) => Some(s),
            other => Some(other.to_string()),
        }
    }
}

/// `Outcome<T,E>` arms, tagged with an explicit `kind` discriminator (⚑Q5). The server maps the
/// arm to the HTTP status (success→200, failure→409, fault→the Problem's status).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum WireOutcome {
    Success { value: Box<RawValue> },
    Failure { error: Box<RawValue> },
    Fault { problem: Box<RawValue> },
    Canceled {
        #[serde(skip_serializing_if = "Option::is_none", default)]
        reason: Option<String>,
    },
}

/// `Reply` — flat, `outcome` nested.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireReply {
    pub outcome: WireOutcome,
    pub cause: String,
    #[serde(rename = "callId")]
    pub call_id: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub transaction: Option<String>,
}
