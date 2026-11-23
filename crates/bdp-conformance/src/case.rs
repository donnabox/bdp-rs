//! A [`Case`] — a single conformance check authored once against a [`Subject`]. [`Ctx`] hands out
//! collision-free ids so many cases share one live store, and builds valid write bodies.

use std::sync::atomic::{AtomicU64, Ordering};

use bdp_primitives::{CreateBody, Id, Kind, RawJson, ResourceId, Scope};
use bytes::Bytes;
use serde_json::Value;

use crate::caps::Requirements;
use crate::subject::Subject;
use crate::BoxFut;

/// The verdict for one (case × subject) cell.
#[derive(Clone, Debug)]
pub enum Outcome {
    Pass,
    /// A conformance violation — the detail says exactly what the spec/trait expected vs. observed.
    Fail(String),
    /// Not applicable to this subject — gated out by capabilities (reported, never a failure).
    Skip(String),
    /// The harness itself could not evaluate the case (transport/setup problem), distinct from a Fail.
    Errored(String),
}

impl Outcome {
    pub fn is_fail(&self) -> bool {
        matches!(self, Outcome::Fail(_) | Outcome::Errored(_))
    }
    pub fn tag(&self) -> &'static str {
        match self {
            Outcome::Pass => "PASS",
            Outcome::Fail(_) => "FAIL",
            Outcome::Skip(_) => "skip",
            Outcome::Errored(_) => "ERR ",
        }
    }
    pub fn detail(&self) -> &str {
        match self {
            Outcome::Pass => "",
            Outcome::Fail(d) | Outcome::Skip(d) | Outcome::Errored(d) => d,
        }
    }
}

/// Per-run context: a unique-id source (so cases never collide on a shared store) plus body builders.
pub struct Ctx {
    seq: AtomicU64,
    tag: String,
}

impl Ctx {
    pub fn new(tag: impl Into<String>) -> Self {
        Self { seq: AtomicU64::new(0), tag: tag.into() }
    }

    /// A fresh, globally-unique id for this run (e.g. `conf-fs-direct-7-hint`).
    pub fn id(&self, hint: &str) -> Id {
        let n = self.seq.fetch_add(1, Ordering::SeqCst);
        Id(format!("conf-{}-{n}-{hint}", self.tag).into())
    }

    /// A head `ResourceId` (this scope, no rev) for a fresh id.
    pub fn rid(&self, hint: &str) -> ResourceId {
        ResourceId::head(Scope::This, self.id(hint))
    }

    /// A v0.2.3 `CreateBody` — the rep envelope: `type` is the type PATH, `authority` names who
    /// defines it, and the payload goes in `body` (pre-0.2.3: `kind` / a type-ref `type` /
    /// `properties`). Mirrors the backends' own test helpers.
    pub fn body(&self, kind: &str, properties: Value, metadata: Value) -> CreateBody {
        CreateBody {
            authority: Some(ResourceId::head(Scope::This, Id(format!("BeadType:{kind}").into()))),
            r#type: Kind(kind.into()),
            body: RawJson(Bytes::from(serde_json::to_vec(&properties).unwrap())),
            metadata: Some(RawJson(Bytes::from(serde_json::to_vec(&metadata).unwrap()))),
        }
    }
}

/// A conformance case. `run` drives the subject and returns an [`Outcome`]; it is only called when
/// `requires` is satisfied by the subject's capabilities (otherwise the harness records a Skip).
pub struct Case {
    pub id: &'static str,
    pub requires: Requirements,
    pub run: for<'a> fn(&'a dyn Subject, &'a Ctx) -> BoxFut<'a, Outcome>,
}
