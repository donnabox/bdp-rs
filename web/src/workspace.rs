use super::*;
use crate::{
    binding::{Failure, Member},
    write::Refusal,
};
#[derive(Debug, PartialEq)]
pub enum FailureAt {
    Before(Failure),
    Fault(u16, &'static str),
    Unavailable,
    Unknown,
}
use FailureAt::*;

#[derive(Debug)]
pub struct ResultRow {
    pub value: Value,
    pub transaction: Option<String>,
}

fn resolved(e: Refusal) -> FailureAt {
    match e {
        Refusal::InvalidType => Before(Failure::Invalid),
        Refusal::Unsupported => Before(Failure::Unsupported),
        Refusal::InvalidState => Fault(400, "validation-failed"),
    }
}

fn reference(s: &str) -> ResourceId {
    ResourceId::head(Scope::This, Id(s.to_owned().into()))
}
fn raw(v: &Value) -> RawJson {
    RawJson(v.to_string().into())
}
fn record(
    c: &Installation,
    body: &Value,
    metadata: Option<&Value>,
) -> Result<CreateBody, FailureAt> {
    if !c.accepts(body) || metadata.is_some_and(|m| !m.is_object()) {
        return Err(Fault(400, "validation-failed"));
    }
    Ok(payload(c, body, metadata))
}

fn payload(c: &Installation, body: &Value, metadata: Option<&Value>) -> CreateBody {
    CreateBody {
        authority: Some(reference(c.authority())),
        r#type: Kind(c.member().to_owned().into()),
        body: raw(body),
        metadata: metadata.map(raw),
    }
}

fn fresh(delta: Option<&Value>) -> Result<Option<Value>, FailureAt> {
    let Some(edit) = delta else {
        return Ok(None);
    };
    match edit["kind"].as_str() {
        Some("merge" | "replace") => Ok(Some(edit["value"].clone())),
        _ => Err(Fault(400, "validation-failed")),
    }
}

impl From<BdpError> for FailureAt {
    fn from(error: BdpError) -> Self {
        match error {
            BdpError::IdentityTaken(_) => Fault(409, "identity-taken"),
            BdpError::RevisionMismatch { .. } => Fault(412, "revision-mismatch"),
            _ => Unknown,
        }
    }
}

// Core write guards. Both planners call this on the locked target head
// after admission (predicate guards are unsupported in this profile).
fn check_target(head: Option<&Revision>, args: &Value) -> Result<(), FailureAt> {
    let expected = args["ifRevision"].as_str();
    let upsert = args["upsert"] == true;
    let Some(head) = head else {
        return if upsert && expected.is_none() {
            Ok(())
        } else {
            Err(Fault(404, "resource-not-found"))
        };
    };
    // A revision-only upsert may compare the current tombstone.
    if head.operation == "delete" && !upsert {
        return Err(Fault(410, "resource-retired"));
    }
    if expected.is_some_and(|rev| rev != head.rev) {
        return Err(Fault(412, "revision-mismatch"));
    }
    Ok(())
}

fn plan(
    c: &Installation,
    m: Member,
    a: &Value,
    cut: &Journal,
) -> Result<Decision<ResultRow>, FailureAt> {
    let write = match m {
        Member::Create => {
            c.resolve_write(a, false).map_err(resolved)?;
            let requested = a.get("requestedId").map(|id| {
                let s = id["value"].as_str().unwrap().to_owned();
                if id["kind"] == "prefix" {
                    RequestedId::Prefix(s.into())
                } else {
                    RequestedId::Exact(Id(s.into()))
                }
            });
            let body = record(c, a.get("body").unwrap_or(&json!({})), a.get("metadata"))?;
            Write::Create { requested, body }
        }
        Member::Update | Member::Delete => {
            let id = a["target"]["id"].as_str().unwrap();
            if id == "sys" || id.starts_with("sys/") {
                return Err(Before(Failure::Invalid));
            }
            let old = cut.revisions.iter().rev().find(|r| r.id == id);
            let retired = old.is_some_and(|r| r.operation == "delete");
            check_target(old, a)?;
            let target = reference(id);
            let mut guards = old.map_or_else(Guards::if_absent, |r| {
                Guards::if_revision(Rev(r.rev.clone().into()))
            });
            if old.is_none() || retired {
                c.resolve_write(a, false).map_err(resolved)?;
                guards.revive = retired;
                let b = fresh(a.get("body"))?.unwrap_or_else(|| json!({}));
                let meta = fresh(a.get("metadata"))?;
                Write::Put {
                    target,
                    guards,
                    body: record(c, &b, meta.as_ref())?,
                }
            } else if m == Member::Delete {
                if a["dryRun"] == true {
                    return Ok(Decision::Preview(ResultRow {
                        value: json!({"dryRun":true,"cascadeRequired":false,"affected":[{"id":id}]}),
                        transaction: None,
                    }));
                }
                Write::Delete { target, guards }
            } else {
                let live =
                    serde_json::from_str(&old.unwrap().representation).map_err(|_| Unknown)?;
                let (b, meta) = c.edit_values(&live, a).map_err(resolved)?;
                Write::Put {
                    target,
                    guards,
                    body: record(c, &b, meta.as_ref())?,
                }
            }
        }
        _ => return Err(Before(Failure::Method)),
    };
    Ok(Decision::Apply(write))
}

include!("commit.rs");
