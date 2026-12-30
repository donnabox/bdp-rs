//! The SERVER: wraps any `impl BdpScope` and exposes its primitives over the v0.2.3 HTTP binding
//! (core.lumen Appendix D).
//!
//! Generic over `S: BdpScope` (not `dyn`): the trait's `async fn`s are not dyn-safe without boxing.
//!
//! Resource reads use bounded, frozen cuts. The scope change log uses JSON Lines.
//! The binding also serves the intrinsic catalog and composes supported stdlib operations.
//!
//! GUARDS ARE PRECONDITIONS, NEVER BODY (D.3). `ifRevision` comes off `If-Match`, `ifAbsent` off
//! `If-None-Match: *`, and `precondition` off `?precondition=`. So a `put` body is only ever the
//! representation and a `patch` body only ever the JSON Patch — which is what lets both stay
//! unwrapped and correctly typed.

use bdp_primitives as p;
use bdp_primitives::BdpScope;

use crate::http::{HttpRequest, HttpResponse};
use crate::route::Route;
use crate::wire::{
    WireCreateBody, WireDeleteResult, WireProblem, WireRep, WireResourceId,
    WireServiceDescriptor, JSON_PATCH_MEDIA_TYPE, REL_CHANGES, REL_SERVICE_META,
};

/// The protocol version this server speaks, as reported by `GET /`.
pub const BDP_VERSION: &str = "0.2.3";

mod presentation;
pub(crate) mod operation;
pub struct Server<S: BdpScope> {
    operations: Option<operation::Session>,
    rc7: bool,
    rc51: bool,
    rc6: bool,
    discovery_calls: bool,
    empty_inventory: bool,
    standard_packages: bool,
    local_bearer: Option<String>,
    scope: S,
    /// The scope's public base URL (e.g. "http://127.0.0.1:PORT"). When set, `create` emits an
    /// ABSOLUTE `Location`; absent, a relative one.
    public_base: Option<String>,
    replays: std::sync::Mutex<std::collections::HashMap<[u8;32], Option<p::RawJson>>>,
    cuts: std::sync::Mutex<std::collections::VecDeque<ReadCut>>,
    /// Exports cut by `limit`, indexed by the serial their cursors carry.
    cut_exports: std::sync::Mutex<Vec<std::sync::Arc<CutExport>>>,
}

struct ReadCut {
    id: String,
    target: String,
    caller: u64,
    selection: std::collections::BTreeMap<String, String>,
    values: Vec<serde_json::Value>,
}

fn caller(req: &HttpRequest) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    req.header("authorization").hash(&mut h);
    req.header("cookie").hash(&mut h);
    h.finish()
}

fn selection(req: &HttpRequest) -> std::collections::BTreeMap<String, String> {
    req.query.iter().filter(|(k, _)| !matches!(k.as_str(), "after" | "limit"))
        .map(|(k,v)| (k.clone(), v.clone())).collect()
}

/// An export that `limit` cut: the whole stream as it stood at the first request, so every later
/// part reads the same cut. Export cuts are retained for the server lifetime.
struct CutExport {
    /// The `where` and `revisions` it was opened with. A resume may repeat them, not change them.
    filter: Option<String>,
    revisions: bool,
    /// The `ExportBegin` line, which opens the first part only.
    begin: Vec<p::ExportRecord>,
    /// Every resource line.
    rows: Vec<p::ExportRecord>,
}

impl<S: BdpScope> Server<S> {
    pub fn new(scope: S) -> Self {
        Self { scope, operations:None, rc7:false, local_bearer:None, rc51:false, rc6:false, discovery_calls:false, empty_inventory:false, standard_packages:false, replays: Default::default(), public_base: None, cuts: Default::default(), cut_exports: Default::default() }
    }

    /// Install the draft operation package in this serving session.
    pub fn with_operations(mut self, enabled: bool) -> Self {
        self.operations = enabled.then(operation::Session::default);
        self
    }

    /// Authenticate a private loopback service. Never forward the local credential.
    pub fn with_local_bearer(mut self, token: String) -> Self {
        assert!(token.len()>=32);
        self.local_bearer=Some(format!("Bearer {token}"));
        self
    }

    /// Install the common catalogs alongside legacy routes. Frozen protocol
    /// fixtures can still exercise the exact original member inventory.
    pub fn with_standard_packages(mut self) -> Self {
        self.standard_packages = true;
        self
    }

    /// Provisional intrinsic Calls are separate from the installed package.
    pub fn with_discovery_experiment(mut self, enabled: bool, empty: bool) -> Self {
        self.discovery_calls = enabled;
        self.empty_inventory = empty;
        self
    }

    /// Install the nine-operation Set 1 engineering profile.
    pub fn with_rc6(mut self, enabled:bool)->Self {
        self.rc6=enabled;
        self.rc51 |= enabled;
        self
    }

    /// Select the isolated installed Core profile before accepting requests.
    pub fn with_rc51(mut self, enabled:bool)->Self {
        self.rc51=enabled;
        self
    }

    /// Set the scope's public base URL so `create` can emit an absolute `Location`.
    pub fn with_public_base(mut self, base: impl Into<String>) -> Self {
        self.public_base = Some(base.into());
        self
    }

    /// Accept-and-handle loop. `hyper` frames the HTTP/1.1; the ROUTER IS STILL OURS.
    ///
    /// THE SPLIT IS THE POINT. `handle(HttpRequest) -> HttpResponse` is the whole protocol — every
    /// route, every status code, every Problem body — and the transport's only job is turning bytes
    /// into an `HttpRequest` and back. So this swap replaced a hand-rolled HTTP/1.1 parser (chunked
    /// bodies, header folding, keep-alive) with a maintained one, and changed nothing above it.
    ///
    /// `axum` was the obvious alternative and is NOT used, deliberately: its router would own
    /// dispatch and percent-DECODE path parameters, and [`HttpRequest::raw_path`] exists precisely
    /// because the action fence `/-/` is matched PRE-decode (core.lumen D.1). Routing on a decoded
    /// path lets a `%2D` segment forge the fence. `hyper` hands over `uri().path()` verbatim, so
    /// the fence keeps being matched on the bytes that arrived. `tests/transport_contract.rs` pins
    /// that, along with the path shapes a router normalizes — and it was written and frozen against
    /// the hand-rolled transport BEFORE this change, so it can actually disagree with the new one.
    ///
    /// STILL SEQUENTIAL, on purpose. `serve_connection` is awaited inline rather than spawned, so
    /// one connection is served at a time exactly as before. Concurrency would be a second change
    /// riding along inside a transport swap, and it is the one that could surface a backend race;
    /// it belongs in its own commit with its own evidence.
    pub async fn serve(&self, listener: tokio::net::TcpListener) -> std::io::Result<()> {
        loop {
            let (stream, _peer) = listener.accept().await?;
            self.serve_http1(stream).await;
        }
    }

    /// Serve a caller-owned Unix listener. The owner manages permissions and cleanup.
    #[cfg(unix)]
    pub async fn serve_uds(mut self, listener: tokio::net::UnixListener) -> std::io::Result<()> {
        self.public_base.get_or_insert_with(|| crate::usp::UDS_BASE.into());
        loop {
            let (stream, _) = listener.accept().await?;
            self.serve_http1(stream).await;
        }
    }

    async fn serve_http1<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(&self, stream: T) {
        let io = hyper_util::rt::TokioIo::new(stream);
        let svc = hyper::service::service_fn(|req: hyper::Request<hyper::body::Incoming>| async {
            Ok::<_, std::convert::Infallible>(self.serve_one(req).await)
        });
        // Errors here are transport-level (a client that hung up, a malformed request line).
        // The old loop dropped those connections silently; so does this.
        // The accept loop is sequential. An idle pooled connection must not hold
        // the listener while a second client waits to discover or call the scope.
        let _ = hyper::server::conn::http1::Builder::new()
            .keep_alive(false)
            .serve_connection(io, svc).await;
    }

    /// Serve one multiplexed HTTP/2 connection on stdin/stdout until EOF.
    /// Reserve stdout for the wire. Diagnostics belong on stderr.
    pub async fn serve_stdio(self) -> std::io::Result<()> where S: 'static {
        let pipes = tokio::io::join(tokio::io::stdin(), tokio::io::stdout());
        self.serve_channel(pipes, crate::STDIO_BASE).await
    }

    /// Serve the private socket inherited via BDP_USP_FD.
    #[cfg(unix)]
    pub async fn serve_usp(self) -> std::io::Result<()> where S: 'static {
        let stream = tokio::net::UnixStream::from_std(crate::usp::inherited_socket()?)?;
        self.serve_channel(stream, crate::usp::USP_BASE).await
    }

    async fn serve_channel<T>(mut self, pipes:T, base:&str) -> std::io::Result<()>
    where S:'static, T:tokio::io::AsyncRead+tokio::io::AsyncWrite+Unpin+'static {
        self.public_base = Some(base.into());
        let server = std::sync::Arc::new(self);
        let svc = hyper::service::service_fn(move |req| {
            let server = server.clone();
            async move { Ok::<_, std::convert::Infallible>(server.serve_one(req).await) }
        });
        // BdpScope futures need not be Send. Keep concurrent streams on this task's thread.
        #[derive(Clone)]
        struct Local;
        impl<F: std::future::Future<Output = ()> + 'static> hyper::rt::Executor<F> for Local {
            fn execute(&self, future: F) { tokio::task::spawn_local(future); }
        }
        tokio::task::LocalSet::new().run_until(async move {
            hyper::server::conn::http2::Builder::new(Local)
                .serve_connection(hyper_util::rt::TokioIo::new(pipes), svc)
                .await.map_err(std::io::Error::other)
        }).await
    }

    /// Adapt one hyper request to [`HttpRequest`], route it, and adapt the answer back.
    ///
    /// Everything protocol-shaped happens in [`Self::handle`]. This function only moves bytes, and
    /// the one judgement in it is `raw_path`: `uri().path()` is taken AS RECEIVED, and the decoded
    /// form is derived from it for the fields that want literal text — the same two-field split
    /// `read_request` built, for the same reason.
    async fn serve_one(
        &self,
        req: hyper::Request<hyper::body::Incoming>,
    ) -> hyper::Response<http_body_util::Full<bytes::Bytes>> {
        use http_body_util::BodyExt as _;

        let method = req.method().as_str().to_string();
        let raw_path = req.uri().path().to_string();
        let req_query_count = req.uri().query().unwrap_or_default().split('&').filter(|p| !p.is_empty()).count();
        let query = req.uri().query().map(crate::http::parse_query).unwrap_or_default();
        let headers: Vec<(String, String)> = req
            .headers()
            .iter()
            .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or_default().to_string()))
            .collect();
        let body = req.into_body().collect().await.map(|b| b.to_bytes().to_vec()).unwrap_or_default();

        let duplicate = (self.rc51 || matches!(method.as_str(), "POST" | "PUT" | "PATCH" | "DELETE")) && req_query_count > query.len();
        let resp = if duplicate {
            bad_param("query", "duplicate query parameter")
        } else { self.handle(HttpRequest {
                method,
                path: crate::http::pct_decode(&raw_path),
                raw_path,
                query,
                headers,
                body,
            })
            .await };

        let mut out = hyper::Response::builder().status(resp.status);
        for (k, v) in &resp.headers {
            // A header this crate composed that hyper will not accept is a bug in the composer, but
            // dropping the one header beats dropping the whole response: the status and body still
            // carry the protocol answer.
            out = out.header(k.as_str(), v.as_str());
        }
        out.body(http_body_util::Full::new(bytes::Bytes::from(resp.body)))
            .unwrap_or_else(|_| {
                hyper::Response::builder()
                    .status(500)
                    .body(http_body_util::Full::new(bytes::Bytes::new()))
                    .expect("a bare 500 always builds")
            })
    }

    /// Route one request and encode the outcome. Routing goes through `route::parse` on the RAW
    /// path, because the action fence is matched pre-decode.
    pub async fn handle(&self, mut req: HttpRequest) -> HttpResponse {
        if self.rc7 {
            if let Some(base)=self.public_base.as_deref().and_then(|b|url::Url::parse(b).ok()) {
                let mount=base.path().trim_end_matches('/');
                if !mount.is_empty() {
                    if let Some(path)=req.raw_path.strip_prefix(mount).filter(|p|p.is_empty() || p.starts_with('/')){
                        req.raw_path=if path.is_empty(){"/".into()}else{path.into()};
                        req.path=crate::http::pct_decode(&req.raw_path);
                    }
                }
            }
        }
        if let Some(expected) = &self.local_bearer {
            let public_descriptor = self.rc51 && req.method == "GET"
                && matches!(crate::route::parse(&req.method, &req.raw_path), Route::ServiceDescriptor);
            let mut presented = req.headers.iter().filter(|(key,_)|key.eq_ignore_ascii_case("authorization"));
            if !public_descriptor && (presented.next().map(|(_,v)|v) != Some(expected) || presented.next().is_some()) {
                return HttpResponse::new(401).header("WWW-Authenticate", "Bearer");
            }
            req.headers.retain(|(key,_)| !key.eq_ignore_ascii_case("authorization"));
        }
        let mut response = self.route(req).await;
        let cause = response.header_value("BDP-Transaction").map(str::to_owned).unwrap_or_else(mint_call_id);
        response.headers.push(("BDP-Cause".into(),cause));
        response
    }

    async fn route(&self, req: HttpRequest) -> HttpResponse {
        if self.rc7 && req.header("bdp-meta-outputmode").is_some() {
            return bad_param("outputMode", "use Accept for outputMode");
        }
        let route = crate::route::parse(&req.method, &req.raw_path);
        if self.rc7 && req.method=="GET" && (matches!(route,Route::ServiceDescriptor|Route::Capabilities|Route::Get(_))
            || matches!(req.raw_path.as_str(),"/-/list"|"/-/types"|"/-/operations")) {
            return self.negotiated_get(req,route).await;
        }
        if self.standard_packages && !self.rc51 && req.method == "GET"
            && matches!(req.raw_path.as_str(), "/-/types" | "/-/operations") {
            return self.installed_read(&req).await;
        }
        if self.rc51 {
            if matches!(route, Route::Get(_) | Route::Capabilities) {
                return self.installed_show(req, route, false).await;
            }
            if req.method == "GET"
                && matches!(req.raw_path.as_str(), "/-/list" | "/-/types" | "/-/operations")
            {
                return self.installed_read(&req).await;
            }
            if matches!(
                route,
                Route::Revisions(_) | Route::Changes | Route::Export | Route::Import
            ) {
                return unsupported_capability();
            }
            if !matches!(
                route,
                Route::ServiceDescriptor | Route::Call(_) | Route::Unroutable
            ) {
                return not_offered("unavailable in installed Core profile");
            }
        }
        if matches!(route, Route::Create | Route::Put(_) | Route::Patch(_) | Route::Delete(_)) {
            if let Some(header) = req.header("bdp-provenance") {
                if !serde_json::from_str(header).is_ok_and(|v| caller_provenance(&v)) {
                    return bad_param("BDP-Provenance", "expected caller provenance");
                }
            }
        }
        match route {
            // ---- the discovery floor ----
            Route::ServiceDescriptor => self.do_descriptor(&req),
            Route::Capabilities => self.do_capabilities(&req),

            // ---- the id space ----
            Route::Get(id) => self.do_get(&req, &id).await,
            Route::Put(id) => self.do_put(&req, &id).await,
            Route::Patch(id) => self.do_patch(&req, &id).await,
            Route::Delete(id) => self.do_delete(&req, &id).await,
            Route::Revisions(id) => self.do_revisions(&req, &id).await,

            // ---- scope-level ----
            Route::Create => self.do_create(&req).await,
            Route::List => self.do_list(&req).await,
            Route::Export => self.do_export(&req).await,
            Route::Import => self.do_import(&req).await,

            Route::Changes => self.do_changes(&req).await
                .header("Vary", "Accept").header("Cache-Control", "no-store"),

            // ---- operations ----
            Route::Call(op) if self.rc7 => self.negotiated_call(req, &op).await.header("Vary", "Accept"),
            Route::Call(op) => self.do_call(&req, &op).await.header("Vary", "Accept"),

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

    // ---- operations (core.lumen#call) -----------------------------------------------

    /// `POST /{opPath}/-/call` — invoke an Operation and answer its `Reply`.
    ///
    /// Added for the v0 bridge (2026-12-06; donnabox/bdp-rs docs/bridge/02). The shape, from
    /// core.lumen#call / #Request / #Reply / #Outcome:
    ///
    ///   * PRE-dispatch failures are a BARE Problem with no `Outcome`: an operation that resolves
    ///     to nothing (404 `resource-not-found` — this binding advertises `call` for EVERY scope,
    ///     since it serves `/sys/packages/stdlib/reflect`, so a missing op is an unresolvable operation and never
    ///     405 `capability-not-supported`, which is reserved for a primitive a scope does not offer
    ///     at all), a body that is not a `Request` (400 `malformed-request`), `async` asked of a
    ///     sync-only scope (400 `invalid-parameter`, core.lumen#CallCaps), and any `Err` the scope
    ///     returns.
    ///   * POST-dispatch, the `Reply` envelope `{outcome, cause, callId, transaction?}` with the outcome
    ///     INTERNALLY TAGGED by `kind`, at the status core aligns to it: `success` 200, `failure`
    ///     409, `fault` the Problem's own status.
    ///
    /// WHAT THIS BINDING DOES NOT DO, each filed `bdpbridge` rather than guessed:
    ///   * 201 for an operation that `creates` — the binding cannot see the Operation's
    ///     declaration, so success is always 200 (gastownhall/bdp#679).
    ///   * Replay is durable for PostgreSQL and filesystem writes and process-local for volatile scopes.
    ///   * `canceled` has no aligned status in core for a SYNC reply; it is answered 200
    ///     (gastownhall/bdp#680).
    ///   * `callId`/`cause`/`transaction` come from the scope's `CallReply` when it reports them (a
    ///     proxy forwards an upstream's); a scope that tracks none still has `callId`/`cause` minted
    ///     here and emits no `transaction` (gastownhall/bdp#682).
    async fn do_call(&self, req: &HttpRequest, op: &str) -> HttpResponse {
        if req.content_type().as_deref() != Some("application/json") {
            return problem(415, WireProblem::of(415, "unsupported-media-type", "Expected application/json", None));
        }
        if !accepts(req, "application/json") { return not_acceptable(); }
        // `/sys/packages/stdlib/reflect` (gastownhall/bdp#653) is the BINDING's operation, answered
        // for every scope it serves, so `call` is advertised even over a scope that offers none of
        // its own (see `do_capabilities`). Any other op on such a scope faults 404 in `scope_call`.
        let is_reflect = op.trim_matches('/') == crate::reflect::REFLECT_OP;

        // ---- the Request, checked against core.lumen#Request's REQUIRED members ----
        let body: serde_json::Value = match serde_json::from_slice(&req.body) {
            Ok(v) => v,
            Err(e) => return malformed(&format!("call body is not JSON: {e}")),
        };
        let Some(obj) = body.as_object() else {
            return malformed("call body must be a `Request` object");
        };
        if let Err(e) = p::named_arguments(&req.body) { return problem_response(&e); }
        if obj.get("idempotencyKey").map_or(!self.rc6, |key| !key.is_string()) {
            return malformed("expected a string idempotencyKey (required before RC6)");
        }
        for (field, value) in obj {
            let valid = match field.as_str() {
                "arguments" => true, // already checked with duplicate detection
                "idempotencyKey" => value.as_str().is_some_and(valid_key),
                "causedBy" | "calledBy" => value.is_string(),
                "metadata" => value.is_object(),
                "provenance" => caller_provenance(value),
                _ => false,
            };
            if !valid { return bad_param(field, "invalid or unknown Request field"); }
        }
        if req.query.get("mode").is_some_and(|m| m != "sync") {
            return bad_param("mode", "this service has no asynchronous call");
        }
        if self.operations.is_some() && !self.empty_inventory && operation::handles(op) {
            if !operation::unique_names(&req.body) {
                return bad_param("arguments", "duplicate object member");
            }
            if !obj.contains_key("idempotencyKey") {
                return self.run_operation(req, op, &body).await;
            }
            return self.once(req, op, &body).await;
        }
        if self.rc6 {
            if self.discovery_calls && matches!(op,"sys/packages/core/types" | "sys/packages/core/operations") {
                if !body["arguments"].as_object().is_some_and(|args| args.is_empty()) {
                    return bad_param("arguments","discovery takes no arguments");
                }
                if obj.contains_key("idempotencyKey") { return unsupported_capability(); }
                let rows = self.collection(op.ends_with("/operations"));
                return self.reply(p::CallReply::bare(crate::stdlib::success(&serde_json::Value::Array(rows))), None);
            }
            if self.empty_inventory || is_reflect {return problem_response(&p::BdpError::NotFound(resource_id_from(op,None)))}
            if let Some(path)=op.strip_prefix("sys/packages/") {
                if let Some(name) = path.strip_prefix("core/") {
                    if !crate::rc51::installed(&self.scope, name) {
                        return problem_response(&p::BdpError::NotFound(resource_id_from(op,None)));
                    }
                }
                let args=&body["arguments"];
                if !crate::standard::validate(path,args){return bad_param("arguments","invalid installed operation arguments")}
                if matches!(path,"core/update"|"core/delete") {
                    let versioned=self.scope.scope_capabilities().revision_model==p::RevisionModel::Versioned;
                    if (args.get("ifRevision").is_some() && (!versioned || self.scope.external_core_writer())) ||
                       (args.get("precondition").is_some() && self.scope.external_core_writer()) {
                        return unsupported_capability();
                    }
                }
            }
        }
        if self.rc51 || (self.standard_packages && op.starts_with(crate::rc51::PREFIX)) {
            if body["arguments"].get("scope").is_some() {
                return bad_param("scope", "the request URL selects the scope");
            }
            if let Some(name) = op.strip_prefix(crate::rc51::PREFIX) {
                if name == "show" {
                    return not_offered("Core show is GET only");
                }
                if !crate::rc51::installed(&self.scope, name) {
                    return problem_response(&p::BdpError::NotFound(resource_id_from(op, None)));
                }
                if let Err(e) = crate::rc51::validate(name, &body["arguments"], &self.scope_base(req), self.rc6) {
                    return problem_response(&e);
                }
                if name != "list" {
                    return self.once(req, op, &body).await;
                }
            } else if op.starts_with("sys/packages/stdlib/")
                && !is_reflect && self.installed_ops().iter().any(|d| d.call_address()==op)
                && crate::stdlib::served(op).is_some() {
                // Validate every ref before starting a plural write. The local
                // Stdlib adapter consumes only the id and revision.
                if op=="sys/packages/stdlib/count" && body["arguments"].get("groupBy").is_some(){
                    return bad_param("groupBy","not declared by installed count");
                }
                let base = self.scope_base(req);
                for r in body["arguments"]["refs"].as_array().into_iter().flatten() {
                    if r.get("scope").is_some_and(|s| !s.is_null() && s.as_str()!=Some(&base)) {
                        return bad_param("refs", "foreign target");
                    }
                }
                // Composed reads fall through to dispatch. Writes pass through
                // the existing validation and durable reservation path below.
            } else if !is_reflect && !self.scope.operations().iter().any(|d| d.call_address() == op) {
                return problem_response(&p::BdpError::NotFound(resource_id_from(op, None)));
            }
        }
        // A forwarding scope leaves reservation to the service that owns the effects.
        // Canonical operation names ensure aliases cannot evade the same reservation.
        if !is_reflect && !self.scope.forwards_calls() {
            let declared = self.scope.operations();
            let name = op.trim_matches('/');
            let unsafe_op = declared.iter().find(|d| d.call_address().trim_matches('/') == name)
                .filter(|d| d.safe != Some(true)).map(|d| d.call_address());
            if let Some(address) = unsafe_op {
                return self.once(req, &address, &body).await;
            }
            if let Some(member @ ("stdlib/create" | "stdlib/update" | "stdlib/delete")) = crate::stdlib::served(op) {
                if crate::stdlib::supported(member, &self.scope.capabilities()) {
                    if let Err(fault) = crate::stdlib::validate_write(member, &self.scope_base(req), &req.body) {
                        return problem_response(&fault.0);
                    }
                    return self.once(req, &crate::stdlib::address(member), &body).await;
                }
            }
        }
        self.dispatch_call(req, op, &body).await
    }

    /// A reservation must precede dispatch. If a writer disappears between the two
    /// durable steps, a subsequent request cannot safely decide to run the operation.
    async fn once(&self, req: &HttpRequest, op: &str, body: &serde_json::Value) -> HttpResponse {
        use sha2::{Digest, Sha256};
        use p::CallReservation::*;
        #[derive(serde::Serialize, serde::Deserialize)]
        struct SavedReply {
            fingerprint: [u8;32],
            status: u16,
            headers: Vec<(String,String)>,
            body: String,
        }
        let pending = || problem_response(&p::BdpError::Backend("Prior call has no recorded outcome; inspect its effects before retrying".into()));
        let external = self.rc51 && (self.scope.reserve_externally(op) || self.scope.external_core_writer()
            && matches!(op, "sys/packages/core/create" | "sys/packages/core/update"
                | "sys/packages/issue/sync/createIssue" | "sys/packages/issue/sync/updateIssue"
                | "sys/packages/stdlib/relationship/create" | "sys/packages/stdlib/relationship/delete"));
        // This experiment has a single configured caller. Never treat a
        // credential rotation as permission to repeat a pending mutation.
        // An unkeyed dispatch is a fresh attempt. Use a disjoint internal
        // identity so no caller string can collide with the reservation.
        let unkeyed;
        let attempt = match body.get("idempotencyKey") {
            Some(key) => key,
            None => {
                unkeyed = serde_json::json!([mint_call_id()]);
                &unkeyed
            }
        };
        let (key, fingerprint, reservation) = if external {
            let Some(identity) = self.scope.discovery_identity() else { return pending() };
            if req.header("authorization").is_some() || req.header("cookie").is_some() {
                return bad_param("caller", "single-principal fixture does not accept credentials");
            }
            let key = Sha256::digest(serde_json::to_vec(&(identity, attempt)).unwrap()).into();
            let mut logical = body.clone();
            logical.sort_all_objects();
            let fingerprint = Sha256::digest(serde_json::to_vec(&(op, logical)).unwrap()).into();
            let slot = self.scope.reserve_external(&key, &fingerprint, op, &body["arguments"]).await;
            (key, fingerprint, slot)
        } else {
            let identity = (op, attempt, req.header("authorization"), req.header("cookie"));
            let key: [u8; 32] = Sha256::digest(serde_json::to_vec(&identity).unwrap()).into();
            let fingerprint: [u8;32] = Sha256::digest(serde_json::to_vec(&(&body["arguments"], &body["provenance"])).unwrap()).into();
            (key, fingerprint, self.scope.reserve_call(&key).await)
        };
        let prior = match reservation {
            Err(e) => return problem_response(&e),
            Ok(Existing(previous)) => Some(previous),
            Ok(Reserved) => None,
            Ok(Volatile) if external => return pending(),
            Ok(Volatile) => {
                use std::collections::hash_map::Entry;
                match self.replays.lock().unwrap().entry(key) {
                    Entry::Occupied(entry) => Some(entry.get().clone()),
                    Entry::Vacant(entry) => { entry.insert(None); None }
                }
            }
        };
        if let Some(slot) = prior {
            let Some(record) = slot else { return pending() };
            let Ok(saved) = serde_json::from_slice::<SavedReply>(&record.0) else { return pending() };
            if saved.fingerprint != fingerprint {
                return bad_param("idempotencyKey", "already used with different arguments or provenance");
            }
            return HttpResponse { status: saved.status, headers: saved.headers, body: saved.body.into_bytes() };
        }
        let result = if self.operations.is_some() && operation::handles(op) {
            self.run_operation(req, op, body).await
        } else {
            self.dispatch_call(req, op, body).await
        };
        // A transport failure cannot establish whether the upstream committed.
        // Leave the durable intent unresolved. Retries must stop before dispatch.
        if external && result.status >= 500 { return result; }
        let saved = SavedReply {
            fingerprint, status: result.status, headers: result.headers.clone(),
            body: String::from_utf8(result.body.clone()).expect("call response is JSON"),
        };
        let record = p::RawJson(serde_json::to_vec(&saved).unwrap().into());
        if let Err(e) = self.scope.finish_call(&key, record.clone()).await { return problem_response(&e); }
        if let Some(slot) = self.replays.lock().unwrap().get_mut(&key) { *slot = Some(record); }
        result
    }

    async fn dispatch_call(&self, req: &HttpRequest, op: &str, body: &serde_json::Value) -> HttpResponse {
        let is_reflect = op.trim_matches('/') == crate::reflect::REFLECT_OP;
        let caused_by = body.get("causedBy").and_then(serde_json::Value::as_str).map(str::to_string);


        if self.rc51 || self.standard_packages {
            if let Some(name) = op.strip_prefix(crate::rc51::PREFIX) {
                if self.scope.external_core_writer() && matches!(name,"create"|"update") {
                    return match self.scope_call(op,&req.body).await {
                        Ok(reply)=>self.reply(reply,caused_by),
                        Err(response)=>response,
                    };
                }
                return match crate::rc51::run(
                    &self.scope,
                    &self.scope_base(req),
                    name,
                    body["arguments"].clone(),
                    (self.rc6 && (name == "list" || body["arguments"].get("precondition").is_some()))
                        .then(|| self.intrinsics()),
                )
                .await
                {
                    Ok(v) => self.reply(p::CallReply::bare(crate::stdlib::success(&v)), caused_by),
                    Err(e) => self.reply(p::CallReply::bare(p::Outcome::Fault(e)), caused_by),
                };
            }
        }
        let reply = if let Some(member) =
            crate::stdlib::served(op)
                .filter(|m| crate::stdlib::supported(m, &self.scope.capabilities()))
                .filter(|m| !self.scope.operations().iter().any(|d| d.member_name == *m))
        {
            // Compose stdlib operations from this scope's primitives.
            let base = self.scope_base(req);
            if self.offers_feed() && crate::stdlib::members().iter()
                .any(|m| m.member_name == member && m.safe != Some(true))
            {
                if let Err(fault) = crate::stdlib::validate_write(member, &base, &req.body) {
                    return problem_response(&fault.0);
                }
                if self.scope.forwards_calls() {
                    // Let the upstream log its own dispatch. The scope was resolved above.
                    let mut forwarded = body.clone();
                    forwarded["arguments"].as_object_mut().unwrap().remove("scope");
                    let bytes = serde_json::to_vec(&forwarded).unwrap();
                    return match self.scope_call(&crate::stdlib::address(member), &bytes).await {
                        Ok(reply) => self.reply(reply, caused_by),
                        Err(resp) => resp,
                    };
                }
                return self.framed_write(member, &base, &req.body, caused_by).await;
            }
            let catalog = (member=="stdlib/show" && (self.standard_packages || self.rc51))
                .then(|| self.installed_catalog());
            let intrinsics = (self.rc6 && matches!(member,
                "stdlib/query" | "stdlib/count" | "stdlib/search" | "stdlib/graph"))
                .then(|| self.intrinsics());
            match crate::stdlib::answer_with_catalog(&self.scope, &base, member, &req.body, catalog, intrinsics).await {
                Ok(p::Outcome::Ok(p::CallValue::Reply(value))) if self.rc51 && member=="stdlib/count" => {
                    let answer:serde_json::Value=serde_json::from_slice(&value.0.0).unwrap();
                    p::CallReply::bare(crate::stdlib::success(&answer["total"]))
                }
                Ok(o) => p::CallReply::bare(o),
                Err(f) => return problem_response(&f.0),
            }
        } else if is_reflect {
            let ops = self.installed_ops();
            match crate::reflect::answer(&ops, &self.installed_types(), &req.body) {
                // Reflect carries no correlation of its own; this binding mints `callId`/`cause`.
                Ok(o) => p::CallReply::bare(o),
                Err(e) => return problem_response(&e),
            }
        } else {
            match self.scope_call(op, &req.body).await {
                Ok(r) => r,
                Err(resp) => return resp,
            }
        };
        self.reply(reply, caused_by)
    }

    // Append on either side of execution, even if a write changes no resources.
    // The store assigns each boundary a durable position alongside resource events.
    async fn framed_write(&self, member: &str, base: &str, body: &[u8], caused_by: Option<String>) -> HttpResponse {
        let id = mint_call_id();
        let cause = caused_by.as_deref().unwrap_or(&id);
        let frame = |kind: &str, key: &str, value: serde_json::Value| {
            let mut fields = serde_json::json!({
                "kind": kind, "callId": id, "cause": cause, (key): value,
            });
            if let Some(parent) = &caused_by { fields["causedBy"] = parent.clone().into(); }
            p::RawJson(serde_json::to_vec(&fields).unwrap().into())
        };
        let operation = serde_json::json!({"id":crate::stdlib::address(member)});
        if let Err(e) = self.scope.append_call_frame(frame("call-enter", "operation", operation)).await {
            return problem_response(&e);
        }
        let outcome = match crate::stdlib::answer(&self.scope, base, member, body).await {
            Ok(outcome) => outcome,
            Err(fault) => p::Outcome::Fault(*fault.0),
        };
        let mut reply = p::CallReply::bare(outcome);
        reply.call_id = Some(p::CallId(id.clone().into()));
        let (status, envelope) = self.reply_envelope(reply, caused_by.clone());
        let leave = frame("call-leave", "outcome", envelope["outcome"].clone());
        if let Err(e) = self.scope.append_call_frame(leave).await {
            return problem_response(&e);
        }
        HttpResponse::json(status, serde_json::to_vec(&envelope).unwrap())
    }

    /// The scope's own `call`, pre-dispatch failures already shaped as the bare Problem response.
    async fn scope_call(
        &self,
        op: &str,
        body: &[u8],
    ) -> Result<p::CallReply, HttpResponse> {
        let rid = resource_id_from(op, None);
        let request = p::Request(p::RawJson(bytes::Bytes::copy_from_slice(body)));
        Ok(match self.scope.call(&rid, request).await {
            Err(e) => return Err(problem_response(&e)),
            Ok(res) if res.not_implemented => {
                // `call` is advertised at this binding (it serves `/sys/packages/stdlib/reflect`), so an
                // operation the scope resolves to nothing is an UNRESOLVABLE OPERATION — a
                // pre-dispatch 404, NOT 405 `capability-not-supported`, which would contradict the
                // advertisement. (core.lumen call-dispatch: an operation that resolves to nothing
                // faults as a bare Problem.) 404 decodes client-side to `NotFound`, an answer, not
                // the `not_implemented` signal (405 + `capability-not-supported`).
                return Err(problem_response(&p::BdpError::NotFound(rid.clone())))
            }
            Ok(res) => match res.value {
                Some(r) => r,
                None => {
                    return Err(problem_response(&p::BdpError::Backend(
                        "the scope settled `call` with no reply".into(),
                    )))
                }
            },
        })
    }

    /// The `Reply` envelope for a settled [`p::CallReply`], at the status core aligns to it.
    ///
    /// `callId`/`cause`/`transaction` come from the scope when it reported them (a proxy forwards an
    /// upstream's correlation, gastownhall/bdp#682); otherwise this binding mints `callId`/`cause`
    /// as before and emits no `transaction`.
    fn reply(&self, reply: p::CallReply, caused_by: Option<String>) -> HttpResponse {
        let (status, envelope) = self.reply_envelope(reply, caused_by);
        HttpResponse::json(status, serde_json::to_vec(&envelope).unwrap())
    }

    fn reply_envelope(&self, reply: p::CallReply, caused_by: Option<String>) -> (u16, serde_json::Value) {
        let p::CallReply { outcome, call_id, cause: scope_cause, transaction } = reply;
        let raw = |r: &p::RawJson| -> serde_json::Value {
            serde_json::from_slice(&r.0).unwrap_or(serde_json::Value::Null)
        };
        let (status, wire_outcome) = match outcome {
            p::Outcome::Ok(p::CallValue::Reply(p::Reply(v))) => {
                (200, serde_json::json!({ "kind": "success", "value": raw(&v) }))
            }
            p::Outcome::Refused(p::Refusal(e)) => {
                (409, serde_json::json!({ "kind": "failure", "error": raw(&e) }))
            }
            p::Outcome::Fault(e) => {
                let (st, prob) = WireProblem::from_error(&e);
                (st, serde_json::json!({ "kind": "fault", "problem": prob }))
            }
            p::Outcome::Canceled => (200, serde_json::json!({ "kind": "canceled" })),
        };
        // The scope's own `callId` when it has one (a proxy forwards the upstream's), else minted.
        let call_id = call_id.map(|c| c.0.to_string()).unwrap_or_else(mint_call_id);
        // `cause` is REQUIRED on a Reply: the scope's own cause when it reported one, else the
        // caller's `causedBy` when it sent one (the call runs under that cause), else this call
        // initiates a chain and its own id is the cause. The minted value is unspecified in core;
        // gastownhall/bdp#680.
        let cause = scope_cause
            .map(|c| c.0.to_string())
            .or(caused_by)
            .unwrap_or_else(|| call_id.clone());
        let mut reply = serde_json::json!({ "outcome": wire_outcome, "cause": cause, "callId": call_id });
        // `transaction` is OPTIONAL on a Reply: emitted only when the scope committed as part of
        // one and reported it. A scope that tracks none (every scope here but a proxy) omits it.
        if let Some(t) = transaction {
            reply["transaction"] = serde_json::Value::String(t.0.to_string());
        }
        (status, reply)
    }

    // ---- discovery (D.2) --------------------------------------------------------

    fn advertised_root(&self) -> Option<String> {
        self.public_base.as_ref().map(|base| {
            if self.rc6 { format!("{}/", base.trim_end_matches('/')) } else { base.clone() }
        })
    }

    /// `GET /` — a thin signpost. The fixed PATHS are load-bearing; the links mirror them as an
    /// optional convenience, and the body is authoritative over the `Link` header.
    fn do_descriptor(&self, req: &HttpRequest) -> HttpResponse {
        let base = self.scope_base(req);
        let base = base.trim_end_matches('/');
        // `version` and a NAMED-FIELD `links` object (rc2 `ServiceDescriptor`/`ServiceLinks`). The
        // `{rel, href}` array this used to emit is the `Link` HEADER's shape, mirrored below --
        // the body carries typed fields. Ruled from a divergence report and
        // verified against the text here.
        let desc = WireServiceDescriptor {
            version: BDP_VERSION.to_string(),
            revision: Some(if self.rc6 { "02486238b82b9c41fe9bc6a6de13597902feda11" } else if self.rc51 { "0f52b3a482fbf9c87f0ef95a4354c559725b0f12" } else { crate::wire::SPEC_REVISION }.to_string()),
            scope: self.scope.discovery_identity(),
            base: self.advertised_root(),
            links: crate::wire::WireServiceLinks {
                service_meta: Some(format!("{base}/sys/capabilities")),
                changes: (!self.rc51 && self.offers_feed()).then(|| format!("{base}/-/changes")),
                // Not offered, and rc2 is explicit that "a relation's absence means the service
                // does not offer it" -- so omitted rather than pointed at a page that is not there.
                service_doc: None,
            },
        };
        // THE HEADER MIRROR IS BUILT FROM THE SAME SOURCE as the body, rather than hardcoded
        // beside it. It was a literal string with the relation names typed in, so the body and its
        // own mirror could disagree about a rel and nothing would say so -- which is how the body
        // came to carry the header's SHAPE in the first place.
        let link = [
            ("/sys/capabilities", REL_SERVICE_META, desc.links.service_meta.as_deref()),
            ("/-/changes", REL_CHANGES, desc.links.changes.as_deref()),
        ]
        .iter()
        .filter_map(|(_, rel, href)| href.map(|h| format!("<{h}>; rel=\"{rel}\"")))
        .collect::<Vec<_>>()
        .join(", ");
        let body = serde_json::to_vec(&desc).unwrap();
        HttpResponse::json(200, body).header("link", &link)
    }

    /// A `Filter` from the query string, if the request carries one under `name`.
    fn filter_param(&self, req: &HttpRequest, name: &str) -> Result<Option<p::Filter>, HttpResponse> {
        let Some(s) = req.query.get(name) else { return Ok(None) };
        let mut filter = crate::wire::filter_from_json(s).map_err(|e| bad_param(name, &e))?;
        localize_filter(&mut filter, &self.scope_base(req));
        Ok(Some(filter))
    }

    /// `GET /sys/capabilities` — the scope's live capabilities, as a `get` on a bead would read
    /// them. Advertising the wrapped scope's REAL set is what makes advertised⟹implemented
    /// checkable, and what lets a `RemoteScope` proxy instead of guess.
    fn do_capabilities(&self, req: &HttpRequest) -> HttpResponse {
        intrinsic_show(req, self.profile_caps())
    }

    pub(crate) fn capabilities_rep(scope: &S) -> serde_json::Value {
        // TWO LEVELS, per core.lumen#Capabilities: the per-primitive set under `core`, and the
        // scope-wide traits under `scope`. The scope half is what tells a client whether to expect
        // pinned refs and whether a retired id is 410 or 404 — facts it must read EVERY answer
        // against, which is why they are required fields here rather than presence markers.
        // INTERSECTED with what this binding routes, which is the same rule `RemoteScope` already
        // applies to itself: never advertise something you would refuse. Before this, the doc
        // carried the store's whole set — so inmem and postgres advertised `import` (and `export`,
        // until it was routed above) while the route answered 501. A client that reads discovery
        // once and never guesses, which is exactly the client this spec is written for, was being
        // told to guess.
        //
        // A FILTER IS THE STOPGAP, NOT THE FIX. The honest end state is routing every primitive the
        // store implements; `import` is filtered out here because its wire shape moved at rc1 (see
        // the note on `Route::Import`), and serving a superseded shape would be a worse answer than
        // not offering it. Filtering makes the document true today without making that choice look
        // settled.
        let mut advertised: Vec<p::PrimitiveCapabilities> =
            scope.capabilities().into_iter().filter(binding_routes).collect();
        // A proxy may be backed by an SSE source. This binding offers finite JSON Lines only.
        for cap in &mut advertised {
            if let p::PrimitiveCapabilities::Changes(changes) = cap { changes.sse = false; }
        }
        // `call` is ALWAYS offered: the binding itself answers `/sys/packages/stdlib/reflect` for every
        // scope (gastownhall/bdp#687). Over a scope with no `call` of its own, reflect is the only
        // op path that does not answer 405 — and it lists only itself, so the advertisement and
        // the catalogue agree.
        if !advertised.iter().any(|c| matches!(c, p::PrimitiveCapabilities::Call(_))) {
            advertised.push(p::PrimitiveCapabilities::Call(p::CallCaps {}));
        }
        let doc = crate::wire::WireCapabilitiesDoc {
            core: crate::wire::caps_to_wire(&advertised),
            scope: crate::wire::WireScopeCapabilities::from_trait(&scope.scope_capabilities()),
            // This binding serves `core` only. An empty `packs` is a claim; ABSENT is the truth.
            packs: None,
        };
        // WRAPPED IN A REPRESENTATION, because this route is a `get` and `get` returns a
        // `Resource`. It used to serve `doc` bare — no `id`, no `type`, no `body` — which failed
        // the spec's own `Resource` schema on five counts while a real peer's document failed on
        // one. See [`crate::wire::WireCapabilitiesRep`] for why nothing in this repo could see it.
        //
        // `scope` is OMITTED from the id rather than guessed: `ResourceId` requires only `id`, and
        // this binding does not know its own public base URL (the deployment does — it may sit
        // behind a proxy under any prefix). A fabricated scope would be a worse answer than none.
        let rep = crate::wire::WireCapabilitiesRep {
            id: crate::wire::WireResourceId::well_known(crate::wire::CAPABILITIES_ID),
            r#type: crate::wire::CAPABILITIES_TYPE.to_string(),
            authority: Some(crate::wire::core_authority()),
            body: doc,
        };
        serde_json::to_value(&rep).unwrap()
    }

    fn offers_feed(&self) -> bool {
        self.scope.capabilities().iter().any(|c| {
            matches!(c, p::PrimitiveCapabilities::Changes(_))
        })
    }

    // ---- reads ------------------------------------------------------------------

    async fn do_get(&self, req: &HttpRequest, id: &str) -> HttpResponse {
        if let Some(refused) = refuse_selector(req, "show") {
            return refused;
        }
        let rid = resource_id_from(id, req.query.get("revision").map(|s| s.as_str()));
        if self.operations.is_some() && operation::lambda_id(id) {
            return match self.lambda_resource(&rid) {
                Ok(v)=>intrinsic_show(req,v),
                Err(e)=>problem_response(&e),
            };
        }
        if self.rc7 && !id.starts_with("sys/") {
            // An installation may have a provider-chosen address. Only exact IDs
            // in the visible inventory take priority over ordinary resources.
            if let Some(member)=self.installed_catalog().into_values().into_iter().find(|m|m["id"]["id"]==id) {
                if rid.rev.is_some(){return bad_param("revision","an installed member has no revisions")}
                return intrinsic_show(req,member);
            }
        }
        if id.starts_with("sys/packages/") || (self.rc51 && id.starts_with("sys/")) {
            return match self.installed_catalog().lookup(&rid) {
                Ok(Some(member)) => intrinsic_show(req, member.clone()),
                Ok(None) => problem_response(&p::BdpError::NotFound(rid)),
                Err(e) => problem_response(&e),
            };
        }
        match self.scope.get(&rid, None).await {
            Ok(res) if res.not_implemented => not_offered("get is not implemented by this scope"),
            Ok(res) => {
                let protocol = res.protocol.clone();
                match res.value {
                    Some(rep) => {
                        let wire = WireRep::from_trait(&rep).served_from(&self.scope_base(req));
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

    async fn do_list(&self, req: &HttpRequest) -> HttpResponse {
        if let Some(refused) = refuse_selector(req, "enumerate") {
            return refused;
        }
        if req.query.contains_key("sort") {
            return bad_param(
                "sort",
                "this scope advertises no server-side sort, so it refuses one rather than \
                 answering in its own order",
            );
        }
        let filter = match self.filter_param(req, "where") {
            Ok(f) => f.unwrap_or_default(),
            Err(resp) => return resp,
        };
        let limit = match self.read_limit(req) {
            Ok(l) => l,
            Err(r) => return r,
        };
        let max_limit = self.scope.capabilities().into_iter().find_map(|c| match c {
            p::PrimitiveCapabilities::List(l) => l.max_limit,
            _ => None,
        });
        let mut values: Vec<serde_json::Value> = Vec::new();
        let mut after: Option<p::Cursor> = None;
        loop {
            let page = p::Page { after: after.take(), from: None, limit: None };
            match self.scope.list(&filter, None, page).await {
                Ok(res) if res.not_implemented => {
                    return not_offered("enumerate is not implemented by this scope")
                }
                Ok(res) => {
                    let reps = res.value.unwrap_or_default();
                    let empty = reps.is_empty();
                    let base = self.scope_base(req);
                    values.extend(reps.iter().map(|r| wire_value(r, &base)));
                    match res.protocol.cursor {
                        // An empty window that still carries a cursor would loop for ever.
                        Some(c) if !empty && res.protocol.head != Some(true) => after = Some(c),
                        _ => break,
                    }
                }
                Err(e) => return problem_response(&e),
            }
        }
        self.first_answer(req, values, limit, max_limit)
    }

    /// Return the requested limit on a fresh read. A continuation short-circuits
    /// before the backend is touched, even when the same cursor is replayed.
    fn read_limit(&self, req: &HttpRequest) -> Result<Option<u32>, HttpResponse> {
        let page = page_from_query(req)?;
        if page.from.is_some() { return Err(bad_param("from", "use after")); }
        if page.limit == Some(0) { return Err(bad_param("limit", "must be positive")); }
        if let Some(c) = page.after {
            let Some((id, pos)) = std::str::from_utf8(&c.0).ok().and_then(|s| s.split_once('.'))
                .and_then(|(id, n)| n.parse::<usize>().ok().map(|n| (id,n))) else {
                return Err(bad_param("after", "invalid cursor"));
            };
            let cuts = self.cuts.lock().unwrap();
            let Some(cut) = cuts.iter().find(|cut| cut.id == id) else {
                return Err(problem_response(&p::BdpError::CursorExpired(c)));
            };
            if cut.target != req.path || cut.caller != caller(req) || !selection(req).iter().all(|(k, v)| {
                cut.selection.get(k).is_some_and(|original| original == v || bdp_jsonpatch::json_text_equal(original, v))
            })
                || pos == 0 || pos >= cut.values.len() {
                return Err(bad_param("after", "cursor does not match read"));
            }
            let max = if req.path == "/-/enumerate" {
                self.scope.capabilities().into_iter().find_map(|c| match c {
                    p::PrimitiveCapabilities::List(l) => l.max_limit, _ => None,
                })
            } else { None };
            return Err(Self::window(cut, pos, page.limit, max));
        }
        Ok(page.limit)
    }

    fn window(cut: &ReadCut, start: usize, limit: Option<u32>, max: Option<u32>) -> HttpResponse {
        let count = limit.unwrap_or(u32::MAX).min(max.unwrap_or(u32::MAX)) as usize;
        let end = start.saturating_add(count).min(cut.values.len());
        let cursor = (end < cut.values.len()).then(||
            crate::http::b64url_encode(format!("{}.{end}", cut.id).as_bytes()));
        let page = crate::wire::WirePage { items: cut.values[start..end].iter().collect(), cursor };
        HttpResponse::json(200, serde_json::to_vec(&page).unwrap()).header("Cache-Control", "no-store")
    }

    fn first_answer(&self, req: &HttpRequest, values: Vec<serde_json::Value>,
                    limit: Option<u32>, max: Option<u32>) -> HttpResponse {
        let cut = ReadCut { id: mint_call_id(), target: req.path.clone(),
            caller: caller(req), selection: selection(req), values };
        let response = Self::window(&cut, 0, limit, max);
        if cut.values.len() > limit.unwrap_or(u32::MAX).min(max.unwrap_or(u32::MAX)) as usize {
            let mut cuts = self.cuts.lock().unwrap();
            // An evicted cut returns cursor-expired. Retain recent cuts for retries.
            const MAX_CUTS: usize = 128;
            if cuts.len() >= MAX_CUTS { cuts.pop_front(); }
            cuts.push_back(cut);
        }
        response
    }

    async fn do_changes(&self, req: &HttpRequest) -> HttpResponse {
        if !self.offers_feed() { return not_offered("changes is not implemented"); }
        if !accepts(req, crate::wire::JSONL_MEDIA_TYPE) { return not_acceptable(); }
        for k in req.query.keys() {
            if !matches!(k.as_str(), "after" | "limit") { return bad_param(k, "unsupported change parameter"); }
        }
        let after = match req.query.get("after") {
            Some(s) if s.bytes().all(|b| b.is_ascii_digit()) && s.parse::<u64>().is_ok() =>
                Some(p::Cursor(bytes::Bytes::copy_from_slice(s.as_bytes()))),
            Some(_) => return bad_param("after", "expected an unsigned ordinal"),
            None => None,
        };
        let limit = match req.query.get("limit") {
            Some(s) => match s.parse::<u32>() {
                Ok(n) if n > 0 => n,
                _ => return bad_param("limit", "expected a positive limit"),
            },
            None => u32::MAX,
        };
        let page = p::Page { after, from: None, limit: Some(limit) };
        match self.scope.change_log(page).await {
            Ok(res) if res.not_implemented => not_offered("changes is not implemented"),
            Ok(res) => {
                let mut response = HttpResponse::new(200).header("Content-Type", crate::wire::JSONL_MEDIA_TYPE);
                let base = self.scope_base(req);
                for event in res.value.iter().flatten() {
                    let wire = crate::wire::change_value(event, Some(&base));
                    serde_json::to_writer(&mut response.body, &wire).unwrap();
                    response.body.push(b'\n');
                }
                response
            }
            Err(e) => problem_response(&e),
        }
    }

    /// `POST /-/import` — the bulk write, body exactly the JSONL export stream.
    ///
    /// THE BODY IS ONLY THE STREAM, so the strategy rides the query string
    /// (`?dedup=&allowStale=&dryRun=&idRoot=`). rc1 defines the request as
    /// `source: snapshot<ExportRecord>`, which leaves nowhere in the body for a strategy — the same
    /// shape that puts `create`'s proposed id and every write guard on the request line.
    ///
    /// CONTENT TYPE IS NOW REQUIRED, and the rationale for not requiring it has been retired by
    /// the spec rather than by me. rc1 stated `application/jsonl` for `push`'s request and
    /// `export`'s response but nothing for `import`'s, so this accepted an absent type rather than
    /// inventing a rule. rc2 (`a61a499e`) adds `request = { contentType = "application/jsonl" }`
    /// to import's openapi block, so the rule now exists and the asymmetry with `patch` is gone.
    ///
    /// Worth keeping as a shape: the old behaviour was correct for rc1 and became wrong without
    /// anything in this file changing. A deliberate leniency grounded in a spec's SILENCE has an
    /// expiry the spec controls, so it needs re-reading whenever the spec moves — unlike a
    /// leniency grounded in a stated rule.
    async fn do_import(&self, req: &HttpRequest) -> HttpResponse {
        match req.content_type().as_deref() {
            Some(crate::wire::JSONL_MEDIA_TYPE) => {}
            other => {
                return problem(
                    415,
                    WireProblem::of(
                        415,
                        "unsupported-media-type",
                        "Unsupported media type for import",
                        Some(format!(
                            "the import body is the export stream and rc2 fixes its type as {}; got {}",
                            crate::wire::JSONL_MEDIA_TYPE,
                            other.unwrap_or("none")
                        )),
                    ),
                )
            }
        }
        // RESUME IS REFUSED FOR A SCOPE THAT DOES NOT ADVERTISE IT. rc2 gives import two new
        // request params — `importId` (the session `acceptedThrough` is keyed on) and
        // `fromOrdinal` (the absolute stream ordinal of `records[0]`) — and makes resume "an
        // advertised capability (`ImportCaps.window`); a minimal scope keeps one-shot import".
        //
        // Every store here advertises `window: None`, so accepting either param would promise a
        // session this binding does not keep: a caller would send batch two and have it applied as
        // if it were batch one, with ordinals restarting at 1 and `acceptedThrough` meaningless.
        // 400 `invalid-parameter`: `window: None` is UNADVERTISED, not a bound exceeded, so no
        // smaller request succeeds (ea2495c6 + ae703386). `limit-exceeded` would be right for a resume point
        // outside a window a scope DOES advertise; none here does.
        //
        // `fromOrdinal = 1` is accepted because it IS the one-shot case — rc2: "Omit ⇒ `1` (a
        // fresh import)" — so a caller who states the default explicitly is not punished for it.
        // Refusing that too would reject a conformant one-shot client.
        if let Some(window_missing) = self.resume_unavailable() {
            if req.query.contains_key("importId")
                || req.query.get("fromOrdinal").is_some_and(|v| v != "1")
            {
                // `window: None` is UNADVERTISED, not a bound exceeded: the caller drops
                // `importId`/`fromOrdinal` and no smaller request succeeds, so 400
                // `invalid-parameter` and not 422 (ea2495c6 + ae703386, PR #460).
                //
                // THE 422 THIS USED TO CONTRAST WITH IS GONE. The sentence here promised that a
                // genuine `window` bound — a resume point outside a window a scope DOES advertise —
                // "would stay at 422", and #469 (2026-11-28) removed 422 from the fault
                // surface entirely: an over-bound request now answers 400 and keeps the
                // `limit-exceeded` CODE. So the two cases no longer differ by STATUS at all, only
                // by code — which is the point #469 settles, and it makes this contrast a
                // distinction a client must read `code` to see. No store here advertises a window,
                // so neither case is reachable here today.
                return bad_param("importId", &window_missing);
            }
        }
        for key in req.query.keys() {
            if !matches!(key.as_str(),"dedup"|"allowStale"|"dryRun"|"idRoot"|"importId"|"fromOrdinal") {
                return bad_param(key, "unknown import parameter");
            }
        }
        let strategy = match crate::wire::import_strategy_from_query(&req.query) {
            Ok(st) => st,
            Err(e) => return bad_param("strategy", &e),
        };
        let mut records = match crate::wire::export_from_jsonl(&req.body) {
            Ok(r) => r,
            Err(e) => return malformed(&format!("bad import stream: {e}")),
        };
        let base = self.scope_base(req);
        for record in &mut records {
            if let p::ExportRecord::Record(res) = record {
                localize_authority(&mut res.authority, &base);
            }
        }
        match self.scope.import(&records, strategy).await {
            Ok(res) if res.not_implemented => {
                not_offered("import of this stream is not implemented by this scope")
            }
            Ok(res) => match res.value.as_ref() {
                Some(ack) => {
                    let wire = crate::wire::WireImportAck::from_trait(ack);
                    let mut r = HttpResponse::json(200, serde_json::to_vec(&wire).unwrap());
                    // rc1: `retryAfter` "maps to HTTP `Retry-After`". Emitted as the header too, so
                    // a generic client honours backpressure without parsing the ack.
                    if let Some(secs) = ack.retry_after {
                        r = r.header("retry-after", &secs.to_string());
                    }
                    attach(r, &res.protocol)
                }
                None => not_offered("the scope returned no acknowledgement for this import"),
            },
            Err(e) => problem_response(&e),
        }
    }

    /// `GET /{id}/-/revisions` — the history of one resource (core.lumen#revisions).
    ///
    /// A JSON ARRAY of representations, not JSONL: rc1 gives `export` an explicit
    /// `contentType = "application/jsonl"` and gives `revisions` none, listing only `after`,
    /// `limit` and the `format` header. So this follows `list`, the read it is shaped like, rather
    /// than `export`, the read it resembles in content. Worth stating because the two neighbouring
    /// bulk reads genuinely differ here and the difference is easy to smooth over.
    ///
    /// `select` is refused on the advertised-false guard, as on `export`: `RevisionsCaps.selector`
    /// is `false` on every bdp-rs scope, so no scope honours a selector. The code is
    /// `invalid-parameter` (400) — the caller omits `select` and no smaller request succeeds
    /// (ea2495c6 + ae703386; core.lumen:1457). `revisions` declares `[400,404]` and never 422, so
    /// the 422 this answered was undeclared for the operation.
    ///
    /// `select` IS in-vocabulary — `fn revisions` declares `select?: selector` in its signature
    /// (core.lumen:1223, "Projection per revision") — and since gastownhall/bdp#734 added
    /// `RevisionsCaps.selector`, there is now a field to advertise it with, so this is an ORDINARY
    /// advertised-false option (`selector: false` → refused), no longer the in-vocabulary-but-
    /// unadvertisable THIRD class it was under the empty `RevisionsCaps {}`. Still distinct from
    /// D.8's out-of-vocabulary guard case (`If-None-Match` on `patch`, where no field exists AND the
    /// input is not a parameter of the op). Which 400-adjacent code it takes is unruled;
    /// `invalid-parameter` is what this answers.
    ///
    /// AND the `openapi =` annotation one line above `fn revisions` lists only `after`/`limit`/
    /// `format` — it omits the `select` the signature declares. Two renderings of one operation,
    /// disagreeing. Carried to the spec owner. I had measured the annotation and called `select`
    /// absent; a peer measured the signature and called it declared. Both readings were right about
    /// their own artefact, which is why neither of us caught it alone.
    async fn do_revisions(&self, req: &HttpRequest, id: &str) -> HttpResponse {
        // An intrinsic resource keeps no history (bdp#695).
        if id == crate::wire::CAPABILITIES_ID
            || id.starts_with("sys/packages/")
        {
            return bad_param("resource", "an intrinsic resource keeps no revisions");
        }
        if let Some(refused) = refuse_selector(req, "revisions") {
            return refused;
        }
        let limit = match self.read_limit(req) {
            Ok(l) => l,
            Err(r) => return r,
        };
        let target = resource_id_from(id, None);
        let mut values: Vec<serde_json::Value> = Vec::new();
        let mut after: Option<p::Cursor> = None;
        loop {
            let page = p::Page { after: after.take(), from: None, limit: None };
            match self.scope.revisions(&target, None, page).await {
                Ok(res) if res.not_implemented => {
                    return not_offered("revisions is not implemented by this scope")
                }
                Ok(res) => {
                    let reps = res.value.unwrap_or_default();
                    let empty = reps.is_empty();
                    let base = self.scope_base(req);
                    values.extend(reps.iter().map(|r| wire_value(r, &base)));
                    match res.protocol.cursor {
                        Some(c) if !empty && res.protocol.head != Some(true) => after = Some(c),
                        _ => break,
                    }
                }
                Err(e) => return problem_response(&e),
            }
        }
        // `RevisionsCaps` carries no `maxLimit`, so only `limit` bounds the first answer.
        self.first_answer(req, values, limit, None)
    }

    /// `GET /-/export` — the bulk read, served as `application/jsonl` (core.lumen#export).
    ///
    /// `?revisions=` is parsed STRICTLY. A caller asking for a full-history backup and silently
    /// being served current state is the worst failure this route has: both answers are
    /// well-formed JSONL and nothing downstream can tell them apart, so a misspelled value faults
    /// instead of defaulting to `false`.
    ///
    /// A `select` is accepted only where the scope advertises `ExportCaps.selector` (#461 added
    /// the field). Where it does not, the refusal is `invalid-parameter` (400) — core.lumen:1457
    /// is normative: "A scope advertising `selector: false` faults a `select` request `400`
    /// (`invalid-parameter`): the capability is advertised, so a client reads it and omits
    /// `select` rather than being refused." This binding answered 422 while
    /// `reject_unsupported_selector` already answered 400, so the two layers disagreed on the
    /// same request.
    async fn do_export(&self, req: &HttpRequest) -> HttpResponse {
        for key in req.query.keys() {
            if !matches!(key.as_str(), "where" | "select" | "revisions" | "after" | "limit") {
                return bad_param(key, "unsupported export parameter");
            }
        }
        let filter = match self.filter_param(req, "where") {
            Ok(f) => f.unwrap_or_default(),
            Err(resp) => return resp,
        };
        if let Some(refused) = refuse_selector(req, "export") {
            return refused;
        }
        let revisions = match req.query.get("revisions").map(|s| s.as_str()) {
            None => false,
            Some("true") => true,
            Some("false") => false,
            Some(other) => {
                return bad_param(
                    "revisions",
                    &format!(
                        "must be exactly `true` or `false`, got `{other}` — an export served as \
                         current state when a backup was asked for is indistinguishable from a \
                         correct one"
                    ),
                )
            }
        };
        let page = match page_from_query(req) {
            Ok(pg) => pg,
            Err(resp) => return resp,
        };
        if page.from.is_some() {
            return bad_param("from", "`export` resumes from a cut cursor with `after`, not an ordinal");
        }
        let limit = page.limit.map(|l| l as usize);
        if let Some(after) = &page.after {
            return self.resume_export(req, after, revisions, limit);
        }
        // ONE PATTERN: `export` answers in jsonl and takes no `transport`, so one sent to it is not
        // read (core.lumen#Transport). The same holds for `enumerate` and `revisions`.
        //
        // The store is asked for everything and `limit` is applied here: a store frames whatever it
        // returns with `ExportEnd`, which on a cut part would pass a prefix off as the whole export.
        match self.scope.export(&filter, None, revisions, p::Page::default()).await {
            Ok(res) if res.not_implemented => {
                not_offered("export is not implemented by this scope")
            }
            Ok(res) => {
                let records = res.value.unwrap_or_default();
                let total = records.iter().filter(|r| matches!(r, p::ExportRecord::Record(_))).count();
                if limit.map_or(true, |n| n >= total) {
                    return attach(self.export_response(req, &records), &res.protocol);
                }
                let (mut begin, mut rows) = (Vec::new(), Vec::new());
                for record in records {
                    match record {
                        p::ExportRecord::Begin(_) => begin.push(record),
                        p::ExportRecord::Record(_) => rows.push(record),
                        p::ExportRecord::End(_) => {}
                    }
                }
                let filter = req.query.get("where").cloned();
                let cut = std::sync::Arc::new(CutExport { filter, revisions, begin, rows });
                let serial = {
                    let mut cuts = self.cut_exports.lock().unwrap();
                    cuts.push(cut.clone());
                    cuts.len() - 1
                };
                self.export_part(req, serial, &cut, None, limit)
            }
            Err(e) => problem_response(&e),
        }
    }

    /// A later part of a cut export, from the position `after` names.
    fn resume_export(
        &self,
        req: &HttpRequest,
        after: &p::Cursor,
        revisions: bool,
        limit: Option<usize>,
    ) -> HttpResponse {
        let found = read_export_cursor(after).and_then(|(serial, at)| {
            let cut = self.cut_exports.lock().unwrap().get(serial).cloned()?;
            (at <= cut.rows.len()).then_some((serial, at, cut))
        });
        let Some((serial, at, cut)) = found else {
            return bad_param("after", "not a cursor this server's `export` issued");
        };
        if req.query.get("where").is_some_and(|w| !cut.filter.as_ref().is_some_and(|f| w == f || bdp_jsonpatch::json_text_equal(f, w))) {
            return bad_param("where", "differs from the `where` this export was opened with");
        }
        if req.query.contains_key("revisions") && revisions != cut.revisions {
            return bad_param("revisions", "differs from the `revisions` this export was opened with");
        }
        self.export_part(req, serial, &cut, Some(at), limit)
    }

    /// One part of a cut export (core.lumen#export): `ExportBegin` on the first only; `ExportEnd`,
    /// counting the whole export, on the last only; `BDP-Cursor` on every part but the last.
    /// `resume_at` is `None` for the first part.
    fn export_part(
        &self,
        req: &HttpRequest,
        serial: usize,
        cut: &CutExport,
        resume_at: Option<usize>,
        limit: Option<usize>,
    ) -> HttpResponse {
        let start = resume_at.unwrap_or(0);
        let total = cut.rows.len();
        let end = limit.map_or(total, |n| start.saturating_add(n).min(total));
        let mut records = if resume_at.is_none() { cut.begin.clone() } else { Vec::new() };
        records.extend_from_slice(&cut.rows[start..end]);
        if end == total {
            records.push(p::ExportRecord::End(p::ExportEnd { count: total as u64 }));
            return self.export_response(req, &records);
        }
        self.export_response(req, &records).header("BDP-Cursor", &export_cursor(serial, end))
    }

    fn export_response(&self, req: &HttpRequest, records: &[p::ExportRecord]) -> HttpResponse {
        let mut r = HttpResponse::new(200);
        r.headers.push(("content-type".into(), crate::wire::JSONL_MEDIA_TYPE.into()));
        r.body = crate::wire::export_to_jsonl(records, &self.scope_base(req));
        r
    }

    /// `Some(detail)` when the wrapped scope advertises no `ImportCaps.window`, i.e. resume is not
    /// on offer. Read from the scope's OWN advertisement rather than hardcoded, so a store that
    /// later advertises a window stops being refused without this file changing — the same reason
    /// `revisions` is gated on the scope's revision model.
    fn resume_unavailable(&self) -> Option<String> {
        let advertises_window = self.scope.capabilities().iter().any(|c| {
            matches!(c, p::PrimitiveCapabilities::Import(i) if i.window.is_some())
        });
        (!advertises_window).then(|| {
            "this scope advertises no import `window`, so it offers one-shot import only; \
             send the whole stream in one request without `importId`/`fromOrdinal`"
                .to_string()
        })
    }

    /// The absolute base URL to stamp on an `ExportBegin`. The configured public base wins; failing
    /// that the request's own `Host`, which is the base the client demonstrably reached us at.
    fn scope_base(&self, req: &HttpRequest) -> String {
        if let Some(base) = &self.public_base {
            return base.clone();
        }
        match req.header("host") {
            Some(h) => format!("http://{}", h.trim()),
            None => String::new(),
        }
    }

    // ---- writes -----------------------------------------------------------------

    /// `POST /-/create` — 201 with `Location` naming the new resource.
    /// Whether this scope advertises the `aliases` capability — the one input to the intrinsic
    /// carve-out in [`reserved_root_write_refusal`]. Read from the scope rather than assumed, so
    /// the guard follows the advertisement instead of a build-time constant.
    fn aliases_offered(&self) -> bool {
        self.scope.scope_capabilities().aliases.is_some()
    }

    async fn do_create(&self, req: &HttpRequest) -> HttpResponse {
        // CLOSEDNESS FIRST, and the order is the whole point. The strict parse below refuses an
        // undefined member too — `deny_unknown_fields` — but as a deserialization error, which
        // surfaces as `malformed-request` and is indistinguishable from a genuine syntax error.
        // #468 pins `invalid-parameter` for a member Core does not define, so the named check runs
        // first and the strict parse stays behind it as the structural backstop. A body that is
        // not JSON at all passes through this check untouched and is still `malformed-request`.
        if let Some(resp) = reject_undefined_envelope_members(&req.body) {
            return resp;
        }
        let body: WireCreateBody = match serde_json::from_slice(&req.body) {
            Ok(w) => w,
            // Reached only for a genuine parse failure now, or for an undefined member if the
            // check above and this struct's field list ever disagree.
            Err(e) => return malformed(&format!("bad create body: {e}")),
        };
        // `retired` IS REFUSED HERE and ignored on `put` — rc2 makes `retired` service-managed,
        // "minted only by `delete`, refused on `create` and ignored on `put`". Three answers for
        // one member, and the difference is the point: a client cannot FORGE a tombstone at birth,
        // while a `put` round-tripping a representation it read (tombstone or not) is not punished
        // for carrying a field it does not control.
        // ONE CODE WITH THE OTHERS, and the reason this arm is the unruled one.
        //
        // #468 keys the create-refusal on a member being SERVICE-SET / READ-ONLY, not on envelope
        // membership, and names `id` as exactly why: it "is an envelope member a client MAY propose
        // at `create` where the scope advertises `clientProposedId`, so a set-wide reading that
        // refused a proposed id would break that capability". `id` is therefore not service-set and
        // §472's refusal does not reach it; closedness does not either, since Core defines the
        // name. So the spec says nothing about a body `id` at `create`.
        //
        // The KEY was restated at 4e0dfeb3 after I reported that `computed`/`serviceManaged` are
        // body-property modifiers (core.lumen:362) that no envelope member carries, so the clause
        // reached `createdAt`/`provenance`/`retired`/`storageClass` only by implication. It now
        // names both kinds outright. That confirmed this binding's BEHAVIOUR and moved its
        // REASONS: citing the access-mode annotations here would now describe a narrower key than
        // the clause has, which is why this comment says service-set rather than `serviceManaged`.
        //
        // A PROPOSED ID RIDES `requestedId` IN THIS BODY, so refusing a body `id` refuses a
        // REDUNDANT spelling and not the proposal. `id` and `requestedId` are different members:
        // `id` is the envelope's identity, which `create` does not accept, and `requestedId` is the
        // tagged proposal, which it does.
        //
        // THIS COMMENT AND THE MESSAGE BELOW BOTH SAID `?id=` UNTIL 2026-11-29, and the message was
        // on the WIRE — it told a client to propose on a query parameter this same handler refuses
        // a few lines down, so anyone who followed it earned a second 400. The arm was always
        // right; only its explanation named a channel that had moved.
        //
        // It also said the refusal was "this binding's choice, flagged rather than presented
        // as conformance, and if the ruling later says the body may carry a proposed id this arm
        // goes away". The ruling said exactly that (#472, merged e96a7f04) and the arm did NOT go
        // away, because what the body carries is `requestedId` and not `id`.
        if body.id.is_some() {
            return refused_member(
                "id",
                "is not a body member on `create`; propose an identity with `requestedId` \
                 ({kind: \"exact\"|\"prefix\", value}) where the scope advertises \
                 `clientProposedId`",
            );
        }
        if body.storage_class.is_some() {
            return refused_member(
                "storageClass",
                "is service-determined — how a resource is kept is set by the service, never proposed by a writer",
            );
        }
        if body.retired.is_some() {
            return refused_member(
                "retired",
                "is service-managed and minted only by `delete`; a writer MUST NOT forge a tombstone at birth",
            );
        }
        // AND THE OTHER TWO SERVICE-MANAGED MEMBERS, explicitly rather than incidentally.
        //
        // `provenance` and `createdAt` used to be refused only because `deny_unknown_fields` did
        // not recognise them: the right status for the wrong reason, and only while they stayed
        // undeclared. A revision that puts them in the representation makes them KNOWN members and
        // they would be silently accepted — the exact trap `retired` is declared to avoid. Found by
        // a peer sweeping the class after I had named it and guarded one member of it.
        if body.provenance.is_some() {
            return refused_member(
                "provenance",
                "is service-managed and recorded by the service; a writer MUST NOT forge a provenance at birth",
            );
        }
        if body.created_at.is_some() {
            return refused_member(
                "createdAt",
                "is service-managed and stamped at admission; a writer MUST NOT forge a birth time",
            );
        }
        // THE PROPOSAL CHANNEL MOVED TO THE BODY (#472; MERGED at e96a7f04). It was `?id=`
        // here — this binding's own undeclared invention, which is why #472 could say "the one
        // proposal channel" and mean `requestedId`.
        //
        // The refusal below never rested on #472: `?id=` was declared nowhere, so dropping it
        // silently would be the accepted-and-ignored defect with or without the spec change.
        //
        // `?id=` IS REFUSED, NOT IGNORED. Dropping it silently would hand a server-minted id to a
        // caller who asked for a specific one and answer 201 — an accepted-and-ignored input, the
        // defect class this binding spent the day removing from `from`, `select` and the
        // write-model. A client still on the old spelling learns where the proposal went.
        if req.query.contains_key("id") {
            return bad_param(
                "id",
                "the caller-proposed identity moved into the request body as `requestedId` \
                 ({kind: \"exact\"|\"prefix\", value}) — gastownhall/bdp#472. `?id=` was never a \
                 declared parameter and is refused rather than ignored, because ignoring it would \
                 mint a different id and report success",
            );
        }
        // BOTH ARMS ARE HONOURED, and the arm travels to the store as a TYPE rather than
        // collapsing to an `Option<Id>` here.
        //
        // THE `prefix` ARM WAS DECLINED 400 UNTIL 2026-11-30, with a long note arguing the
        // decline was conformant. It was: core.lumen:1084 lets a scope "support a subset — `exact`
        // but not `prefix`, say — and declines an unsupported arm `400` naming it". That argument
        // is why the decline survived as long as it did, and it is worth being precise about what
        // changed. **Not the spec, and not a defect — the capability.** `BdpScope::create` took an
        // exact `Id`, so no backend here COULD mint under a prefix; the refusal reported a real
        // limit truthfully. The hold on the trait-signature change was lifted on 2026-11-30 and
        // the three live backends now mint, so the honest answer moved from a decline to a mint.
        //
        // What this means for anyone reading the old comment in `git log`: a conformant refusal is
        // not a settled design. The subset rule makes per-arm support DISCOVERABLE, which is what
        // lets a scope ship one arm — it does not make shipping one arm the end state. A decline
        // that is conformant today still tells every client that this scope cannot do the thing.
        // A PROPOSED id under a reserved root is refused here, where the proposal is still visible.
        // Both arms carry one: `exact` proposes the id verbatim and `prefix` mints a leaf beneath
        // it, so a `prefix` of `sys/` would mint under the reserved root just as surely.
        if let Some(r) = &body.requested_id {
            if let Some(resp) =
                reserved_root_write_refusal(&r.value, WriteVerb::Create, self.aliases_offered())
            {
                return resp;
            }
        }
        let proposed = match &body.requested_id {
            None => None,
            Some(r) => match r.kind.as_str() {
                "exact" => Some(p::RequestedId::Exact(p::Id(std::sync::Arc::from(
                    r.value.as_str(),
                )))),
                "prefix" => Some(p::RequestedId::Prefix(std::sync::Arc::from(r.value.as_str()))),
                other => {
                    return bad_param(
                        "requestedId",
                        &format!(
                            "unknown `kind` {other:?}; `RequestedId.kind` is `\"exact\"` (propose \
                             `value` verbatim) or `\"prefix\"` (mint a leaf under `value`)"
                        ),
                    )
                }
            },
        };
        // THE FENCE CHECK READS BOTH ARMS. It used to take `proposed` as an `Option<Id>` and so
        // saw every proposal; with the arm typed it has to ask for the spelling, and an arm it
        // does not ask about is an arm that is not checked. A `prefix` of `-` would mint
        // `-/{uuid}`, whose first segment is the action fence and which therefore could never be
        // addressed — the same defect the exact arm is refused for, reached by the other arm.
        if let Some(r) = &proposed {
            let spelling = match (r.exact(), r.base()) {
                (Some(exact), _) => exact.0.to_string(),
                (None, Some(base)) => base.to_string(),
                (None, None) => unreachable!("RequestedId has exactly two arms"),
            };
            if let Some(resp) = reject_fence_id(&spelling) {
                return resp;
            }
        }
        let mut body = body.into_trait();
        localize_authority(&mut body.authority, &self.scope_base(req));
        match self.scope.create(proposed, body).await {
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
        if let Some(resp) =
            reserved_root_write_refusal(id, WriteVerb::Put, self.aliases_offered())
        {
            return resp;
        }
        // `put`'s INPUT IS CLOSED TOO as of #468 — the half of the write model that changed. Same
        // check and same code as `create`: an undefined envelope member is REFUSED, while a
        // service-managed one is IGNORED below, so a `get` → `put` round-trip stays safe.
        //
        // Ahead of the parse, because `deny_unknown_fields` would otherwise answer it first as a
        // deserialization error, which surfaces as `malformed-request`.
        if let Some(resp) = reject_undefined_envelope_members(&req.body) {
            return resp;
        }
        let body: WireCreateBody = match serde_json::from_slice(&req.body) {
            Ok(w) => w,
            Err(e) => return malformed(&format!("bad representation: {e}")),
        };
        // EVERY SERVICE-SET ENVELOPE MEMBER IS IGNORED HERE, deliberately, not dropped by
        // accident: `into_trait` carries none of `retired` / `provenance` / `createdAt` /
        // `storageClass`, so a `put` that round-trips a representation containing them writes a
        // live revision from its writable members alone. That is the difference from `create`,
        // which refuses all five. core.lumen:198 states it for `retired` -- "refused on `create`
        // and ignored on `put`" -- and the ignore side reaches the envelope rather than stopping at
        // a type's body properties, which is what makes 472's rationale ("a `get` -> `put`
        // round-trip of a whole representation is safe") reachable at all. Ruled on
        // 2026-11-26 from 198; ratification pending, and the letter-side answer would flip
        // the test in roundtrip.rs plus this block.
        //
        // `id` IS NOT MERELY IGNORED, because unlike the others it can CONTRADICT the request. The
        // URL is authoritative and `put` is id-rooted, so a body `id` cannot re-target the write:
        // naming the same resource it is redundant and ignored, naming a different one it faults
        // 400. Silently ignoring a mismatch would write this resource from a body the client
        // addressed to another -- a client error reported as success. `rev` inside it is ignored
        // either way: guards ride the request line, so a round-tripped `rev` is never a silent
        // `If-Match`.
        if body.requested_id.is_some() {
            return bad_param("requestedId", "a proposed identity is only valid for create");
        }
        if let Some(body_id) = &body.id {
            if body_id.id != id {
                return malformed(&format!(
                    "body `id` names `{}` but the request targets `{id}`; the URL is authoritative \
                     and a body id cannot re-target a `put`",
                    body_id.id
                ));
            }
        }
        let guards = match guards_from(req, true, &self.scope_base(req)) {
            Ok(g) => g,
            Err(resp) => return resp,
        };
        let target = resource_id_from(id, None);
        let mut body = body.into_trait();
        localize_authority(&mut body.authority, &self.scope_base(req));
        match self.scope.put(target, body, guards).await {
            Ok(res) if res.not_implemented => not_offered("put is not implemented by this scope"),
            Ok(res) => write_ok(&res),
            Err(e) => problem_response(&e),
        }
    }

    /// `PATCH /{id}` — the body is EXACTLY the JSON Patch, and its media type is REQUIRED to be
    /// `application/json-patch+json`: another type faults 415, so an RFC 7396 merge-patch is never
    /// silently applied as though it were RFC 6902.
    async fn do_patch(&self, req: &HttpRequest, id: &str) -> HttpResponse {
        if let Some(resp) =
            reserved_root_write_refusal(id, WriteVerb::Patch, self.aliases_offered())
        {
            return resp;
        }
        match req.content_type().as_deref() {
            Some(JSON_PATCH_MEDIA_TYPE) => {}
            other => {
                return problem(
                    415,
                    WireProblem::of(
                        415,
                        "unsupported-media-type",
                        "Unsupported media type for patch",
                        Some(format!(
                            "a direct patch body must be {JSON_PATCH_MEDIA_TYPE}, got {}",
                            other.unwrap_or("none")
                        )),
                    ),
                )
            }
        }
        let guards = match guards_from(req, false, &self.scope_base(req)) {
            Ok(g) => g,
            Err(resp) => return resp,
        };
        let target = resource_id_from(id, None);
        let patch = p::JsonPatch(p::RawJson(bytes::Bytes::copy_from_slice(&req.body)));
        match self.scope.patch(target.clone(), patch, guards).await {
            Err(p::BdpError::Unprocessable(reason)) if reason.ends_with("\"test\" failed") || reason.ends_with("\"test\" target does not exist") => {
                problem_response(&p::BdpError::PreconditionFailed { id: target, detail: reason })
            }
            Ok(res) if res.not_implemented => not_offered("patch is not implemented by this scope"),
            Ok(res) => write_ok(&res),
            Err(e) => problem_response(&e),
        }
    }

    /// `DELETE /{id}` — no body; the guard rides the request line. Returns the tombstone `Rev` as a
    /// minimal self-describing object, not a raw JSON string.
    async fn do_delete(&self, req: &HttpRequest, id: &str) -> HttpResponse {
        // No primitive here can preview or cascade. Never downgrade either to a real delete.
        for (key, value) in &req.query {
            match (key.as_str(), value.as_str()) {
                ("precondition", _) | ("dryRun" | "cascade", "false") => {}
                ("dryRun" | "cascade", "true") => return bad_param(key, "not offered by this scope"),
                ("dryRun" | "cascade", _) => return bad_param(key, "expected true or false"),
                _ => return bad_param(key, "unknown delete parameter"),
            }
        }
        // `delete` IS part of the alias mechanism, so it goes through the same guard rather than
        // being left open. Ruled 2026-12-01: "sys/aliases was a namespace we specifically SUPPORT
        // create/put/delete on to create, delete, or update aliases." core.lumen#Alias agrees —
        // "`put` binds or repoints it, `delete` removes it". Guarding create/put/patch and leaving
        // `delete` unguarded would have let anyone retire an intrinsic under a reserved root the
        // scope does not implement, which is the same defect pointed the other way.
        if let Some(resp) =
            reserved_root_write_refusal(id, WriteVerb::Delete, self.aliases_offered())
        {
            return resp;
        }
        let guards = match guards_from(req, false, &self.scope_base(req)) {
            Ok(g) => g,
            Err(resp) => return resp,
        };
        let target = resource_id_from(id, None);
        match self.scope.delete(target, guards).await {
            Ok(res) if res.not_implemented => not_offered("delete is not implemented by this scope"),
            Ok(res) => {
                // `core.lumen#DeleteResult`. `rev` is the tombstone revision, ABSENT on an
                // unversioned scope (no tombstone kept) rather than an empty string. This binding
                // offers neither `cascade` nor `dryRun`, so `cascaded` is empty and `dryRun` is
                // false — their base values.
                let rev = res
                    .value
                    .as_ref()
                    .and_then(|r| r.rev.as_ref().map(|v| v.0.to_string()))
                    .or_else(|| res.protocol.rev.as_ref().map(|v| v.0.to_string()));
                let out = serde_json::to_vec(&WireDeleteResult {
                    rev,
                    cascaded: vec![],
                    dry_run: false,
                })
                .unwrap();
                attach(HttpResponse::json(200, out), &res.protocol)
            }
            Err(e) => problem_response(&e),
        }
    }
}

// ---- helpers --------------------------------------------------------------------

/// The primitives THIS BINDING serves. The capabilities document is intersected with it, so the
/// advertisement and the routing table are one statement rather than two that can drift.
///
/// Deliberately a mirror of `client::remote_forwards`. They are two functions rather than one
/// because they answer different questions — what a server routes, what a client forwards — and a
/// single shared list would make the next asymmetry unrepresentable instead of merely absent.
fn binding_routes(cap: &p::PrimitiveCapabilities) -> bool {
    use p::PrimitiveCapabilities as C;
    matches!(
        cap,
        C::Get(_)
            | C::List(_)
            | C::Changes(_)
            | C::Revisions(_)
            | C::Export(_)
            | C::Import(_)
            | C::Create(_)
            | C::Put(_)
            | C::Patch(_)
            | C::Delete(_)
            // Routed since the v0 bridge's call plumbing (2026-12-06): `do_call`. Advertised
            // only when the SCOPE lists `Call`, so a scope without it is unchanged.
            | C::Call(_)
    )
}

// A more specific range overrides a wildcard, including when its quality is zero.
fn accepts(req: &HttpRequest, media: &str) -> bool {
    let Some(header) = req.header("accept") else { return true };
    let mut best = None;
    for range in header.split(',') {
        let mut parts = range.split(';').map(str::trim);
        let name = parts.next().unwrap_or_default().to_ascii_lowercase();
        let specificity = if name == media { 2 } else if name == "application/*" { 1 }
            else if name == "*/*" { 0 } else { continue };
        let quality = parts.filter_map(|p| p.split_once('='))
            .find(|(k,_)| k.trim().eq_ignore_ascii_case("q"))
            .map(|(_,v)| v.trim().parse::<f32>().unwrap_or(0.0)).unwrap_or(1.0);
        best = best.max(Some((specificity, quality > 0.0 && quality <= 1.0)));
    }
    matches!(best, Some((_,true)))
}

fn not_acceptable() -> HttpResponse {
    problem(406, WireProblem::of(406, "not-acceptable", "No acceptable representation", None))
}

/// An authority naming this scope, by its own URL or by a bare scope id, is stored in the relative
/// form, so that writing back what a read served changes nothing.
fn localize_authority(authority: &mut Option<p::ResourceId>, base: &str) {
    if let Some(a) = authority {
        let ours = matches!(&a.scope, p::Scope::Named(n) if !base.is_empty()
            && (!p::is_absolute_uri(&n.0)
                || n.0.trim_end_matches('/') == base.trim_end_matches('/')));
        if ours {
            a.scope = p::Scope::This;
        }
    }
}

/// Makes a filter that arrived over the wire mean what the client meant, whatever form the store
/// keeps an authority in (bdp#794). A condition on the `authority` member compares what a read
/// serves; an `is-type` authority is matched in the stored form.
fn localize_filter(filter: &mut p::Filter, base: &str) {
    filter.0 = std::mem::take(&mut filter.0)
        .into_iter()
        .map(|mut condition| {
            let on_authority =
                condition.field().and_then(|f| f.0.first()).is_some_and(|root| root == "authority");
            if on_authority && !base.is_empty() {
                resolve_authority_operand(&mut condition, base);
                return p::ListCondition::ServedFrom {
                    base: base.to_string(),
                    condition: Box::new(condition),
                };
            }
            localize_is_type(&mut condition, base);
            condition
        })
        .collect();
}

fn localize_is_type(condition: &mut p::ListCondition, base: &str) {
    match condition {
        p::ListCondition::Not { condition } => localize_is_type(condition, base),
        p::ListCondition::IsType { r#type, .. } => localize_authority(&mut r#type.authority, base),
        _ => {}
    }
}

/// Resolves a value compared with `authority`, or with `authority.scope`, against this scope: one
/// with no scope, or a bare scope id, names this scope. An absolute one is left exactly as written.
fn resolve_authority_operand(condition: &mut p::ListCondition, base: &str) {
    use serde_json::Value;
    match condition {
        p::ListCondition::Not { condition } => resolve_authority_operand(condition, base),
        p::ListCondition::Compare { field, op, value }
            if matches!(op, p::CompareOp::Eq | p::CompareOp::Ne | p::CompareOp::In) =>
        {
            let Ok(mut operand) = serde_json::from_slice::<Value>(&value.0) else { return };
            let member = field.0.get(1).map(String::as_str);
            let resolve = |v: &mut Value| match (member, v) {
                (None, Value::Object(a)) if a.contains_key("id") => {
                    let scope = p::served_scope(a.get("scope").and_then(Value::as_str), base);
                    let scope = scope.to_string();
                    a.insert("scope".into(), scope.into());
                }
                (Some("scope"), Value::String(s)) => *s = p::served_scope(Some(s), base).to_string(),
                _ => {}
            };
            match (*op, &mut operand) {
                (p::CompareOp::In, Value::Array(set)) => set.iter_mut().for_each(resolve),
                (_, one) => resolve(one),
            }
            *value = p::RawJson(operand.to_string().into_bytes().into());
        }
        _ => {}
    }
}

/// Refuses every selector parameter: no read here advertises a selector, and a projection is never
/// ignored (bdp#743). So no `expand` name is accepted, known or unknown (bdp#767).
fn refuse_selector(req: &HttpRequest, op: &str) -> Option<HttpResponse> {
    let k = ["select", "include", "omit", "expand"]
        .into_iter()
        .find(|k| req.query.contains_key(*k))?;
    Some(bad_param(k, &format!("this scope advertises no selector on `{op}`; re-send without `{k}`")))
}

/// `show` of an intrinsic resource (core.lumen#StorageClass, bdp#695). Its `id.rev` is a validator
/// derived from its content, for conditional reads. It is not a revision, so it cannot be pinned.
fn intrinsic_show(req: &HttpRequest, mut rep: serde_json::Value) -> HttpResponse {
    if let Some(refused) = refuse_selector(req, "show") {
        return refused;
    }
    if req.query.contains_key("revision") {
        return bad_param("revision", "an intrinsic resource keeps no revisions; read it unpinned");
    }
    let rev = stamp_intrinsic(&mut rep);
    let tag = format!("\"{rev}\"");
    let unchanged = req
        .header("if-none-match")
        .is_some_and(|v| v.split(',').any(|t| t.trim() == tag));
    if unchanged {
        return HttpResponse::new(304).header("ETag", &tag);
    }
    HttpResponse::json(200, serde_json::to_vec(&rep).unwrap()).header("ETag", &tag)
}

/// Compute the validator from the unpinned bead for both reflect and GET.
pub(crate) fn stamp_intrinsic(rep: &mut serde_json::Value) -> String {
    rep["id"].as_object_mut().expect("intrinsic id").remove("rev");
    let rev = content_validator(&serde_json::to_vec(rep).unwrap());
    rep["id"]["rev"] = rev.clone().into();
    rev
}

/// FNV-1a, 64-bit: the same content gives the same validator across restarts.
fn content_validator(bytes: &[u8]) -> String {
    let hash = bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    format!("{hash:016x}")
}

/// A resource in its wire form, as a value in a read snapshot.
fn wire_value(rep: &p::Resource, base: &str) -> serde_json::Value {
    serde_json::to_value(WireRep::from_trait(rep).served_from(base))
        .expect("a representation serializes")
}

fn export_cursor(serial: usize, position: usize) -> String {
    crate::http::b64url_encode(format!("export.{serial}.{position}").as_bytes())
}

/// Unpack [`export_cursor`], after the base64url layer has been removed.
fn read_export_cursor(c: &p::Cursor) -> Option<(usize, usize)> {
    let rest = std::str::from_utf8(&c.0).ok()?.strip_prefix("export.")?;
    let (serial, position) = rest.split_once('.')?;
    Some((serial.parse().ok()?, position.parse().ok()?))
}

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
fn guards_from(req: &HttpRequest, is_put: bool, base: &str) -> Result<p::Guards, HttpResponse> {
    let mut g = p::Guards::default();

    // `If-Match: "<Rev>"` — a double-quoted STRONG entity-tag (RFC 9110 §8.8.3).
    if let Some(v) = req.header("if-match") {
        let v = v.trim();
        if v == "*" {
            g.if_present = true;
        } else if !(v.starts_with('"') && v.ends_with('"') && v.len() >= 2) {
            return Err(bad_param(
                "If-Match",
                "the revision guard must be a double-quoted strong entity-tag, e.g. If-Match: \"rev-3\"",
            ));
        }
        if !g.if_present { g.if_revision = Some(p::Rev(std::sync::Arc::from(v.trim_matches('"')))); }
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
            return Err(malformed("If-None-Match is only valid on put"));
        }
        g.if_absent = true;
    }

    // `?revive=true` is a `put` parameter. Strict, so a misspelling is not read as false.
    if is_put {
        match req.query.get("revive").map(String::as_str) {
            None | Some("false") => {}
            Some("true") => g.revive = true,
            Some(_) => return Err(bad_param("revive", "`revive` is `true` or `false`")),
        }
    }

    // `?precondition=<Filter>` — the state guard, in the same grammar `list.where` uses.
    if let Some(s) = req.query.get("precondition") {
        match crate::wire::filter_from_json(s) {
            Ok(mut f) => {
                localize_filter(&mut f, base);
                g.precondition = Some(f);
            }
            Err(e) => return Err(bad_param("precondition", &e)),
        }
    }
    Ok(g)
}

fn page_from_query(req: &HttpRequest) -> Result<p::Page, HttpResponse> {
    let mut pg = p::Page::default();
    // `after` (Cursor) XOR `from` (Ordinal) — there is no revision-keyed read cursor.
    if let Some(v) = req.query.get("after") {
        // FAULTS NOW, where it used to decode silently. The old base64url decoder dropped invalid
        // bytes, so a corrupted `after` resumed from a DIFFERENT position and answered 200.
        // core.lumen:643 puts the floor controls under "MUST fault `400` on a malformed value", and
        // `from` and `limit` below already did — `after` was the one that did not.
        match crate::http::b64url_decode(v) {
            Some(raw) => pg.after = Some(p::Cursor(bytes::Bytes::from(raw))),
            None => {
                return Err(bad_param(
                    "after",
                    "not a valid cursor: a cursor is opaque base64url (RFC 4648 §5, unpadded) and \
                     is only ever echoed back from a previous page",
                ))
            }
        }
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

/// A write under a RESERVED first segment (`sys`, `bdp`) is refused unless an intrinsic defines it.
///
/// Ruled on 2026-12-01, closing the open direction in gastownhall/bdp#504: "creating
/// new beads/resources directly under sys should fail", and "an intrinsic MAY define behaviors
/// that use create/put/patch on its own bead ID or subordinate bead IDs (but are unlikely to) so
/// the default behavior should be to reject attempts to create under /sys".
///
/// WHAT IT FIXES. On a scope advertising no `aliases`, `PUT /sys/aliases/x` answered **200** and
/// stored a resource with `type: "alias"` and a `target`, while `GET /x` answered 404 — and
/// core.lumen#Alias designates `get sys/aliases/{name}` as the is-an-alias test ("present ⇒ it is
/// an alias"), so core's own check returned a false positive for an inert binding any caller could
/// mint.
///
/// THE CARVE-OUT IS NOT HYPOTHETICAL — `sys/aliases/{name}` IS the exception, and I first wrote
/// this comment as though the table were empty and that entry merely "expected". That was corrected
/// (2026-12-01) with an instruction to check the spec for the exact verbs rather than take the
/// recollection. Checked, and the verb list is NARROWER than either reading said.
///
/// core.lumen#Alias, the normative line: an `Alias` "is managed entirely through the existing
/// primitives — `put` binds or repoints it, `delete` removes it, `get` reads it, and `list` over
/// `sys/aliases` (filtered on `target`) enumerates the names". §1.9 says the same in prose: it is
/// "bound, read, repointed and removed with the ordinary primitives".
///
/// So the sanctioned WRITES at a binding are exactly `put` and `delete`. `create` is NOT one:
/// binding is `put`, and so is repointing ("update"). Core does mention `create` twice in this
/// section, but both are about the SCOPE-ROOT namespace colliding with an alias name — "`create`
/// (or an id-rooted `put`) at a name that is a live alias is refused `identity-taken`" — never
/// about minting at `sys/aliases/{name}`. Its one `patch` mention is the OVERLAY ("`get`, `put`,
/// `patch` and `delete` on an alias NAME act on the TARGET"), which is the opposite case: core is
/// explicit that "the binding itself is addressed directly at `sys/aliases/{name}`, never through
/// the overlay". So `patch` is not a verb for mutating a binding either.
///
/// Hence `WriteVerb`: a verb-aware carve-out, admitting `put` and `delete` alone. Guarding by
/// PREFIX only — which is what this did first — would have let a `create` with a proposed id of
/// `sys/aliases/x`, and a `patch` of a binding, through on a spec that sanctions neither.
///
/// The gate follows the ADVERTISEMENT, not a build-time constant, because core also says aliases
/// "are present only when the scope advertises the `aliases` capability". What is empty today is
/// the set of scopes here that advertise it — a different statement from the exception being
/// absent, and the reason `tests/reserved_roots.rs` stands up a scope that does advertise it
/// rather than leaving this arm to execute for the first time in production.
///
/// NOT CONSTRAINED HERE: whether an alias `{name}` may itself contain a `/`. Core writes
/// `{name}` and never says, and ids carry slashes freely elsewhere, so any non-empty remainder is
/// admitted rather than inventing a rule.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum WriteVerb {
    Create,
    Put,
    Patch,
    Delete,
}
///
/// THE MODEL, SETTLED: reserved-root writes are DEFAULT-DENY, governed by PER-INTRINSIC VERB
/// SANCTION. A write under a reserved first segment is refused unless the intrinsic owning that
/// path sanctions that verb, and the default is that no verb is sanctioned. `Alias` sanctions
/// `put` + `delete` at `sys/aliases/{name}` bindings on a scope advertising `aliases`; no other
/// intrinsic sanctions anything today.
///
/// This replaces an earlier caveat here which flagged that refusing a `put`/`patch` REPLACING an
/// existing reserved-root bead went one step past the ruling's words, since it spoke of
/// CREATION. It does not: there is no create-vs-replace axis, only which verbs are sanctioned, so
/// replacement is the same default-deny rule reached by a different verb. Creation was ruled
/// (2026-12-01); the spec owner confirmed the general form and that this function
/// is conformant to it. The core.lumen MATERIALIZATION of the general rule — and where each
/// intrinsic's verb set lives — extends the ruling past its words and so awaits an explicit ruling;
/// the behaviour here is the same under either statement, which is why nothing is held on it.
fn reserved_root_write_refusal(
    id: &str,
    verb: WriteVerb,
    aliases_offered: bool,
) -> Option<HttpResponse> {
    let first = id.split('/').next().unwrap_or("");
    if first != "sys" && first != "bdp" {
        return None;
    }
    // --- the intrinsic carve-out table: one entry, and verb-aware ---
    const ALIAS_ROOT: &str = "sys/aliases/";
    let is_binding = id.starts_with(ALIAS_ROOT) && id.len() > ALIAS_ROOT.len();
    let sanctioned = matches!(verb, WriteVerb::Put | WriteVerb::Delete);
    if aliases_offered && is_binding && sanctioned {
        return None;
    }
    Some(bad_param(
        "id",
        &format!(
            "`{first}` is a reserved first path segment and this scope defines no intrinsic \
write under it: a caller may not mint a resource there. A resource stored under a reserved \
root that the scope does not implement is unreachable by the behaviour its path implies"
        ),
    ))
}

/// THE HTTP STATUS LINE IS NORMATIVE AND THE BODY'S `status` MEMBER IS A COPY OF IT, so this
/// overwrites the copy rather than trusting it. Ruled 2026-11-28: the status line is the
/// authoritative wire status and the Problem body's `status` is advisory and MUST equal it (RFC 9457
/// makes it SHOULD-match), so a reply carrying HTTP 409 with `"status":400` is a defect.
///
/// IT WAS EXACTLY THAT DEFECT AN HOUR AGO. The two were set in separate statements — `WireProblem::of(…)`
/// chose one and the arm's `return (…, out)` chose the other — and moving `validation-failed` to 400
/// updated only the first, so the binding served 409 with a body claiming 400. A test caught it only
/// because it asserts the RAW response status; an envelope describing itself is not evidence about
/// the envelope.
///
/// Deriving the copy here makes the drift UNREPRESENTABLE instead of merely tested, which is the
/// fix that doesn't need anyone to remember it. Every fault reply in this binding goes through here.
fn problem(status: u16, mut prob: WireProblem) -> HttpResponse {
    prob.status = status;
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

/// The TEN members a write body may name, for the input-closedness check below.
///
/// RENAMED from `DEFINED_WRITE_BODY_MEMBERS` when `requestedId` arrived (#472), because it is no
/// longer the envelope: `WriteBody` is the full `rep<T>` representation PLUS `requestedId`, which is
/// a create-time proposal and not a member of any representation. Keeping the old name would have
/// made the const assert something false about its own contents — the defect class this file has
/// been clearing all day.
///
/// Closedness is about whether Core defines the NAME at all, not whether a writer may SET it: a
/// defined-but-read-only member is answered separately (refused on `create`, ignored on `put`), and
/// `requestedId` is read by `create` and refused by `put`.
const DEFINED_WRITE_BODY_MEMBERS: [&str; 10] = [
    "id", "authority", "type", "body", "metadata", "provenance", "createdAt", "storageClass",
    "retired", "requestedId",
];

/// A member supplied on a write that Core does not allow there: 400 `invalid-parameter`.
///
/// NOT `malformed-request`, and the distinction is the whole point of this helper. #468 pins ONE
/// code for both halves of the write model — *"an envelope member Core does not define is refused
/// `400` (`invalid-parameter`)"* and a read-only member on `create` *"is refused `400`
/// (`invalid-parameter`)"*. This binding answered every one of them `malformed-request`: the right
/// STATUS for the wrong CODE, which a client branching on `code` reads as a syntax error in its own
/// serializer rather than as "you sent a member you do not control". `malformed-request` stays for
/// a body that genuinely does not parse.
fn refused_member(member: &str, detail: &str) -> HttpResponse {
    problem(
        400,
        WireProblem::of(
            400,
            "invalid-parameter",
            "Invalid parameter",
            Some(format!("`{member}`: {detail}")),
        ),
    )
}

/// INPUT CLOSEDNESS for `create` and `put` — an envelope member Core does not define is REFUSED.
///
/// #468 made `put`'s input closed as `create`'s already was. The structural guard is
/// `#[serde(deny_unknown_fields)]` on `WireCreateBody`, and it was already refusing these — but at
/// `malformed-request`, because an unknown field surfaces as a deserialization error
/// indistinguishable from a syntax error. The code is the part the ruling pins, so the check is
/// done HERE, before the strict parse, where the offending member can be named.
///
/// It inspects only TOP-LEVEL keys and deliberately does not reach inside `body`/`metadata`: *"this
/// does not reach inside `body`/`metadata`, which Core does not interpret"*. A domain type's body
/// may carry anything, including a property called `storageClass`.
///
/// `deny_unknown_fields` is left in place behind this as a backstop rather than removed: two guards
/// where one is about the CODE and one is structural, and if this list ever drifts from the struct
/// the strict parse still refuses rather than silently accepting.
fn reject_undefined_envelope_members(raw: &[u8]) -> Option<HttpResponse> {
    let v: serde_json::Value = serde_json::from_slice(raw).ok()?;
    let obj = v.as_object()?;
    for key in obj.keys() {
        if !DEFINED_WRITE_BODY_MEMBERS.contains(&key.as_str()) {
            return Some(refused_member(
                key,
                &format!(
                    "is not an envelope member Core defines, and a write's input is CLOSED \
                     (gastownhall/bdp#468) — it is refused, not ignored. Core defines \
                     {DEFINED_WRITE_BODY_MEMBERS:?}; a domain property belongs inside `body`"
                ),
            ));
        }
    }
    None
}

fn caller_provenance(value: &serde_json::Value) -> bool {
    let Some(obj) = value.as_object() else { return false };
    obj.iter().all(|(name, v)| match name.as_str() {
        "metadata" => v.is_object(),
        "message" => v.is_string(),
        "principals" => v.as_array().is_some_and(|items| items.iter().all(|item| {
            let Some(fields) = item.as_object() else { return false };
            fields.contains_key("id") && fields.iter().all(|(key, val)| match key.as_str() {
                "id" => val.as_str().is_some_and(|s| !s.chars().any(char::is_whitespace) && url::Url::parse(s).is_ok()),
                "displayName" => val.is_string(),
                "roles" => val.as_array().is_some_and(|a| a.iter().all(|r| r.is_string())),
                _ => false,
            })
        })),
        _ => false,
    })
}

fn valid_key(key: &str) -> bool {
    (1..=256).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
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
/// A process-unique `CallId` (core.lumen#CallId is an opaque string). Time plus a counter, so two
/// calls in one nanosecond still differ; uniqueness ACROSS processes is not claimed.
fn mint_call_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("call-{nanos:x}-{:x}", SEQ.fetch_add(1, Ordering::Relaxed))
}

fn unsupported_capability() -> HttpResponse {
    problem(501, WireProblem::of(501, "capability-not-supported", "Capability not supported", None))
}

fn not_offered(detail: &str) -> HttpResponse {
    problem(
        405,
        WireProblem::of(405, "capability-not-supported", "Capability not supported", Some(detail.to_string())),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `DEFINED_WRITE_BODY_MEMBERS` MUST BE `WireCreateBody`'S FIELDS, ENFORCED BY THE COMPILER.
    ///
    /// Input closedness is checked against this hand-written list of nine names, so a member that
    /// is on the struct and NOT on the list would be accepted by `reject_undefined_envelope_members`
    /// — and a member on the list and not on the struct would be let past this check only to be
    /// refused by serde as `malformed-request`, which is the exact code #468 moved off. Either
    /// drift re-opens the hole the named check exists to close, and nothing tied the two together.
    ///
    /// The destructuring has no `..`, so a field added to `WireCreateBody` fails to compile HERE
    /// and names itself. `deny_unknown_fields` remains the structural backstop; this is what keeps
    /// the two guards from disagreeing silently.
    #[test]
    fn defined_write_body_members_are_exactly_the_create_body_fields() {
        let body: WireCreateBody = serde_json::from_str(r#"{"type":"issue","body":{}}"#)
            .expect("a minimal representation parses");
        // NO `..`: a new field on `WireCreateBody` is a compile error on this line.
        let WireCreateBody {
            retired: _,
            id: _,
            storage_class: _,
            provenance: _,
            created_at: _,
            authority: _,
            r#type: _,
            body: _,
            metadata: _,
            requested_id: _,
        } = body;

        // The wire names, matching the destructuring above field for field. Order differs from the
        // envelope's because this struct is ordered by how the two write ops answer each member,
        // and the closedness check is a membership test, not an ordered one — so this compares as
        // a SET while the envelope const compares as a sequence.
        let mut from_struct = [
            "retired", "id", "storageClass", "provenance", "createdAt", "authority", "type",
            "body", "metadata", "requestedId",
        ];
        let mut declared = DEFINED_WRITE_BODY_MEMBERS;
        from_struct.sort_unstable();
        declared.sort_unstable();
        assert_eq!(
            declared.to_vec(),
            from_struct.to_vec(),
            "the closedness check must enumerate exactly the members `WireCreateBody` declares. \
             If the destructuring above compiled and this failed, the const and the struct have \
             drifted and closedness is answering about a different set than the parser"
        );
    }

    /// EVERY CODE THIS FILE EMITS DIRECTLY, CLASSIFIED — the other side of a producer boundary.
    ///
    /// `wire.rs`'s census drives `WireProblem::from_error` and sees nothing emitted here. This
    /// file reaches the wire through `refused_member`, `bad_param`, `not_offered` and six direct
    /// `problem(...)` sites, none of which passes through `from_error`, so until this test the
    /// HTTP layer was conformant-but-unwatched: all five of its codes are registered, and nothing
    /// would have caught a new refusal reaching for a pack code or an unregistered one. The call
    /// pack's four codes are exactly what a `call` route would naturally reach for.
    ///
    /// A PEER'S DESIGN, taken rather than rebuilt (`conformance/gate/src/http_problem_codes.rs`
    /// is the same guard on that tree, where the mirror holds: its HTTP layer is guarded and its
    /// trait-level array is stale-but-latent, because none of its stale entries is reachable from
    /// its `from_error`). Two of those four checks transfer and two do not, and the ones that do not
    /// are worth saying out loud:
    ///
    ///   * that register of KNOWN-UNREGISTERED sites, pinned at 16, has no counterpart here: all
    ///     five of my codes are in `CORE_D9`, so the register would be empty, and an empty
    ///     known-gap list asserted non-vacuous is a branch that cannot execute. Instead the
    ///     membership assertion below covers EVERY site, with no exemption list to go stale.
    ///   * that staleness direction — "the register names only LIVE gaps" — is what stops a
    ///     repaired site leaving a false entry behind. With no exemption register there is no
    ///     entry to go stale, which is why that check is absent rather than forgotten. The moment
    ///     anything here needs an exemption, it needs that check too.
    ///
    /// TWO COUNTS, NOT ONE, and this is the lesson that peer paid a run for. Refusals funnelled
    /// through a shared helper with the code in a VARIABLE instead of a literal per arm, and the
    /// scanner's site count fell 26→24 while the unregistered count fell 16→14 — which reads
    /// exactly like two repairs. Indistinguishable from progress, in the direction that closes an
    /// audit. So the SITE count and the DISTINCT-PAIR count are different quantities and both are
    /// pinned: a helper refactor moves one while you are reading the other.
    ///
    /// The scan is a literal one, which is the weak instrument ([[helper-hides-the-literal]]) and
    /// is used deliberately for the DENOMINATOR only — how many emit sites exist is a question
    /// about this file's text, and behaviour cannot answer it. What each site actually emits is
    /// asserted behaviourally by the roundtrip suite. Note the scanner reads its own source, so
    /// THE MARKER IS BUILT AT RUNTIME so that it cannot be spelled anywhere in this file — not in
    /// prose, not in this comment. I wrote the first version with the marker as a string literal
    /// and the token in the doc above it, and the scan found ELEVEN sites against eight calls: two
    /// of mine and one PRE-EXISTING doc comment at line 1285 that mentions the constructor. The
    /// trap I had just written a warning about, one paragraph below the warning.
    ///
    /// Worse than the count: the first parser skipped forward to the next DIGIT, so a prose
    /// mention ran on into the following real call and mis-parsed it — a silent wrong answer, not
    /// just a wrong total. So the parse now requires a status literal IMMEDIATELY after the open
    /// paren (whitespace only), which is what distinguishes a call from a mention and is the
    /// quantity this test is actually about. A bare-marker count is 11 and is a DIFFERENT
    /// QUANTITY: this file's text mentions the constructor more often than it calls it.
    #[test]
    fn every_code_this_file_emits_directly_is_in_core_d9() {
        // COMMENT LINES ARE STRIPPED BEFORE THE SCAN, and this is the SECOND defence against
        // prose, not a duplicate of the runtime-built marker. A peer framed these as alternatives
        // chosen by geometry — scanner inside the scanned file takes a runtime marker, scanner
        // outside it strips comments — and for that tree that is right. For mine it is incomplete,
        // measured: the runtime marker only stops THE SCANNER'S OWN literal from self-counting.
        // Every OTHER doc comment in this file is an independent source, there is already one at
        // line ~1285 naming the constructor, and a syntactically COMPLETE example in a comment
        // parses as a call — injected one and the count went 8 -> 9, with the obvious "fix" being
        // to bump the pin and thereby assert over prose.
        //
        // So a scanner living inside the file it scans needs BOTH: the marker unspellable so the
        // scanner cannot count itself, and comments stripped so the file can document its own
        // helpers freely. This file SHOULD explain these emit sites; the instrument must tolerate
        // that rather than the file being written around the instrument.
        //
        // Whole-line only, which is the conservative choice: a trailing comment after code is left
        // alone, so no string literal containing `//` can be truncated. It would not matter here
        // either way — a trailing comment cannot precede the marker on its line — but a stripper
        // that can corrupt a code line is a worse instrument than one that keeps a few.
        let src: String = include_str!("server.rs")
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let src = src.as_str();
        let mark = format!("WireProblem{}of(", "::");
        let mut sites: Vec<(u16, String)> = Vec::new();
        let mut mentions = 0usize;
        for (at, _) in src.match_indices(mark.as_str()) {
            mentions += 1;
            let rest = &src[at + mark.len()..];
            // POSITIONALLY ANCHORED AT EVERY STEP, AND NO FORWARD SEARCH ANYWHERE. A peer's
            // design, taken after a description of it exposed a live hole in mine: my first
            // version anchored the STATUS and then hunted forward for the next `"` to get the
            // code. Measured on this file, that read the TITLE as the code — and when the title
            // happened to be a string already in the pair set, dedup absorbed it, both counts
            // held, and the census PASSED while the site's real code went unclassified. A silent
            // wrong answer in a guard I had shipped an hour earlier.
            //
            // Each step below either matches immediately or `continue`s. A dropped site is NOT
            // silent: it lowers `sites.len()` and the pin at 8 fires. That is the two defences
            // composing — anchoring refuses to guess, and the count notices the refusal.
            let after_mark = rest.trim_start();
            let digits: String = after_mark.chars().take_while(|c| c.is_ascii_digit()).collect();
            if digits.is_empty() {
                continue;
            }
            let after_status = after_mark[digits.len()..].trim_start();
            let Some(after_comma) = after_status.strip_prefix(',') else {
                continue;
            };
            let Some(open_quote) = after_comma.trim_start().strip_prefix('"') else {
                continue;
            };
            let code: String = open_quote.chars().take_while(|&c| c != '"').collect();
            sites.push((digits.parse().expect("digits"), code));
        }

        // Split Protocol 0f52b3a4 §7.3 mandates exactly this additional
        // refusal for an absent optional intrinsic. Keep the frozen D.9
        // census unchanged and check the split-only site independently.
        let mut joined = Vec::new();
        sites.retain(|(status,code)| {
            if *status != 501 {return true}
            joined.push(code.clone());
            false
        });
        assert_eq!(joined, ["capability-not-supported"]);
        assert_eq!(
            sites.len(),
            9,
            "expected 9 literal emit CALLS in server.rs, found {} (the marker is mentioned \
             {mentions} times in all — prose included, which is why the two are counted \
             separately). This is the DENOMINATOR: a new emit site nobody classified moves it. If \
             a refactor funnelled these through a helper taking the code as a VARIABLE, this count \
             FALLS and reads like a cleanup — the one failure mode a literal scanner has, and the \
             reason the distinct-pair count below is pinned separately",
            sites.len()
        );
        assert!(!sites.is_empty(), "the scan found nothing; the marker or the parse is broken");

        let mut pairs: Vec<(u16, String)> = sites.clone();
        pairs.sort();
        pairs.dedup();
        assert_eq!(
            pairs.len(),
            6,
            "expected 6 distinct (status, code) pairs, found {}: {pairs:?}. Pinned SEPARATELY from \
             the site count because the two move independently — eight sites answering five \
             distinct ways today, and a helper refactor changes the first without touching the \
             second",
            pairs.len()
        );

        for (status, code) in &pairs {
            let c = code.as_str();
            assert!(
                !crate::wire::PACK_CODES.contains(&c),
                "{c} left Core's D.9 in #473 and is not Core's to emit, but an HTTP-layer site \
                 here emits it at {status}. This is the hole this test exists for: `wire.rs`'s \
                 census cannot see this file"
            );
            assert!(
                !crate::wire::OFF_SURFACE_5XX.contains(&c),
                "{c} is the 503 convention shape, not a declared code; a direct refusal site here \
                 emitted it at {status}. Backend faults reach the wire through `from_error`, which \
                 `wire.rs` already guards — a literal here means a refusal path is claiming a \
                 transport failure"
            );
            assert!(
                crate::wire::CORE_D9.contains(&c),
                "{c} (emitted at {status}) is in none of the three registers: not Core's D.9, not \
                 a pack code moved out by #473, not the off-surface 5xx convention"
            );
            assert!(
                *status < 500,
                "{c} is a registered D.9 code emitted at {status}; D.8 puts the whole 5xx band \
                 off-surface, so a registered code there is unbranchable by construction"
            );
        }
    }
}
impl<S: BdpScope> Server<S> {
    async fn installed_show(&self, mut req: HttpRequest, route: Route, markdown: bool) -> HttpResponse {
        use crate::stdlib::select::Selector;
        if !accepts(&req, "application/json") {
            return not_acceptable();
        }
        let select = match req.query.remove("select") {
            Some(text) => {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
                    return bad_param("select", "expected JSON");
                };
                if let Err(e) = crate::rc51::check_parameter("show", "select", &v) {
                    return problem_response(&e);
                }
                match Selector::parse(&Some(v)) {
                    Ok(Some(s)) if s.expand.is_empty() => Some(s),
                    _ => return bad_param("select", "unsupported selection"),
                }
            }
            None => None,
        };
        if req.query.keys().any(|k| k != "revision") {
            return bad_param("query", "expected revision or select");
        }
        if req.query.contains_key("revision")
            && matches!(
                self.scope.scope_capabilities().revision_model,
                p::RevisionModel::Unversioned
            )
        {
            return bad_param("revision", "unversioned scope");
        }
        let condition = req.header("if-none-match").map(str::to_owned);
        req.headers
            .retain(|(k, _)| !k.eq_ignore_ascii_case("if-none-match"));
        let caps=route==Route::Capabilities;
        let mut result = match route {
            Route::Capabilities => self.do_capabilities(&req),
            Route::Get(id) => self.do_get(&req, &id).await,
            _ => unreachable!(),
        };
        if result.status != 200 {
            return result;
        }
        if markdown || select.is_some() {
            let Ok(doc)=serde_json::from_slice::<serde_json::Value>(&result.body) else {
                return problem_response(&p::BdpError::Backend("invalid resource".into()));
            };
            let visible = select.as_ref().map(|s| s.project(&doc));
            if markdown && (caps || doc["body"].is_object()) {
                result.body = self.render_point(&doc, visible.as_ref().unwrap_or(&doc), caps).into_bytes();
                result.headers.retain(|(k,_)| !k.eq_ignore_ascii_case("content-type"));
                result.headers.push(("Content-Type".into(), "text/markdown".into()));
            } else if let Some(value) = visible {
                result.body = value.to_string().into_bytes();
            }
        }
        let tag = format!("\"{}\"", content_validator(&result.body));
        if condition.is_some_and(|s| {
            s.split(',')
                .any(|v| v.trim() == "*" || v.trim().trim_start_matches("W/") == tag)
        }) {
            return HttpResponse::new(304).header("ETag", &tag);
        }
        result.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("etag"));
        if let Some(base) = self.advertised_root() {
            result.headers.push(("Link".into(), format!("<{base}>; rel=\"service\"")));
        }
        result.header("ETag", &tag)
    }

    fn installed_types(&self) -> Vec<p::TypeDecl> {
        if self.empty_inventory { return Vec::new() }
        if self.rc51 || self.standard_packages {
            crate::standard::types(&self.scope)
        } else { self.scope.types() }
    }

    fn installed_ops(&self) -> Vec<p::OperationDecl> {
        if self.empty_inventory { return Vec::new() }
        let mut ops = if self.rc6 { crate::standard::installed(&self.scope) } else if self.rc51 {
            crate::rc51::operations(&self.scope)
        } else if self.standard_packages {
            crate::standard::legacy_ops(&self.scope)
        } else {
            crate::reflect::operations(&self.scope)
        };
        if self.operations.is_some() { ops.extend(operation::declarations()); }
        ops
    }

    fn installed_catalog(&self)->crate::reflect::Catalog {
        let catalog=crate::reflect::Catalog::from_ops(&self.installed_ops(), &self.installed_types());
        if self.rc7 { catalog.into_set1().presented() }
        else if self.rc6 { catalog.into_set1() } else { catalog }
    }

    fn profile_caps(&self) -> serde_json::Value {
        let mut value = Self::capabilities_rep(&self.scope);
        if self.rc51 {
            value["body"].as_object_mut().unwrap().remove("core");
            value["body"]["scope"].as_object_mut().unwrap().remove("bodyFormSpill");
            value["body"]["basis"] =
                serde_json::json!({"show":{},"call":{},"list":{"maxLimit":1000},"types":{},"operations":{}});
            value["authority"] = if self.rc6 {crate::standard::core()} else {crate::rc51::authority()};
            value["storageClass"] = "intrinsic".into();
            stamp_intrinsic(&mut value);
        }
        value
    }

    fn intrinsics(&self) -> Vec<serde_json::Value> {
        let mut rows = self.installed_catalog().into_values();
        rows.push(self.profile_caps());
        rows
    }

    fn collection(&self, operations: bool) -> Vec<serde_json::Value> {
        let mut rows = self.installed_catalog().into_values();
        rows.retain(|m| matches!(m["type"].as_str(), Some("operation" | "package/Operation" | "Operation")) == operations);
        rows.sort_by(|a,b| a["id"]["id"].as_str().cmp(&b["id"]["id"].as_str()));
        rows.dedup_by(|a,b| a["id"]["id"] == b["id"]["id"]);
        rows
    }

    async fn installed_read(&self, req: &HttpRequest) -> HttpResponse {
        let list = req.raw_path == "/-/list";
        for name in req.query.keys() {
            if !list || !matches!(name.as_str(), "after" | "limit") {
                return bad_param(name, "unsupported selection");
            }
        }
        let limit = match req.query.get("limit") {
            None => 1000,
            Some(s)
                if s.bytes().all(|b| b.is_ascii_digit()) && !s.is_empty() && s.bytes().any(|b| b != b'0') =>
            {
                s.parse::<usize>().unwrap_or(1000).min(1000)
            }
            _ => return bad_param("limit", "expected a positive integer"),
        };
        let mut items = if list { self.intrinsics() }
            else { self.collection(req.raw_path == "/-/operations") };
        if list {
            let mut page = p::Page::default();
            let mut seen = std::collections::HashSet::new();
            loop {
                let res = match self.scope.list(&p::Filter::default(), None, page).await {
                    Ok(r) if !r.not_implemented => r,
                    Ok(_) => return not_offered("list unavailable"),
                    Err(e) => return problem_response(&e),
                };
                let base = self.scope_base(req);
                items.extend(
                    res.value
                        .unwrap_or_default()
                        .iter()
                        .filter(|r| !r.id.id.0.starts_with("sys/"))
                        .map(|r| wire_value(r, &base)),
                );
                let Some(cursor) = res.protocol.cursor else {
                    break;
                };
                if !seen.insert(cursor.0.clone()) {
                    return problem_response(&p::BdpError::Backend("list cursor cycle".into()));
                }
                page = p::Page {
                    after: Some(cursor),
                    ..Default::default()
                };
            }
            items.sort_by(|a,b| a["id"]["id"].as_str().cmp(&b["id"]["id"].as_str()));
            items.dedup_by(|a,b| a["id"]["id"] == b["id"]["id"]);
        }
        if let Some(after) = req.query.get("after") {
            items.retain(|m| m["id"]["id"].as_str().unwrap() > after.as_str());
        }
        if list {
            items.truncate(limit)
        }
        let mut resp = if accepts(req, "application/json") {
            HttpResponse::json(200, serde_json::to_vec(&items).unwrap())
        } else if accepts(req, "application/jsonl") {
            let mut r = HttpResponse::new(200).header("Content-Type", "application/jsonl");
            for m in items {
                serde_json::to_writer(&mut r.body, &m).unwrap();
                r.body.push(b'\n');
            }
            r
        } else {
            return not_acceptable();
        };
        resp.headers.push(("Vary".into(), "Accept".into()));
        resp
    }
}
