//! The CLIENT: `RemoteScope` IS a `BdpScope`, calling a `Server` over HTTP. The symmetry is the
//! point — a remote scope substitutes for a local one at the same trait. It overrides only the
//! primitives the spike maps (get/create/put/patch/delete); every other primitive inherits the
//! trait's `not_implemented` default, so `capabilities()` advertises exactly the mapped set
//! (à la carte, mirroring the spec floor).

use std::sync::Arc;

use bdp_primitives as p;
use bdp_primitives::BdpScope;

use crate::http::{pct_encode, send, Outgoing};
use crate::wire::{WireCreateRequest, WireProblem, WireRepresentation, WireResourceId};

pub struct RemoteScope {
    host: String, // "127.0.0.1:PORT"
}

impl RemoteScope {
    /// `host` is "ip:port" of the `Server`. (A full impl would take the scope's base URL and
    /// read `discovery`; the spike pins one scope == one server root.)
    pub fn new(host: impl Into<String>) -> Self {
        Self { host: host.into() }
    }

    async fn request(
        &self,
        method: &str,
        target: &str,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> Result<crate::http::HttpResponse, p::BdpError> {
        send(Outgoing { method, host: &self.host, target, headers, body })
            .await
            .map_err(|e| p::BdpError::Backend(format!("transport: {e}")))
    }
}

fn target_for(id: &p::Id, rev: Option<&p::Rev>) -> String {
    match rev {
        Some(r) => format!("/{}?revision={}", pct_encode(&id.0), pct_encode(&r.0)),
        None => format!("/{}", pct_encode(&id.0)),
    }
}

/// Decode a non-2xx response into a `BdpError`, using the Problem `code` when present.
fn error_from(status: u16, body: &[u8], rid: &p::ResourceId) -> p::BdpError {
    let code = serde_json::from_slice::<WireProblem>(body).ok().map(|pb| pb.code);
    match (status, code.as_deref()) {
        (404, _) => p::BdpError::NotFound(rid.clone()),
        (410, Some("cursor-expired")) => p::BdpError::CursorExpired(p::Cursor(bytes::Bytes::new())),
        (410, _) => p::BdpError::Erased { id: rid.clone(), at: rid.rev.clone().unwrap_or(p::Rev(Arc::from(""))) },
        (412, _) => p::BdpError::RevisionMismatch {
            id: rid.clone(),
            expected: rid.rev.clone().unwrap_or(p::Rev(Arc::from(""))),
            found: None,
        },
        (409, _) => p::BdpError::Conflict(p::ConstraintViolation::Cardinality {
            fromprop: String::new(),
            detail: format!("server returned 409 {:?}", code),
        }),
        (422, _) => p::BdpError::Unprocessable(format!("server returned 422 {:?}", code)),
        (s, c) => p::BdpError::Backend(format!("http {s} {:?}", c)),
    }
}

/// Decode a write response (pinned ref body) into a `WriteResult`. FRICTION: `created`/`op` are
/// NOT in the body — they are inferred from the HTTP status / caller's op. For `put` the status
/// (200) can't distinguish create-vs-update, so `op` here is a best-effort synthesis: the local
/// `WriteResult` is NOT faithfully reconstructable through the wire. (See NOTES.md.)
fn write_result(body: &[u8], created: bool, op: p::ChangeOp) -> Result<p::BdpResult<p::WriteResult>, p::BdpError> {
    let wref: WireResourceId = serde_json::from_slice(body)
        .map_err(|e| p::BdpError::Backend(format!("bad write response: {e}")))?;
    let rev = wref.rev.clone().map(|s| p::Rev(Arc::from(s.as_str())));
    let reference = wref.to_trait();
    let mut res = p::BdpResult::ok(p::WriteResult { reference, created, op });
    res.protocol.rev = rev;
    Ok(res)
}

impl BdpScope for RemoteScope {
    fn capabilities(&self) -> Vec<p::PrimitiveCapabilities> {
        use p::*;
        vec![
            PrimitiveCapabilities::Get(GetCaps { selector: false }),
            PrimitiveCapabilities::Create(CreateCaps { server_allocates_id: true, client_proposed_id: true }),
            PrimitiveCapabilities::Put(PutCaps {}),
            PrimitiveCapabilities::Patch(PatchCaps { if_match: true }),
            PrimitiveCapabilities::Delete(DeleteCaps { if_match: true }),
        ]
    }

    async fn get(
        &self,
        r: &p::ResourceId,
        _selector: Option<&p::Selector>,
    ) -> Result<p::BdpResult<p::Representation>, p::BdpError> {
        let target = target_for(&r.id, r.rev.as_ref());
        let resp = self.request("GET", &target, vec![], vec![]).await?;
        if resp.status == 200 {
            let wire: WireRepresentation = serde_json::from_slice(&resp.body)
                .map_err(|e| p::BdpError::Backend(format!("bad representation: {e}")))?;
            let rep = wire.to_trait();
            let mut res = p::BdpResult::ok(rep.clone());
            res.protocol.rev = rep.id().rev.clone();
            Ok(res)
        } else {
            Err(error_from(resp.status, &resp.body, r))
        }
    }

    async fn create(
        &self,
        id: Option<p::Id>,
        body: p::CreateBody,
    ) -> Result<p::BdpResult<p::WriteResult>, p::BdpError> {
        let wreq = WireCreateRequest::from_body(id.as_ref(), &body);
        let payload = serde_json::to_vec(&wreq).unwrap();
        let headers = vec![("content-type".into(), "application/json".into())];
        let resp = self.request("POST", "/", headers, payload).await?;
        if resp.status == 201 {
            write_result(&resp.body, true, p::ChangeOp::Create)
        } else {
            let rid = p::ResourceId::head(p::Scope::This, id.unwrap_or(p::Id(Arc::from(""))));
            Err(error_from(resp.status, &resp.body, &rid))
        }
    }

    async fn put(
        &self,
        target: p::ResourceId,
        body: p::CreateBody,
    ) -> Result<p::BdpResult<p::WriteResult>, p::BdpError> {
        let wreq = WireCreateRequest::from_body(None, &body);
        let payload = serde_json::to_vec(&wreq).unwrap();
        let headers = vec![("content-type".into(), "application/json".into())];
        let t = target_for(&target.id, None);
        let resp = self.request("PUT", &t, headers, payload).await?;
        if resp.status == 200 {
            // op synthesized as Update (see write_result FRICTION note).
            write_result(&resp.body, false, p::ChangeOp::Update)
        } else {
            Err(error_from(resp.status, &resp.body, &target))
        }
    }

    async fn patch(
        &self,
        target: p::ResourceId,
        patch: p::JsonPatch,
        if_rev: Option<p::Rev>,
    ) -> Result<p::BdpResult<p::WriteResult>, p::BdpError> {
        let mut headers = vec![("content-type".into(), "application/json-patch+json".into())];
        if let Some(rev) = &if_rev {
            headers.push(("if-match".into(), rev.0.to_string()));
        }
        let t = target_for(&target.id, None);
        let resp = self.request("PATCH", &t, headers, patch.0 .0.to_vec()).await?;
        if resp.status == 200 {
            write_result(&resp.body, false, p::ChangeOp::Update)
        } else {
            Err(error_from(resp.status, &resp.body, &target))
        }
    }

    async fn delete(
        &self,
        target: p::ResourceId,
        if_rev: Option<p::Rev>,
    ) -> Result<p::BdpResult<p::WriteResult>, p::BdpError> {
        let mut headers = vec![];
        if let Some(rev) = &if_rev {
            headers.push(("if-match".into(), rev.0.to_string()));
        }
        let t = target_for(&target.id, None);
        let resp = self.request("DELETE", &t, headers, vec![]).await?;
        if resp.status == 200 {
            write_result(&resp.body, false, p::ChangeOp::Delete)
        } else {
            Err(error_from(resp.status, &resp.body, &target))
        }
    }
}
