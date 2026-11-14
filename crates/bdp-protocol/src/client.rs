//! The CLIENT: `RemoteScope` IS a `BdpScope`, calling a `Server` over HTTP. The symmetry is the
//! point — a remote scope substitutes for a local one at the same trait. It overrides only the
//! primitives the spike maps (get/create/put/patch/delete); every other primitive inherits the
//! trait's `not_implemented` default, so `capabilities()` advertises exactly the mapped set
//! (à la carte, mirroring the spec floor).

use std::sync::Arc;

use bdp_primitives as p;
use bdp_primitives::BdpScope;

use crate::http::{pct_encode, send, Outgoing};
use crate::wire::{WireCreateRequest, WireProblem, WireRepresentation, WireResourceId, WireWrite};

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

/// Decode a write response (the bare pinned ref body) into the trait's write return. RESOLVED
/// (RECONCILE §1): the write return is now just the pinned `ResourceId` (rev = minted revision),
/// so `RemoteScope` reproduces it faithfully — no `created`/`op` synthesis. Create-vs-update is
/// read from the changefeed (`ChangeEvent.op`) when a caller needs it.
fn write_result(resp: &crate::http::HttpResponse) -> Result<p::BdpResult<p::ResourceId>, p::BdpError> {
    let wref: WireResourceId = serde_json::from_slice(&resp.body)
        .map_err(|e| p::BdpError::Backend(format!("bad write response: {e}")))?;
    let reference = wref.to_trait();
    let mut res = p::BdpResult::ok(reference);
    // Envelope round-trips via BDP-* headers; fall back to the ref's own rev.
    res.protocol = crate::wire::protocol_from_headers(resp);
    if res.protocol.rev.is_none() {
        res.protocol.rev = res.value.as_ref().and_then(|r| r.rev.clone());
    }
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
            PrimitiveCapabilities::Apply(ApplyCaps { max_writes: None, acyclicity: false }),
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
            // Envelope round-trips via BDP-* headers; fall back to the representation's own rev.
            res.protocol = crate::wire::protocol_from_headers(&resp);
            if res.protocol.rev.is_none() {
                res.protocol.rev = rep.id().rev.clone();
            }
            Ok(res)
        } else {
            Err(error_from(resp.status, &resp.body, r))
        }
    }

    async fn apply(
        &self,
        writes: &[p::Write],
    ) -> Result<p::BdpResult<Vec<p::ResourceId>>, p::BdpError> {
        let wwrites: Vec<WireWrite> = writes.iter().map(WireWrite::from_trait).collect();
        let payload = serde_json::to_vec(&wwrites).unwrap();
        let headers = vec![("content-type".into(), "application/json".into())];
        // Recommended route: the custom-method form (unambiguous — see route.rs / BINDING.md).
        let resp = self.request("POST", "/:apply", headers, payload).await?;
        if resp.status == 200 {
            let wrefs: Vec<WireResourceId> = serde_json::from_slice(&resp.body)
                .map_err(|e| p::BdpError::Backend(format!("bad apply response: {e}")))?;
            let refs = wrefs.into_iter().map(|w| w.to_trait()).collect();
            let mut res = p::BdpResult::ok(refs);
            res.protocol = crate::wire::protocol_from_headers(&resp);
            Ok(res)
        } else {
            let rid = p::ResourceId::head(p::Scope::This, p::Id(Arc::from("")));
            Err(error_from(resp.status, &resp.body, &rid))
        }
    }

    async fn create(
        &self,
        id: Option<p::Id>,
        body: p::CreateBody,
    ) -> Result<p::BdpResult<p::ResourceId>, p::BdpError> {
        let wreq = WireCreateRequest::from_body(id.as_ref(), &body);
        let payload = serde_json::to_vec(&wreq).unwrap();
        let headers = vec![("content-type".into(), "application/json".into())];
        let resp = self.request("POST", "/", headers, payload).await?;
        if resp.status == 201 {
            write_result(&resp)
        } else {
            let rid = p::ResourceId::head(p::Scope::This, id.unwrap_or(p::Id(Arc::from(""))));
            Err(error_from(resp.status, &resp.body, &rid))
        }
    }

    async fn put(
        &self,
        target: p::ResourceId,
        body: p::CreateBody,
    ) -> Result<p::BdpResult<p::ResourceId>, p::BdpError> {
        let wreq = WireCreateRequest::from_body(None, &body);
        let payload = serde_json::to_vec(&wreq).unwrap();
        let headers = vec![("content-type".into(), "application/json".into())];
        let t = target_for(&target.id, None);
        let resp = self.request("PUT", &t, headers, payload).await?;
        if resp.status == 200 {
            write_result(&resp)
        } else {
            Err(error_from(resp.status, &resp.body, &target))
        }
    }

    async fn patch(
        &self,
        target: p::ResourceId,
        patch: p::JsonPatch,
        if_rev: Option<p::Rev>,
    ) -> Result<p::BdpResult<p::ResourceId>, p::BdpError> {
        let mut headers = vec![("content-type".into(), "application/json-patch+json".into())];
        if let Some(rev) = &if_rev {
            headers.push(("if-match".into(), rev.0.to_string()));
        }
        let t = target_for(&target.id, None);
        let resp = self.request("PATCH", &t, headers, patch.0 .0.to_vec()).await?;
        if resp.status == 200 {
            write_result(&resp)
        } else {
            Err(error_from(resp.status, &resp.body, &target))
        }
    }

    async fn delete(
        &self,
        target: p::ResourceId,
        if_rev: Option<p::Rev>,
    ) -> Result<p::BdpResult<p::ResourceId>, p::BdpError> {
        let mut headers = vec![];
        if let Some(rev) = &if_rev {
            headers.push(("if-match".into(), rev.0.to_string()));
        }
        let t = target_for(&target.id, None);
        let resp = self.request("DELETE", &t, headers, vec![]).await?;
        if resp.status == 200 {
            write_result(&resp)
        } else {
            Err(error_from(resp.status, &resp.body, &target))
        }
    }
}
