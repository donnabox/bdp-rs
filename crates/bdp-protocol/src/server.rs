//! The SERVER: wraps any `impl BdpScope` and exposes its primitives over HTTP per the pinned
//! wire mapping (inline `/// openapi` markers in `bdp.lumen` @ b555931c).
//!
//! Spike coverage = the single-resource core: get / create / put / patch / delete. The
//! scope-level and streaming ops (list, revisions, pull, apply, eval, export, import, call,
//! cancel) answer `501` and are logged as unmapped in `NOTES.md`.
//!
//! Generic over `S: BdpScope` (not `dyn`): the trait's `async fn`s are not dyn-safe without
//! boxing, and a spike needs no runtime polymorphism.

use bdp_primitives as p;
use bdp_primitives::BdpScope;

use crate::http::{read_request, write_response, HttpRequest, HttpResponse};
use crate::wire::{WireCreateRequest, WireProblem, WireRepresentation, WireResourceId};

pub struct Server<S: BdpScope> {
    scope: S,
}

impl<S: BdpScope> Server<S> {
    pub fn new(scope: S) -> Self {
        Self { scope }
    }

    /// Accept-and-handle loop. Sequential by design (spike); each connection is one
    /// request/response then close. Runs until the listener errors or the future is dropped.
    pub async fn serve(&self, listener: tokio::net::TcpListener) -> std::io::Result<()> {
        loop {
            let (mut stream, _peer) = listener.accept().await?;
            match read_request(&mut stream).await {
                Ok(req) => {
                    let resp = self.handle(req).await;
                    let _ = write_response(&mut stream, &resp).await;
                }
                Err(_) => { /* malformed request: drop the connection */ }
            }
        }
    }

    /// Route one request to a primitive and encode the outcome.
    pub async fn handle(&self, req: HttpRequest) -> HttpResponse {
        let id_seg = req.path.trim_start_matches('/').to_string();
        let is_root = id_seg.is_empty();

        match (req.method.as_str(), is_root) {
            ("GET", false) => self.do_get(&req, &id_seg).await,
            ("POST", true) => self.do_create(&req).await,
            ("PUT", false) => self.do_put(&req, &id_seg).await,
            ("PATCH", false) => self.do_patch(&req, &id_seg).await,
            ("DELETE", false) => self.do_delete(&req, &id_seg).await,
            ("GET", true) => unmapped("list / export / discovery not mapped in the spike"),
            ("POST", false) => unmapped("call on operation not mapped in the spike"),
            _ => HttpResponse::json(400, problem_body(400, "bad-request", "Unroutable request")),
        }
    }

    async fn do_get(&self, req: &HttpRequest, id_seg: &str) -> HttpResponse {
        let rid = resource_id_from(id_seg, req.query.get("revision").map(|s| s.as_str()));
        match self.scope.get(&rid, None).await {
            Ok(res) => match res.value {
                Some(rep) => {
                    let wire = WireRepresentation::from_trait(&rep);
                    let body = serde_json::to_vec(&wire).unwrap();
                    let mut r = HttpResponse::json(200, body);
                    if let Some(rv) = rep_rev(&rep) {
                        r = r.header("etag", &rv);
                    }
                    r
                }
                None => unmapped("get not implemented by this scope"),
            },
            Err(e) => problem_response(&e),
        }
    }

    async fn do_create(&self, req: &HttpRequest) -> HttpResponse {
        let wreq: WireCreateRequest = match serde_json::from_slice(&req.body) {
            Ok(w) => w,
            Err(e) => return HttpResponse::json(400, problem_body(400, "bad-request", &format!("bad CreateRequest: {e}"))),
        };
        let (proposed, body) = wreq.into_body();
        match self.scope.create(proposed, body).await {
            Ok(res) if res.not_implemented => unmapped("create not implemented by this scope"),
            Ok(res) => {
                let (wire, loc) = write_result_wire(&res);
                let body = serde_json::to_vec(&wire).unwrap();
                HttpResponse::json(201, body).header("location", &loc)
            }
            Err(e) => problem_response(&e),
        }
    }

    async fn do_put(&self, req: &HttpRequest, id_seg: &str) -> HttpResponse {
        let wreq: WireCreateRequest = match serde_json::from_slice(&req.body) {
            Ok(w) => w,
            Err(e) => return HttpResponse::json(400, problem_body(400, "bad-request", &format!("bad CreateRequest: {e}"))),
        };
        let target = resource_id_from(id_seg, None);
        let (_proposed, body) = wreq.into_body(); // FRICTION: body may ALSO carry `id`; URL wins for put
        match self.scope.put(target, body).await {
            Ok(res) if res.not_implemented => unmapped("put not implemented by this scope"),
            Ok(res) => {
                let (wire, _loc) = write_result_wire(&res);
                let body = serde_json::to_vec(&wire).unwrap();
                HttpResponse::json(200, body)
            }
            Err(e) => problem_response(&e),
        }
    }

    async fn do_patch(&self, req: &HttpRequest, id_seg: &str) -> HttpResponse {
        let target = resource_id_from(id_seg, None);
        let patch = p::JsonPatch(p::RawJson(bytes::Bytes::copy_from_slice(&req.body)));
        let if_rev = req.header("if-match").map(|s| p::Rev(std::sync::Arc::from(s)));
        match self.scope.patch(target, patch, if_rev).await {
            Ok(res) if res.not_implemented => unmapped("patch not implemented by this scope"),
            Ok(res) => {
                let (wire, _loc) = write_result_wire(&res);
                HttpResponse::json(200, serde_json::to_vec(&wire).unwrap())
            }
            Err(e) => problem_response(&e),
        }
    }

    async fn do_delete(&self, req: &HttpRequest, id_seg: &str) -> HttpResponse {
        let target = resource_id_from(id_seg, None);
        let if_rev = req.header("if-match").map(|s| p::Rev(std::sync::Arc::from(s)));
        match self.scope.delete(target, if_rev).await {
            Ok(res) if res.not_implemented => unmapped("delete not implemented by this scope"),
            Ok(res) => {
                let (wire, _loc) = write_result_wire(&res);
                HttpResponse::json(200, serde_json::to_vec(&wire).unwrap())
            }
            Err(e) => problem_response(&e),
        }
    }
}

// ---- helpers --------------------------------------------------------------------

fn resource_id_from(id_seg: &str, revision: Option<&str>) -> p::ResourceId {
    p::ResourceId {
        scope: p::Scope::This,
        id: p::Id(std::sync::Arc::from(id_seg)),
        rev: revision.map(|r| p::Rev(std::sync::Arc::from(r))),
    }
}

fn rep_rev(rep: &p::Representation) -> Option<String> {
    rep.id().rev.as_ref().map(|r| r.0.to_string())
}

/// Build the wire pinned ref the write ops return. RESOLVED (RECONCILE §1): the base write return
/// is now the bare pinned `ResourceId` (rev = the minted revision), matching the wire contract.
/// `created`/`op` are no longer on the return — create-vs-update lives on the changefeed
/// (`ChangeEvent.op`), so a `RemoteScope` reproduces the write return faithfully.
fn write_result_wire(res: &p::BdpResult<p::ResourceId>) -> (WireResourceId, String) {
    let reference = res.value.as_ref().expect("write op returned no value");
    let mut wire = WireResourceId::from_trait(reference);
    if wire.rev.is_none() {
        if let Some(rev) = &res.protocol.rev {
            wire.rev = Some(rev.0.to_string());
        }
    }
    let loc = format!("/{}", wire.id);
    (wire, loc)
}

fn problem_response(e: &p::BdpError) -> HttpResponse {
    let (status, prob) = WireProblem::from_error(e);
    HttpResponse::json(status, serde_json::to_vec(&prob).unwrap())
}

fn problem_body(status: u16, code: &str, detail: &str) -> Vec<u8> {
    let prob = WireProblem {
        r#type: format!("https://bdp.dev/problems/{}", code),
        title: detail.to_string(),
        status,
        code: code.to_string(),
        retry: "never".to_string(),
        detail: Some(detail.to_string()),
    };
    serde_json::to_vec(&prob).unwrap()
}

fn unmapped(detail: &str) -> HttpResponse {
    HttpResponse::json(501, problem_body(501, "not-implemented", detail))
}
