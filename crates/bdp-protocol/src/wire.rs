//! Wire DTOs (serde) mirroring the BDP JSON rep at pin `b555931c`, plus conversions to/from
//! the runtime-native `bdp_primitives` types. The conversions are where trait↔wire friction
//! shows up — each awkward spot is tagged `FRICTION:` and logged in `NOTES.md`.
//!
//! DTOs live HERE, not in `bdp-primitives`: the shared trait stays free of serde/wire concerns,
//! and this crate owns the whole impedance-matching layer.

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

fn opt_raw_to_value(r: &p::RawJson) -> Option<Box<RawValue>> {
    if r.0.is_empty() {
        None
    } else {
        Some(raw_to_value(r))
    }
}

// ---- ResourceId <-> { scope?, id, rev? } ---------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireResourceId {
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub scope: Option<String>,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub rev: Option<String>,
}

impl WireResourceId {
    pub fn from_trait(r: &p::ResourceId) -> Self {
        Self {
            scope: match &r.scope {
                p::Scope::This => None, // FRICTION: `This` has no wire token; absence = operating scope
                p::Scope::Web => Some("web".to_string()),
                p::Scope::Named(n) => Some(n.0.to_string()),
            },
            id: r.id.0.to_string(),
            rev: r.rev.as_ref().map(|rv| rv.0.to_string()),
        }
    }
    pub fn to_trait(&self) -> p::ResourceId {
        p::ResourceId {
            scope: match self.scope.as_deref() {
                None => p::Scope::This,
                Some("web") => p::Scope::Web,
                Some(other) => p::Scope::Named(p::ScopeName(Arc::from(other))),
            },
            id: p::Id(Arc::from(self.id.as_str())),
            rev: self.rev.as_ref().map(|s| p::Rev(Arc::from(s.as_str()))),
        }
    }
}

// ---- CreateRequest (body of create/put) ----------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireCreateRequest {
    pub kind: String,
    #[serde(rename = "type")]
    pub r#type: WireResourceId,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub id: Option<WireResourceId>, // caller-proposed identity (unpinned)
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub properties: Option<Box<RawValue>>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub metadata: Option<Box<RawValue>>,
}

impl WireCreateRequest {
    pub fn from_body(id: Option<&p::Id>, body: &p::CreateBody) -> Self {
        Self {
            kind: body.kind.0.to_string(),
            r#type: WireResourceId::from_trait(&body.r#type),
            id: id.map(|i| WireResourceId { scope: None, id: i.0.to_string(), rev: None }),
            properties: opt_raw_to_value(&body.properties),
            metadata: opt_raw_to_value(&body.metadata),
        }
    }
    /// The proposed id (if any) and the CreateBody. FRICTION: the wire carries `id` inside the
    /// body AND (for put) in the URL; the trait splits `create(Option<Id>, CreateBody)` vs
    /// `put(ResourceId, CreateBody)`, so the id lives in different places per op.
    pub fn into_body(self) -> (Option<p::Id>, p::CreateBody) {
        let proposed = self.id.map(|w| p::Id(Arc::from(w.id.as_str())));
        let body = p::CreateBody {
            kind: p::Kind(Arc::from(self.kind.as_str())),
            r#type: self.r#type.to_trait(),
            properties: self.properties.as_deref().map(value_to_raw).unwrap_or_default(),
            metadata: self.metadata.as_deref().map(value_to_raw).unwrap_or_default(),
        };
        (proposed, body)
    }
}

// ---- Provenance -----------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireProvenance {
    pub principals: Vec<Box<RawValue>>,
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
                _ => p::Inception::Unknown,
            },
            committed_at: p::Timestamp(Arc::from(self.committed_at.as_str())),
            message: self.message.clone(),
            previous_revision: self.previous_revision.as_ref().map(|s| p::Rev(Arc::from(s.as_str()))),
        }
    }
}

// ---- representation (get response: Bead | Generic) ------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
// Externally tagged (`{"Bead": {...}}` / `{"Generic": {...}}`). FRICTION: (a) the spec
// discriminates Bead|Generic STRUCTURALLY (by shape / `kind`), not by an envelope tag — a
// conformant decoder wouldn't see this wrapper; (b) serde's *internally* tagged form can't
// round-trip the raw-JSON (`RawValue`) property/metadata bodies, which forced this choice.
pub enum WireRepresentation {
    Bead(WireBead),
    Generic(WireGeneric),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireBead {
    pub kind: String,
    pub id: WireResourceId,
    #[serde(rename = "type")]
    pub r#type: WireResourceId,
    #[serde(rename = "storageClass")]
    pub storage_class: Box<RawValue>, // FRICTION: trait Representation::Bead has NO storageClass;
                                      // the server fabricates one here and the client drops it.
    pub properties: Box<RawValue>,
    pub metadata: Box<RawValue>,
    pub provenance: WireProvenance,
    #[serde(rename = "createdAt")]
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireGeneric {
    pub kind: String,
    pub id: WireResourceId,
    #[serde(rename = "contentType")]
    pub content_type: String,
    pub body: Box<RawValue>,
    pub provenance: WireProvenance,
}

fn synth_storage_class() -> Box<RawValue> {
    RawValue::from_string(r#"{"durable":{"versioned":true}}"#.to_string()).unwrap()
}

impl WireRepresentation {
    pub fn from_trait(rep: &p::Representation) -> Self {
        match rep {
            p::Representation::Bead {
                id, kind, r#type, created_at, properties, metadata, provenance,
            } => WireRepresentation::Bead(WireBead {
                kind: kind.0.to_string(),
                id: WireResourceId::from_trait(id),
                r#type: WireResourceId::from_trait(r#type),
                storage_class: synth_storage_class(),
                properties: raw_to_value(properties),
                metadata: raw_to_value(metadata),
                provenance: WireProvenance::from_trait(provenance),
                created_at: created_at.0.to_string(),
            }),
            p::Representation::Resource { id, content_type, body, provenance } => {
                let body_json = match body {
                    p::Body::Text(t) => RawValue::from_string(
                        serde_json::to_string(t).unwrap_or_else(|_| "\"\"".to_string()),
                    )
                    .unwrap(),
                    p::Body::Binary(b) => RawValue::from_string(
                        serde_json::to_string(&String::from_utf8_lossy(b).into_owned())
                            .unwrap_or_else(|_| "\"\"".to_string()),
                    )
                    .unwrap(),
                };
                WireRepresentation::Generic(WireGeneric {
                    kind: "generic".to_string(),
                    id: WireResourceId::from_trait(id),
                    content_type: content_type.0.to_string(),
                    body: body_json,
                    provenance: WireProvenance::from_trait(provenance),
                })
            }
            // FRICTION: `Representation` is `#[non_exhaustive]`; a variant added upstream has no
            // wire mapping until this crate learns it. The spike degrades to an empty Generic.
            other => WireRepresentation::Generic(WireGeneric {
                kind: "unknown".to_string(),
                id: WireResourceId::from_trait(other.id()),
                content_type: "application/octet-stream".to_string(),
                body: RawValue::from_string("null".to_string()).unwrap(),
                provenance: WireProvenance {
                    principals: vec![],
                    inception: "unknown".to_string(),
                    committed_at: String::new(),
                    previous_revision: None,
                    message: None,
                },
            }),
        }
    }

    pub fn to_trait(self) -> p::Representation {
        match self {
            WireRepresentation::Bead(b) => p::Representation::Bead {
                id: b.id.to_trait(),
                kind: p::Kind(Arc::from(b.kind.as_str())),
                r#type: b.r#type.to_trait(),
                created_at: p::Timestamp(Arc::from(b.created_at.as_str())),
                properties: value_to_raw(&b.properties),
                metadata: value_to_raw(&b.metadata),
                provenance: b.provenance.to_trait(),
                // b.storage_class intentionally dropped — no home on the trait.
            },
            WireRepresentation::Generic(g) => p::Representation::Resource {
                id: g.id.to_trait(),
                content_type: p::MediaType(Arc::from(g.content_type.as_str())),
                body: p::Body::Text(g.body.get().to_string()),
                provenance: g.provenance.to_trait(),
            },
        }
    }
}

// ---- BDP-* protocol-meta headers (Lydia's provisional envelope convention) -------
// The `BdpResult` envelope splits payload (body) from protocol-meta. Lydia's scheme: protocol
// meta → `BDP-*` response headers, data → body, outcome → status. This prototypes the header
// half so the envelope actually ROUND-TRIPS (NOTES §E: previously dropped). Extends the
// appendix's existing `BDP-Cause/Provenance/Transaction/Metadata` header family.

pub fn protocol_to_headers(meta: &p::ProtocolMeta) -> Vec<(String, String)> {
    let mut h = Vec::new();
    if let Some(rev) = &meta.rev {
        h.push(("BDP-Rev".into(), rev.0.to_string()));
    }
    if let Some(head) = meta.head {
        h.push(("BDP-Head".into(), head.to_string()));
    }
    if let Some(txn) = &meta.transaction {
        h.push(("BDP-Transaction".into(), txn.0.to_string()));
    }
    if let Some(cur) = &meta.cursor {
        h.push(("BDP-Cursor".into(), crate::http::pct_encode(&String::from_utf8_lossy(&cur.0))));
    }
    if !meta.warnings.is_empty() {
        let joined = meta
            .warnings
            .iter()
            .map(|w| format!("{}: {}", w.code, w.detail))
            .collect::<Vec<_>>()
            .join("; ");
        h.push(("BDP-Warning".into(), joined));
    }
    h
}

pub fn protocol_from_headers(resp: &crate::http::HttpResponse) -> p::ProtocolMeta {
    let mut m = p::ProtocolMeta::default();
    if let Some(v) = resp.header_value("bdp-rev") {
        m.rev = Some(p::Rev(Arc::from(v)));
    }
    if let Some(v) = resp.header_value("bdp-head") {
        m.head = v.parse().ok();
    }
    if let Some(v) = resp.header_value("bdp-transaction") {
        m.transaction = Some(p::Transaction(Arc::from(v)));
    }
    if let Some(v) = resp.header_value("bdp-cursor") {
        m.cursor = Some(p::Cursor(Bytes::from(crate::http::pct_decode(v).into_bytes())));
    }
    if let Some(v) = resp.header_value("bdp-warning") {
        m.warnings = v
            .split("; ")
            .filter(|s| !s.is_empty())
            .map(|s| {
                let (code, detail) = s.split_once(": ").unwrap_or((s, ""));
                p::Warning { code: code.to_string(), detail: detail.to_string() }
            })
            .collect();
    }
    m
}

// ---- Write (apply write-set arm) ------------------------------------------------
// Externally tagged with the spec's arm names (bCreate/bPut/bPatch/bDelete). 1:1 with the
// trait's `Write` enum — a clean seam (NOTES §F noted this alignment).

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum WireWrite {
    #[serde(rename = "bCreate")]
    Create { draft: WireCreateRequest },
    #[serde(rename = "bPut")]
    Put { resource: WireResourceId, body: WireCreateRequest },
    #[serde(rename = "bPatch")]
    Patch {
        resource: WireResourceId,
        patch: Box<RawValue>,
        #[serde(rename = "ifMatch", skip_serializing_if = "Option::is_none", default)]
        if_match: Option<String>,
    },
    #[serde(rename = "bDelete")]
    Delete {
        resource: WireResourceId,
        #[serde(rename = "ifMatch", skip_serializing_if = "Option::is_none", default)]
        if_match: Option<String>,
    },
}

impl WireWrite {
    pub fn from_trait(w: &p::Write) -> Self {
        match w {
            p::Write::Create { id, body } => WireWrite::Create {
                draft: WireCreateRequest::from_body(id.as_ref(), body),
            },
            p::Write::Put { target, body } => WireWrite::Put {
                resource: WireResourceId::from_trait(target),
                body: WireCreateRequest::from_body(None, body),
            },
            p::Write::Patch { target, patch, if_rev } => WireWrite::Patch {
                resource: WireResourceId::from_trait(target),
                patch: raw_to_value(&patch.0),
                if_match: if_rev.as_ref().map(|r| r.0.to_string()),
            },
            p::Write::Delete { target, if_rev } => WireWrite::Delete {
                resource: WireResourceId::from_trait(target),
                if_match: if_rev.as_ref().map(|r| r.0.to_string()),
            },
        }
    }

    pub fn into_trait(self) -> p::Write {
        match self {
            WireWrite::Create { draft } => {
                let (id, body) = draft.into_body();
                p::Write::Create { id, body }
            }
            WireWrite::Put { resource, body } => {
                let (_id, body) = body.into_body();
                p::Write::Put { target: resource.to_trait(), body }
            }
            WireWrite::Patch { resource, patch, if_match } => p::Write::Patch {
                target: resource.to_trait(),
                patch: p::JsonPatch(value_to_raw(&patch)),
                if_rev: if_match.map(|s| p::Rev(Arc::from(s.as_str()))),
            },
            WireWrite::Delete { resource, if_match } => p::Write::Delete {
                target: resource.to_trait(),
                if_rev: if_match.map(|s| p::Rev(Arc::from(s.as_str()))),
            },
        }
    }
}

// ---- Problem (RFC 9457 error body) ----------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireProblem {
    pub r#type: String,
    pub title: String,
    pub status: u16,
    pub code: String,
    pub retry: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub detail: Option<String>,
}

impl WireProblem {
    /// Map a `BdpError` to (http status, Problem body).
    pub fn from_error(e: &p::BdpError) -> (u16, Self) {
        let (status, code, title, detail) = match e {
            p::BdpError::NotFound(id) => (404, "not-found", "Resource not found", Some(format!("{:?}", id))),
            p::BdpError::Erased { id, at } => (410, "erased", "Resource erased", Some(format!("{:?} at {:?}", id, at))),
            p::BdpError::RevisionMismatch { expected, found, .. } => (
                412,
                "revision-mismatch",
                "Revision precondition failed",
                Some(format!("expected {:?}, found {:?}", expected, found)),
            ),
            p::BdpError::Conflict(c) => (409, "conflict", "Constraint violation", Some(format!("{:?}", c))),
            p::BdpError::Unprocessable(m) => (422, "unprocessable", "Unprocessable request", Some(m.clone())),
            p::BdpError::CursorExpired(_) => (410, "cursor-expired", "Cursor expired", None),
            p::BdpError::Backend(m) => (500, "backend", "Backend error", Some(m.clone())),
        };
        (
            status,
            Self {
                r#type: format!("https://bdp.dev/problems/{}", code),
                title: title.to_string(),
                status,
                code: code.to_string(),
                retry: "never".to_string(),
                detail,
            },
        )
    }
}
