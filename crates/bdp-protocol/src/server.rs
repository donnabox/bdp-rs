//! The SERVER: wraps any `impl BdpScope` and exposes its primitives over the v0.2.3 HTTP binding
//! (pin `aa439827`, core.lumen Appendix D).
//!
//! Generic over `S: BdpScope` (not `dyn`): the trait's `async fn`s are not dyn-safe without boxing.
//!
//! WHAT IS ON THE WIRE, and what is deliberately not. The routes here are EXACTLY the spec's
//! primitive set — get, list, create, put, patch, delete, revisions, pull/push, export, import,
//! call, cancel. Two methods the `BdpScope` trait carries are NOT routed:
//!   * `resolve` (batch get) and `apply` (atomic write-set) are trait conveniences, not 0.2.3
//!     primitives — `batch` is on Donna's deferred list, and inventing a wire route for a deferred
//!     feature would be inventing protocol. They stay Direct-transport only.
//! `RemoteScope` correspondingly does not advertise them, so a caller is told rather than surprised:
//! an un-offered primitive is refused, not half-served.
//!
//! GUARDS ARE PRECONDITIONS, NEVER BODY (D.3). `ifRevision` comes off `If-Match`, `ifAbsent` off
//! `If-None-Match: *`, and `precondition` off `?precondition=`. So a `put` body is only ever the
//! representation and a `patch` body only ever the JSON Patch — which is what lets both stay
//! unwrapped and correctly typed.

use bdp_primitives as p;
use bdp_primitives::BdpScope;

use crate::http::{read_request, write_response, HttpRequest, HttpResponse};
use crate::route::Route;
use crate::wire::{
    WireChangeEvent, WireCreateBody, WireLink, WireProblem, WireRep, WireResourceId, WireRev,
    WireServiceDescriptor, JSON_PATCH_MEDIA_TYPE, REL_CHANGES, REL_SERVICE_DESC, REL_SERVICE_META,
};

/// The protocol version this server speaks, as reported by `GET /`.
pub const BDP_VERSION: &str = "0.2.3";

pub struct Server<S: BdpScope> {
    scope: S,
    /// The scope's public base URL (e.g. "http://127.0.0.1:PORT"). When set, `create` emits an
    /// ABSOLUTE `Location`; absent, a relative one.
    public_base: Option<String>,
}

impl<S: BdpScope> Server<S> {
    pub fn new(scope: S) -> Self {
        Self { scope, public_base: None }
    }

    /// Set the scope's public base URL so `create` can emit an absolute `Location`.
    pub fn with_public_base(mut self, base: impl Into<String>) -> Self {
        self.public_base = Some(base.into());
        self
    }

    /// Accept-and-handle loop. Sequential by design; each connection is one request/response then
    /// close. Runs until the listener errors or the future is dropped.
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

    /// Route one request and encode the outcome. Routing goes through `route::parse` on the RAW
    /// path, because the action fence is matched pre-decode.
    pub async fn handle(&self, req: HttpRequest) -> HttpResponse {
        match crate::route::parse(&req.method, &req.raw_path) {
            // ---- the discovery floor ----
            Route::ServiceDescriptor => self.do_descriptor(),
            Route::Capabilities => self.do_capabilities(),
            Route::OpenApi => self.do_openapi(),

            // ---- the id space ----
            Route::Get(id) => self.do_get(&req, &id).await,
            Route::Put(id) => self.do_put(&req, &id).await,
            Route::Patch(id) => self.do_patch(&req, &id).await,
            Route::Delete(id) => self.do_delete(&req, &id).await,
            Route::Revisions(_) => not_offered("revisions is not offered by this binding"),

            // ---- scope-level ----
            Route::Create => self.do_create(&req).await,
            Route::List => self.do_list(&req).await,
            Route::Export => not_offered("export is not offered by this binding"),
            Route::Import => not_offered("import is not offered by this binding"),

            // ---- the changefeed channel ----
            Route::Pull => self.do_changes(&req).await,
            Route::Push => not_offered("push is not offered by this binding"),

            // ---- operations ----
            Route::Call(_) => not_offered("call is not offered by this binding"),
            Route::Cancel(_) => not_offered("cancel is not offered by this binding"),

            // ---- the OPTIONAL body-form spill ----
            // This scope does not advertise `bodyFormSpill`, and the spec is explicit about what
            // that means: an over-budget guard is REFUSED with `request-too-large`, never quietly
            // accepted through a route the capabilities deny. "An optional feature is never
            // half-present."
            Route::SpillWrite { .. } | Route::SpillList | Route::SpillGet(_) => {
                let (status, prob) = WireProblem::from_error(&p::BdpError::RequestTooLarge {
                    capability: "bodyFormSpill".into(),
                    detail: "this scope does not advertise the body-form spill; send the guard on \
                             the request line"
                        .into(),
                });
                problem(status, prob)
            }

            // An unknown action to the right of the fence is a 404 — never a resource read.
            Route::Unroutable => problem(
                404,
                WireProblem::of(404, "resource-not-found", "No such route", Some(format!("{} {}", req.method, req.path))),
            ),
        }
    }

    // ---- discovery (D.2) --------------------------------------------------------

    /// `GET /` — a thin signpost. The fixed PATHS are load-bearing; the links mirror them as an
    /// optional convenience, and the body is authoritative over the `Link` header.
    fn do_descriptor(&self) -> HttpResponse {
        let desc = WireServiceDescriptor {
            bdp: BDP_VERSION.to_string(),
            scope: None,
            base: self.public_base.clone(),
            links: vec![
                WireLink { rel: REL_SERVICE_DESC.into(), href: "/bdp/openapi".into() },
                WireLink { rel: REL_SERVICE_META.into(), href: "/sys/capabilities".into() },
                WireLink { rel: REL_CHANGES.into(), href: "/sys/changes".into() },
            ],
        };
        let body = serde_json::to_vec(&desc).unwrap();
        HttpResponse::json(200, body).header(
            "link",
            "</bdp/openapi>; rel=\"service-desc\", </sys/capabilities>; rel=\"service-meta\", \
             </sys/changes>; rel=\"tag:bdp.dev,2026:rel/changes\"",
        )
    }

    /// `GET /sys/capabilities` — the scope's live capabilities, as a `get` on a bead would read
    /// them. Advertising the wrapped scope's REAL set is what makes advertised⟹implemented
    /// checkable, and what lets a `RemoteScope` proxy instead of guess.
    fn do_capabilities(&self) -> HttpResponse {
        // TWO LEVELS, per core.lumen#Capabilities: the per-primitive set under `core`, and the
        // scope-wide traits under `scope`. The scope half is what tells a client whether to expect
        // pinned refs and whether a retired id is 410 or 404 — facts it must read EVERY answer
        // against, which is why they are required fields here rather than presence markers.
        let doc = crate::wire::WireCapabilitiesDoc {
            core: crate::wire::caps_to_wire(&self.scope.capabilities()),
            scope: crate::wire::WireScopeCapabilities::from_trait(&self.scope.scope_capabilities()),
        };
        HttpResponse::json(200, serde_json::to_vec(&doc).unwrap())
    }

    /// `GET /bdp/openapi` — the static contract. This binding does not ship the generated document
    /// (it is projected from core.lumen by the spec toolchain, not written here), so the route
    /// exists and says so rather than 404-ing a path a client may hardcode.
    fn do_openapi(&self) -> HttpResponse {
        problem(
            501,
            WireProblem::of(
                501,
                "capability-not-supported",
                "No static OpenAPI document",
                Some("this binding does not serve /bdp/openapi; the document is generated from the \
                      specification source"
                    .into()),
            ),
        )
    }

    // ---- reads ------------------------------------------------------------------

    async fn do_get(&self, req: &HttpRequest, id: &str) -> HttpResponse {
        let rid = resource_id_from(id, req.query.get("revision").map(|s| s.as_str()));
        match self.scope.get(&rid, None).await {
            Ok(res) if res.not_implemented => not_offered("get is not implemented by this scope"),
            Ok(res) => {
                let protocol = res.protocol.clone();
                match res.value {
                    Some(rep) => {
                        let wire = WireRep::from_trait(&rep);
                        let body = serde_json::to_vec(&wire).unwrap();
                        let mut r = attach(HttpResponse::json(200, body), &protocol);
                        // The representation carries its own rev; surface it as the read's
                        // validator when the envelope didn't already.
                        if protocol.rev.is_none() {
                            if let Some(rv) = rep.id.rev.as_ref() {
                                r = r.header("ETag", &format!("\"{}\"", rv.0));
                            }
                        }
                        r
                    }
                    None => not_offered("get is not implemented by this scope"),
                }
            }
            Err(e) => problem_response(&e),
        }
    }

    /// `GET /-/list` — `?where=` is the flat-AND Filter as URL-encoded JSON, plus the paging params.
    async fn do_list(&self, req: &HttpRequest) -> HttpResponse {
        let filter = match req.query.get("where") {
            Some(s) => match crate::wire::filter_from_json(s) {
                Ok(f) => f,
                Err(e) => return bad_param("where", &e),
            },
            None => p::Filter::default(),
        };
        let page = match page_from_query(req) {
            Ok(pg) => pg,
            Err(resp) => return resp,
        };
        match self.scope.list(&filter, page).await {
            Ok(res) if res.not_implemented => not_offered("list is not implemented by this scope"),
            Ok(res) => {
                let ids = res.value.unwrap_or_default();
                let wire: Vec<WireResourceId> = ids.iter().map(WireResourceId::from_trait).collect();
                attach(HttpResponse::json(200, serde_json::to_vec(&wire).unwrap()), &res.protocol)
            }
            Err(e) => problem_response(&e),
        }
    }

    /// `GET /sys/changes` — the built-in changefeed, read as `pull` over a channel resource.
    async fn do_changes(&self, req: &HttpRequest) -> HttpResponse {
        let filter = match req.query.get("where") {
            Some(s) => match crate::wire::filter_from_json(s) {
                Ok(f) => Some(f),
                Err(e) => return bad_param("where", &e),
            },
            None => None,
        };
        let page = match page_from_query(req) {
            Ok(pg) => pg,
            Err(resp) => return resp,
        };
        match self.scope.changes(page, filter.as_ref(), None).await {
            Ok(res) if res.not_implemented => not_offered("the changefeed is not implemented by this scope"),
            Ok(res) => {
                let evs = res.value.unwrap_or_default();
                let wire: Vec<WireChangeEvent> = evs.iter().map(WireChangeEvent::from_trait).collect();
                attach(HttpResponse::json(200, serde_json::to_vec(&wire).unwrap()), &res.protocol)
            }
            Err(e) => problem_response(&e),
        }
    }

    // ---- writes -----------------------------------------------------------------

    /// `POST /-/create` — 201 with `Location` naming the new resource.
    async fn do_create(&self, req: &HttpRequest) -> HttpResponse {
        let body: WireCreateBody = match serde_json::from_slice(&req.body) {
            Ok(w) => w,
            // `create` input is CLOSED, so an unknown envelope member lands here as a refusal
            // rather than being ignored.
            Err(e) => return malformed(&format!("bad create body: {e}")),
        };
        // The id may be proposed in the query string; the body is only ever the representation.
        let proposed = req.query.get("id").map(|s| p::Id(std::sync::Arc::from(s.as_str())));
        if let Some(id) = &proposed {
            if let Some(resp) = reject_fence_id(&id.0) {
                return resp;
            }
        }
        match self.scope.create(proposed, body.into_trait()).await {
            Ok(res) if res.not_implemented => not_offered("create is not implemented by this scope"),
            Ok(res) => match res.value.as_ref() {
                Some(reference) => {
                    let wire = pinned_ref(reference, &res.protocol);
                    let loc = match &self.public_base {
                        Some(base) => format!("{base}{}", crate::route::id_target(&wire.id)),
                        None => crate::route::id_target(&wire.id),
                    };
                    let out = serde_json::to_vec(&wire).unwrap();
                    attach(HttpResponse::json(201, out).header("location", &loc), &res.protocol)
                }
                None => not_offered("create is not implemented by this scope"),
            },
            Err(e) => problem_response(&e),
        }
    }

    /// `PUT /{id}` — the body is EXACTLY the representation; every guard rides the request line.
    async fn do_put(&self, req: &HttpRequest, id: &str) -> HttpResponse {
        if let Some(resp) = reject_fence_id(id) {
            return resp;
        }
        let body: WireCreateBody = match serde_json::from_slice(&req.body) {
            Ok(w) => w,
            Err(e) => return malformed(&format!("bad representation: {e}")),
        };
        let guards = match guards_from(req, true) {
            Ok(g) => g,
            Err(resp) => return resp,
        };
        let target = resource_id_from(id, None);
        match self.scope.put(target, body.into_trait(), guards).await {
            Ok(res) if res.not_implemented => not_offered("put is not implemented by this scope"),
            Ok(res) => write_ok(&res),
            Err(e) => problem_response(&e),
        }
    }

    /// `PATCH /{id}` — the body is EXACTLY the JSON Patch, and its media type is REQUIRED to be
    /// `application/json-patch+json`: another type faults 415, so an RFC 7396 merge-patch is never
    /// silently applied as though it were RFC 6902.
    async fn do_patch(&self, req: &HttpRequest, id: &str) -> HttpResponse {
        match req.content_type().as_deref() {
            Some(JSON_PATCH_MEDIA_TYPE) => {}
            other => {
                return problem(
                    415,
                    WireProblem::of(
                        415,
                        "invalid-parameter",
                        "Unsupported media type for patch",
                        Some(format!(
                            "a direct patch body must be {JSON_PATCH_MEDIA_TYPE}, got {}",
                            other.unwrap_or("none")
                        )),
                    ),
                )
            }
        }
        let guards = match guards_from(req, false) {
            Ok(g) => g,
            Err(resp) => return resp,
        };
        let target = resource_id_from(id, None);
        let patch = p::JsonPatch(p::RawJson(bytes::Bytes::copy_from_slice(&req.body)));
        match self.scope.patch(target, patch, guards).await {
            Ok(res) if res.not_implemented => not_offered("patch is not implemented by this scope"),
            Ok(res) => write_ok(&res),
            Err(e) => problem_response(&e),
        }
    }

    /// `DELETE /{id}` — no body; the guard rides the request line. Returns the tombstone `Rev` as a
    /// minimal self-describing object, not a raw JSON string.
    async fn do_delete(&self, req: &HttpRequest, id: &str) -> HttpResponse {
        let guards = match guards_from(req, false) {
            Ok(g) => g,
            Err(resp) => return resp,
        };
        let target = resource_id_from(id, None);
        match self.scope.delete(target, guards).await {
            Ok(res) if res.not_implemented => not_offered("delete is not implemented by this scope"),
            Ok(res) => {
                let rev = res
                    .value
                    .as_ref()
                    .and_then(|r| r.rev.as_ref().map(|v| v.0.to_string()))
                    .or_else(|| res.protocol.rev.as_ref().map(|v| v.0.to_string()))
                    // An unversioned scope mints no tombstone revision, so there is none to report.
                    .unwrap_or_default();
                let out = serde_json::to_vec(&WireRev { rev }).unwrap();
                attach(HttpResponse::json(200, out), &res.protocol)
            }
            Err(e) => problem_response(&e),
        }
    }
}

// ---- helpers --------------------------------------------------------------------

/// Attach the `BdpResult` protocol-meta as the D.6 reply-context headers.
fn attach(mut resp: HttpResponse, meta: &p::ProtocolMeta) -> HttpResponse {
    for (k, v) in crate::wire::protocol_to_headers(meta) {
        resp = resp.header(&k, &v);
    }
    resp
}

fn resource_id_from(id: &str, revision: Option<&str>) -> p::ResourceId {
    p::ResourceId {
        scope: p::Scope::This,
        id: p::Id(std::sync::Arc::from(id)),
        rev: revision.map(|r| p::Rev(std::sync::Arc::from(r))),
    }
}

/// Lift the three write guards off the request line. `ifAbsent` is `put`-only, so this refuses it
/// elsewhere rather than passing it down to be ignored.
fn guards_from(req: &HttpRequest, is_put: bool) -> Result<p::Guards, HttpResponse> {
    let mut g = p::Guards::default();

    // `If-Match: "<Rev>"` — a double-quoted STRONG entity-tag (RFC 9110 §8.8.3).
    if let Some(v) = req.header("if-match") {
        let v = v.trim();
        if v == "*" {
            return Err(bad_param("If-Match", "`If-Match: *` is not a BDP guard; use a quoted revision"));
        }
        if !(v.starts_with('"') && v.ends_with('"') && v.len() >= 2) {
            return Err(bad_param(
                "If-Match",
                "the revision guard must be a double-quoted strong entity-tag, e.g. If-Match: \"rev-3\"",
            ));
        }
        g.if_revision = Some(p::Rev(std::sync::Arc::from(v.trim_matches('"'))));
    }

    // `If-None-Match: *` — create-if-absent, and ONLY that form.
    if let Some(v) = req.header("if-none-match") {
        if v.trim() != "*" {
            return Err(bad_param(
                "If-None-Match",
                "the only BDP form is `If-None-Match: *` (create-if-absent)",
            ));
        }
        if !is_put {
            return Err(bad_param(
                "If-None-Match",
                "create-if-absent is a `put` guard; this operation must not carry it",
            ));
        }
        g.if_absent = true;
    }

    // `?precondition=<Filter>` — the state guard, in the same grammar `list.where` uses.
    if let Some(s) = req.query.get("precondition") {
        match crate::wire::filter_from_json(s) {
            Ok(f) => g.precondition = Some(f),
            Err(e) => return Err(bad_param("precondition", &e)),
        }
    }
    Ok(g)
}

fn page_from_query(req: &HttpRequest) -> Result<p::Page, HttpResponse> {
    let mut pg = p::Page::default();
    // `after` (Cursor) XOR `from` (Ordinal) — there is no revision-keyed read cursor.
    if let Some(v) = req.query.get("after") {
        pg.after = Some(p::Cursor(bytes::Bytes::from(crate::http::b64url_decode(v))));
    }
    if let Some(v) = req.query.get("from") {
        match v.parse::<u64>() {
            Ok(n) => pg.from = Some(p::Ordinal(n)),
            Err(_) => return Err(bad_param("from", "must be an ordinal (a non-negative integer)")),
        }
    }
    if pg.after.is_some() && pg.from.is_some() {
        return Err(bad_param("after", "`after` (cursor) and `from` (ordinal) are exclusive"));
    }
    if let Some(v) = req.query.get("limit") {
        match v.parse::<u32>() {
            Ok(n) => pg.limit = Some(n),
            Err(_) => return Err(bad_param("limit", "must be a non-negative integer")),
        }
    }
    Ok(pg)
}

/// The pinned ref a write returns: the written id whose `rev` is the minted revision.
fn pinned_ref(reference: &p::ResourceId, meta: &p::ProtocolMeta) -> WireResourceId {
    let mut wire = WireResourceId::from_trait(reference);
    if wire.rev.is_none() {
        if let Some(rev) = &meta.rev {
            wire.rev = Some(rev.0.to_string());
        }
    }
    wire
}

fn write_ok(res: &p::BdpResult<p::ResourceId>) -> HttpResponse {
    match res.value.as_ref() {
        Some(reference) => {
            let wire = pinned_ref(reference, &res.protocol);
            attach(HttpResponse::json(200, serde_json::to_vec(&wire).unwrap()), &res.protocol)
        }
        None => not_offered("the scope returned no value for this write"),
    }
}

/// An id carrying a bare `-` segment is unaddressable — that segment IS the action fence, matched
/// pre-decode, so no encoding of it round-trips. A write minting one is refused rather than stored
/// unreachable.
fn reject_fence_id(id: &str) -> Option<HttpResponse> {
    if crate::route::id_segment_is_bare_fence(id) {
        return Some(bad_param(
            "id",
            "an id segment may not be a bare `-`: that segment is the action fence, so such an id \
             could never be addressed",
        ));
    }
    None
}

fn problem(status: u16, prob: WireProblem) -> HttpResponse {
    let mut r = HttpResponse::new(status);
    r.headers.push(("content-type".into(), "application/problem+json".into()));
    r.body = serde_json::to_vec(&prob).unwrap();
    r
}

fn problem_response(e: &p::BdpError) -> HttpResponse {
    let (status, prob) = WireProblem::from_error(e);
    problem(status, prob)
}

fn malformed(detail: &str) -> HttpResponse {
    problem(400, WireProblem::of(400, "malformed-request", "Malformed request", Some(detail.to_string())))
}

fn bad_param(name: &str, detail: &str) -> HttpResponse {
    problem(
        400,
        WireProblem::of(400, "invalid-parameter", "Invalid parameter", Some(format!("{name}: {detail}"))),
    )
}

/// A primitive this binding or scope does not offer. `capability-not-supported` is the spec's code
/// for a request needing an un-offered primitive — a client reads the advertisement once and never
/// has to guess, so this should be unreachable for a well-behaved one.
fn not_offered(detail: &str) -> HttpResponse {
    problem(
        501,
        WireProblem::of(501, "capability-not-supported", "Capability not supported", Some(detail.to_string())),
    )
}
