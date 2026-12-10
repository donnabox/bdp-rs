//! The SERVER: wraps any `impl BdpScope` and exposes its primitives over the v0.2.3 HTTP binding
//! (core.lumen Appendix D).
//!
//! Generic over `S: BdpScope` (not `dyn`): the trait's `async fn`s are not dyn-safe without boxing.
//!
//! WHAT IS ON THE WIRE, and what is deliberately not. The routes here are EXACTLY the spec's
//! primitive set — get, list, create, put, patch, delete, revisions, pull/push, export, import,
//! call, cancel. Two methods the `BdpScope` trait carries are NOT routed:
//!   * `resolve` (batch get) and `apply` (atomic write-set) are trait conveniences, not 0.2.3
//!     primitives — `batch` is on the deferred list, and inventing a wire route for a deferred
//!     feature would be inventing protocol. They stay Direct-transport only.
//! `RemoteScope` correspondingly does not advertise them, so a caller is told rather than surprised:
//! an un-offered primitive is refused, not half-served.
//!
//! VERIFIED AGAINST rc1, 2026-11-24 (`bdp-core-0.2.3-rc1` = `33dc2f2e`, read by sha because the
//! shared clone's `main` had slid back to `1be4512e`). core.lumen §3.3 indexes THIRTEEN primitives —
//! get, list, pull, create, put, patch, delete, revisions, call, cancel, push, export, import — and
//! neither `resolve` nor `apply` is among them. The same passage says why in one line: "the stdlib
//! packs (apply = batch, eval = query) advertise under their own packages, not core." So `apply` IS
//! the deferred `batch`, under another name, and `resolve` has no index entry at all. The paragraph
//! above was right, and it is now right on the record rather than on recollection.
//!
//! EXPORT IS ROUTED AS OF THIS COMMIT, and it closed a real defect rather than only a gap.
//! `do_capabilities` advertises the wrapped scope's REAL set, which for inmem and postgres includes
//! `export` — while this route answered 501. A discovery document promising a primitive the binding
//! refuses is an advertised⟹implemented violation, and the conformance suite could not see it: its
//! only protocol client is `RemoteScope`, which filtered `export` out on its OWN side, so the
//! server's over-promise and the client's under-advertisement cancelled to a green probe. Two
//! correct halves, one wrong whole.
//!
//! BOTH ARE ROUTED NOW, and this paragraph used to end "`import` is still 501 here, and now
//! INCONSISTENTLY so for the same reason". That is no longer true: `Route::Import` dispatches to
//! `do_import`, and an un-offered primitive answers 405 `capability-not-supported` through
//! `not_offered`. **No route in this binding emits 501 any more** — the last one was
//! `/bdp/openapi`, which now answers 404 `resource-not-found` (adjudicated 2026-11-27:
//! `capability-not-supported` is capability-scoped and a reserved static-artifact path is not a
//! capability). 501 occurs nowhere in core.lumen.
//!
//! The inbound tolerance is the one place 501 survives, deliberately: the client still ACCEPTS a
//! peer's 501-as-unoffered for interop with an older version of this binding. Lenient inbound,
//! strict outbound.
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
    WireChangeEvent, WireCreateBody, WireProblem, WireRep, WireResourceId, WireRev,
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
            let io = hyper_util::rt::TokioIo::new(stream);
            let svc = hyper::service::service_fn(|req: hyper::Request<hyper::body::Incoming>| async {
                Ok::<_, std::convert::Infallible>(self.serve_one(req).await)
            });
            // Errors here are transport-level (a client that hung up, a malformed request line).
            // The old loop dropped those connections silently; so does this.
            let _ = hyper::server::conn::http1::Builder::new().serve_connection(io, svc).await;
        }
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
        let query = req.uri().query().map(crate::http::parse_query).unwrap_or_default();
        let headers: Vec<(String, String)> = req
            .headers()
            .iter()
            .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or_default().to_string()))
            .collect();
        let body = req.into_body().collect().await.map(|b| b.to_bytes().to_vec()).unwrap_or_default();

        let resp = self
            .handle(HttpRequest {
                method,
                path: crate::http::pct_decode(&raw_path),
                raw_path,
                query,
                headers,
                body,
            })
            .await;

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
            Route::Revisions(id) => self.do_revisions(&req, &id).await,

            // ---- scope-level ----
            Route::Create => self.do_create(&req).await,
            Route::List => self.do_list(&req).await,
            Route::Export => self.do_export(&req).await,
            Route::Import => self.do_import(&req).await,

            // ---- the changefeed channel ----
            Route::ChangefeedDescriptor => self.do_changefeed_descriptor(),
            Route::Pull(channel) => self.do_pull(&req, &channel).await,
            Route::Push => not_offered("push is not offered by this binding"),

            // ---- operations ----
            Route::Call(op) => self.do_call(&req, &op).await,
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
    ///   * POST-dispatch, the `Reply` envelope `{outcome, cause, callId}` with the outcome
    ///     INTERNALLY TAGGED by `kind`, at the status core aligns to it: `success` 200, `failure`
    ///     409, `fault` the Problem's own status.
    ///
    /// WHAT THIS BINDING DOES NOT DO, each filed `bdpbridge` rather than guessed:
    ///   * 201 for an operation that `creates` — the binding cannot see the Operation's
    ///     declaration, so success is always 200 (gastownhall/bdp#679).
    ///   * async (`?mode=async` → 202 + `AsyncResult`) — no scope here offers it, and a scope that
    ///     returns `CallValue::Async` anyway gets a 503 rather than an invented 202 body.
    ///   * idempotency replay — `idempotencyKey` is required and passed to the scope inside the
    ///     `Request`; collapsing a retry onto its first effect is not done here (gastownhall/bdp#681).
    ///   * `canceled` has no aligned status in core for a SYNC reply; it is answered 200
    ///     (gastownhall/bdp#680).
    ///   * `transaction` is never emitted, and `callId`/`cause` are minted here, because the
    ///     trait's `Outcome` has no room for a scope's correlation members (gastownhall/bdp#682).
    async fn do_call(&self, req: &HttpRequest, op: &str) -> HttpResponse {
        let advertised = self.scope.capabilities().into_iter().find_map(|c| match c {
            p::PrimitiveCapabilities::Call(cc) => Some(cc),
            _ => None,
        });
        // `/sys/packages/stdlib/reflect` (gastownhall/bdp#653) is the BINDING's operation, answered for every scope it serves —
        // so `call` is advertised even over a scope that offers none of its own (see
        // `do_capabilities`), and reflect is the one op path such a scope answers
        // (liberties on gastownhall/bdp#687, `crate::reflect`).
        let is_reflect = op.trim_matches('/') == crate::reflect::REFLECT_OP;
        // `/sys/packages/stdlib/query` is the binding's OTHER operation (gastownhall/bdp#806),
        // answered for every scope it serves exactly as `reflect` is — so `call` stays always
        // advertised and a query is never a scope-resolved op that could 404/405.
        let is_query = op.trim_matches('/') == crate::reflect::QUERY_OP;
        // The stdlib batch family (gastownhall/bdp#810), answered by the binding like `query`:
        // `count` (query minus the channel), `showResources` (batch read), `deleteResources` (batch delete).
        let is_count = op.trim_matches('/') == crate::reflect::COUNT_OP;
        let is_show_resources = op.trim_matches('/') == crate::reflect::SHOW_RESOURCES_OP;
        let is_delete_resources = op.trim_matches('/') == crate::reflect::DELETE_RESOURCES_OP;
        let call_caps = match advertised {
            Some(cc) => cc,
            // `call` is ALWAYS advertised by this binding — it answers `/sys/packages/stdlib/reflect` for every
            // scope it serves (see `do_capabilities`), so it is never un-offered and 405
            // `capability-not-supported` would contradict the catalogue. Over a scope with no
            // `call` of its own, reflect is the one op that resolves; any other op falls through
            // to `scope_call` and faults there as an unresolvable operation (404), not 405.
            None => p::CallCaps { async_supported: false },
        };

        // ---- the Request, checked against core.lumen#Request's REQUIRED members ----
        let body: serde_json::Value = match serde_json::from_slice(&req.body) {
            Ok(v) => v,
            Err(e) => return malformed(&format!("call body is not JSON: {e}")),
        };
        let Some(obj) = body.as_object() else {
            return malformed("call body must be a `Request` object");
        };
        if !obj.get("arguments").is_some_and(|a| a.is_array()) {
            return malformed("`Request.arguments` is required and must be an array");
        }
        if !obj.get("idempotencyKey").is_some_and(|k| k.is_string()) {
            return malformed("`Request.idempotencyKey` is required and must be a string");
        }
        let wants_async = req.query.get("mode").map(String::as_str) == Some("async")
            || obj.get("async").and_then(serde_json::Value::as_bool) == Some(true);
        if let Some(mode) = req.query.get("mode") {
            if mode != "sync" && mode != "async" {
                return problem_response(&p::BdpError::InvalidParameter {
                    param: "mode".into(),
                    detail: format!("`mode` is `sync` or `async`, not `{mode}`"),
                });
            }
        }
        if wants_async && !call_caps.async_supported {
            return problem_response(&p::BdpError::InvalidParameter {
                param: "mode".into(),
                detail: "this scope advertises `call.async: false`; it is sync-only".into(),
            });
        }
        let caused_by = obj.get("causedBy").and_then(serde_json::Value::as_str).map(str::to_string);

        let outcome = if is_reflect {
            // Reflect's signature is `async: "no"`, whatever the scope offers for its own ops.
            if wants_async {
                return problem_response(&p::BdpError::InvalidParameter {
                    param: "mode".into(),
                    detail: format!("`{}` is sync-only (`async: \"no\"`)", crate::reflect::REFLECT_OP),
                });
            }
            match crate::reflect::answer(&self.scope.operations(), &req.body) {
                Ok(o) => o,
                Err(e) => return problem_response(&e),
            }
        } else if is_query {
            // `query`, like `reflect`, is sync-only; the generic `wants_async` check above has
            // already refused an async request over a scope that advertises no `call.async`.
            match self.run_query(&req.body).await {
                Ok(o) => o,
                Err(resp) => return resp,
            }
        } else if is_count {
            match self.run_count(&req.body).await {
                Ok(o) => o,
                Err(resp) => return resp,
            }
        } else if is_show_resources {
            match self.run_show_resources(&req.body).await {
                Ok(o) => o,
                Err(resp) => return resp,
            }
        } else if is_delete_resources {
            match self.run_delete_resources(&req.body).await {
                Ok(o) => o,
                Err(resp) => return resp,
            }
        } else {
            match self.scope_call(op, &req.body).await {
                Ok(o) => o,
                Err(resp) => return resp,
            }
        };
        self.reply(outcome, caused_by)
    }

    /// The scope's own `call`, pre-dispatch failures already shaped as the bare Problem response.
    async fn scope_call(
        &self,
        op: &str,
        body: &[u8],
    ) -> Result<p::Outcome<p::CallValue, p::Refusal>, HttpResponse> {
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
                Some(o) => o,
                None => {
                    return Err(problem_response(&p::BdpError::Backend(
                        "the scope settled `call` with no outcome".into(),
                    )))
                }
            },
        })
    }

    /// The leaf grammar the query family (`query`, `count`) accepts, bound by what `list`
    /// advertises (Lydia's rule): a `cond` of a kind the scope does not list under
    /// `ListCaps.conditions` is refused, because the query grammar's leaves ARE `list`'s.
    fn query_allowed_kinds(&self) -> Vec<&'static str> {
        let advertised: Vec<p::ConditionKind> = self
            .scope
            .capabilities()
            .into_iter()
            .find_map(|c| match c {
                p::PrimitiveCapabilities::List(l) => Some(l.conditions),
                _ => None,
            })
            .unwrap_or_default();
        crate::query::allowed_condition_kinds(&advertised)
    }

    /// Drain every current resource as its serialized `rep<any>` JSON — the stand-in's
    /// `everything()`. The whole state is read through `list` (no filter), following the store's own
    /// cursor to the head, because the query family evaluates richer-than-`list` expressions here
    /// rather than on the wire. Shared by `query` and `count`. `Err` is the pre-dispatch response.
    async fn drain_all_rows(&self) -> Result<Vec<serde_json::Value>, HttpResponse> {
        let mut rows: Vec<serde_json::Value> = Vec::new();
        let mut page = p::Page::default();
        loop {
            let res = match self.scope.list(&p::Filter::default(), None, page.clone()).await {
                Ok(r) if r.not_implemented => {
                    return Err(not_offered(
                        "list is not implemented by this scope, so the query family cannot read the state",
                    ))
                }
                Ok(r) => r,
                Err(e) => return Err(problem_response(&e)),
            };
            for rep in res.value.unwrap_or_default().iter() {
                let wire = WireRep::from_trait(rep);
                rows.push(serde_json::to_value(&wire).unwrap_or(serde_json::Value::Null));
            }
            // Follow the store's own cursor until the head is reached. The cap is a guard against a
            // backend that never signals the end, not an expected limit.
            match res.protocol.cursor {
                Some(c) if res.protocol.head != Some(true) => {
                    page = p::Page { after: Some(c), ..Default::default() };
                }
                _ => break,
            }
            if rows.len() > 1_000_000 {
                return Err(problem_response(&p::BdpError::Backend(
                    "the query family drained over a million rows without reaching the end of the list".into(),
                )));
            }
        }
        Ok(rows)
    }

    /// stdlib `count` (gastownhall/bdp#810), the query family's cheapest member — `query` minus the
    /// channel. Drain the state, keep the rows that match the optional `where` (none ⇒ every row),
    /// and answer the COUNT as a bare integer (the stand-in's `len(rows)`). `groupBy` is refused in
    /// [`crate::query::parse_count_args`]; this build answers an ungrouped total only.
    async fn run_count(
        &self,
        body: &[u8],
    ) -> Result<p::Outcome<p::CallValue, p::Refusal>, HttpResponse> {
        let where_expr = match crate::query::parse_count_args(body) {
            Ok(w) => w,
            Err(e) => return Err(query_fault(e)),
        };
        let allowed = self.query_allowed_kinds();
        let rows = self.drain_all_rows().await?;
        let total = match where_expr {
            None => rows.len(),
            Some(expr) => {
                let mut n = 0usize;
                for r in &rows {
                    match crate::query::matches(&expr, r, &allowed) {
                        Ok(true) => n += 1,
                        Ok(false) => {}
                        Err(e) => return Err(query_fault(e)),
                    }
                }
                n
            }
        };
        let value = serde_json::json!(total);
        Ok(p::Outcome::Ok(p::CallValue::Reply(p::Reply(p::RawJson(bytes::Bytes::from(
            serde_json::to_vec(&value).unwrap(),
        ))))))
    }

    /// stdlib `query` (gastownhall/bdp#806), ported from `playtest/rc4/queryproxy.py`: evaluate a
    /// `QueryExpr` over the scope's CURRENT STATE and settle `{ initial, channel? }`.
    ///
    /// THE WHOLE STATE IS DRAINED through `list` (no filter) and the expression is evaluated here,
    /// because `query`'s grammar (`all`/`any`/`not`/`cond`) is richer than `list`'s flat-AND
    /// `Filter` and has no wire route of its own — the stand-in reads the store the same way. The
    /// survivors are ordered (by the call's `sort`, else by `body.priority` then `id.id`), the first
    /// `limit` become `initial`, and any remainder is seeded into a `source` channel the caller
    /// walks with `pull`. A scope with no channel substrate (`seed_query_channel` → `None`) simply
    /// caps the answer at the page and offers no channel.
    ///
    /// `Ok` always settles `success`; `Err` is the pre-dispatch bare-Problem response.
    async fn run_query(
        &self,
        body: &[u8],
    ) -> Result<p::Outcome<p::CallValue, p::Refusal>, HttpResponse> {
        let args = match crate::query::parse_args(body) {
            Ok(a) => a,
            Err(e) => return Err(query_fault(e)),
        };

        // The leaf grammar is bound by what `list` advertises (Lydia's rule). Drain every current
        // resource as its serialized `rep<any>` — the stand-in's `everything()`.
        let allowed = self.query_allowed_kinds();
        let rows = self.drain_all_rows().await?;

        // Evaluate, then order.
        let mut kept: Vec<serde_json::Value> = Vec::new();
        for r in rows {
            match crate::query::matches(&args.where_expr, &r, &allowed) {
                Ok(true) => kept.push(r),
                Ok(false) => {}
                Err(e) => return Err(query_fault(e)),
            }
        }
        if args.sort.is_empty() {
            crate::query::order(&mut kept, &crate::query::default_sort());
        } else {
            crate::query::order(&mut kept, &args.sort);
        }

        // The first `limit` are the reply's `initial`; the rest seed a channel, if the scope can.
        let rest: Vec<serde_json::Value> =
            if kept.len() > args.limit { kept.split_off(args.limit) } else { Vec::new() };
        let initial = kept;

        let mut value = serde_json::json!({ "initial": initial });
        if !rest.is_empty() {
            let raw: Vec<p::RawJson> = rest
                .iter()
                .map(|v| p::RawJson(bytes::Bytes::from(serde_json::to_vec(v).unwrap_or_default())))
                .collect();
            if let Some(cid) = self.scope.seed_query_channel(raw) {
                value["channel"] = serde_json::json!({ "id": cid });
            }
            // A scope with no channel substrate offers no channel; `initial` is then the whole page
            // the caller asked for, and the tail is simply not paged (the stand-in always seeds, but
            // a `None` here is the honest answer for a backend that cannot).
        }

        Ok(p::Outcome::Ok(p::CallValue::Reply(p::Reply(p::RawJson(bytes::Bytes::from(
            serde_json::to_vec(&value).unwrap(),
        ))))))
    }

    /// stdlib `showResources` (gastownhall/bdp#810) — `getMany` renamed with Core's get→show. `show` each
    /// `ref` through this binding's OWN `do_get`, so a batch read is exactly N single reads and can
    /// never drift from `show`'s semantics. Partition into `found` (`{ref, resource}`) and `missing`
    /// (`{ref}`, plus `retired: true` on a 410). Dups by id are shown once, as the stand-in dedups.
    async fn run_show_resources(
        &self,
        body: &[u8],
    ) -> Result<p::Outcome<p::CallValue, p::Refusal>, HttpResponse> {
        let args = call_args_map(body);
        let refs = args.get("resources").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let mut found: Vec<serde_json::Value> = Vec::new();
        let mut missing: Vec<serde_json::Value> = Vec::new();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        for r in &refs {
            let Some(id) = ref_id_str(r) else {
                return Err(bad_param("resources", "a ref is a resource id string or a ResourceRef with a string `id`"));
            };
            if !seen.insert(id.clone()) {
                continue;
            }
            let sub = item_request("GET", std::collections::HashMap::new());
            let resp = self.do_get(&sub, &id).await;
            match resp.status {
                200 => {
                    let doc = serde_json::from_slice(&resp.body).unwrap_or(serde_json::Value::Null);
                    found.push(serde_json::json!({ "ref": r, "resource": doc }));
                }
                404 => missing.push(serde_json::json!({ "ref": r })),
                410 => missing.push(serde_json::json!({ "ref": r, "retired": true })),
                // `get` is mandatory, so a 200/404/410 is the whole expected space; anything else
                // (a backend fault) is surfaced as the bare problem it already is.
                _ => return Err(resp),
            }
        }
        let value = serde_json::json!({ "found": found, "missing": missing });
        Ok(p::Outcome::Ok(p::CallValue::Reply(p::Reply(p::RawJson(bytes::Bytes::from(
            serde_json::to_vec(&value).unwrap(),
        ))))))
    }

    /// stdlib `deleteResources` (gastownhall/bdp#810) — `delete` each `ref` through this binding's OWN
    /// `do_delete`, passing `cascade`/`dryRun` on the per-item request exactly as the single delete
    /// reads them, so a batch delete is N single deletes. Answers a per-ref status ARRAY (the
    /// stand-in's list): `deleted` / `would-delete` (dryRun) with the tombstone `rev` when the scope
    /// mints one, `not-found` (404), `skipped` (410, already retired), or `blocked` (any other
    /// refusal) with the refusal `code` as `reason`. Refs are NOT deduped, matching the stand-in.
    async fn run_delete_resources(
        &self,
        body: &[u8],
    ) -> Result<p::Outcome<p::CallValue, p::Refusal>, HttpResponse> {
        let args = call_args_map(body);
        let refs = args.get("resources").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let cascade = args.get("cascade").and_then(|v| v.as_bool()).unwrap_or(false);
        let dry_run = args.get("dryRun").and_then(|v| v.as_bool()).unwrap_or(false);
        let mut q = std::collections::HashMap::new();
        if cascade {
            q.insert("cascade".to_string(), "true".to_string());
        }
        if dry_run {
            q.insert("dryRun".to_string(), "true".to_string());
        }

        let mut out: Vec<serde_json::Value> = Vec::new();
        for r in &refs {
            let Some(id) = ref_id_str(r) else {
                return Err(bad_param("resources", "a ref is a resource id string or a ResourceRef with a string `id`"));
            };
            let sub = item_request("DELETE", q.clone());
            let resp = self.do_delete(&sub, &id).await;
            let entry = match resp.status {
                404 => serde_json::json!({ "ref": r, "status": "not-found" }),
                410 => serde_json::json!({ "ref": r, "status": "skipped" }),
                s if s >= 300 => {
                    let doc: serde_json::Value =
                        serde_json::from_slice(&resp.body).unwrap_or(serde_json::Value::Null);
                    let reason = doc
                        .get("code")
                        .and_then(|c| c.as_str())
                        .map(str::to_string)
                        .unwrap_or_else(|| s.to_string());
                    serde_json::json!({ "ref": r, "status": "blocked", "reason": reason })
                }
                _ => {
                    let doc: serde_json::Value =
                        serde_json::from_slice(&resp.body).unwrap_or(serde_json::Value::Null);
                    let mut o = serde_json::json!({
                        "ref": r,
                        "status": if dry_run { "would-delete" } else { "deleted" },
                    });
                    // The tombstone rev rides the answer when the scope mints one; an unversioned
                    // scope's empty rev is omitted, as the stand-in omits a falsy `rev`.
                    if let Some(rev) =
                        doc.get("rev").and_then(|v| v.as_str()).filter(|s| !s.is_empty())
                    {
                        o["rev"] = serde_json::json!(rev);
                    }
                    o
                }
            };
            out.push(entry);
        }
        let value = serde_json::Value::Array(out);
        Ok(p::Outcome::Ok(p::CallValue::Reply(p::Reply(p::RawJson(bytes::Bytes::from(
            serde_json::to_vec(&value).unwrap(),
        ))))))
    }

    /// The `Reply` envelope for a settled outcome, at the status core aligns to it.
    fn reply(&self, outcome: p::Outcome<p::CallValue, p::Refusal>, caused_by: Option<String>) -> HttpResponse {

        let raw = |r: &p::RawJson| -> serde_json::Value {
            serde_json::from_slice(&r.0).unwrap_or(serde_json::Value::Null)
        };
        let (status, wire_outcome) = match outcome {
            p::Outcome::Ok(p::CallValue::Reply(p::Reply(v))) => {
                (200, serde_json::json!({ "kind": "success", "value": raw(&v) }))
            }
            p::Outcome::Ok(p::CallValue::Async(_)) => {
                return problem_response(&p::BdpError::Backend(
                    "the scope settled a sync call as async; this binding does not serve async".into(),
                ))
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
        let call_id = mint_call_id();
        // `cause` is REQUIRED on a Reply: the caller's `causedBy` when it sent one (the call runs
        // under that cause), else this call initiates a chain and its own id is the cause. The
        // minted value is unspecified in core; gastownhall/bdp#680.
        let cause = caused_by.unwrap_or_else(|| call_id.clone());
        let reply = serde_json::json!({ "outcome": wire_outcome, "cause": cause, "callId": call_id });
        HttpResponse::json(status, serde_json::to_vec(&reply).unwrap())
    }

    // ---- discovery (D.2) --------------------------------------------------------

    /// `GET /` — a thin signpost. The fixed PATHS are load-bearing; the links mirror them as an
    /// optional convenience, and the body is authoritative over the `Link` header.
    fn do_descriptor(&self) -> HttpResponse {
        // `version` and a NAMED-FIELD `links` object (rc2 `ServiceDescriptor`/`ServiceLinks`). The
        // `{rel, href}` array this used to emit is the `Link` HEADER's shape, mirrored below --
        // the body carries typed fields. Ruled from a divergence report and
        // verified against the text here.
        let desc = WireServiceDescriptor {
            version: BDP_VERSION.to_string(),
            // No build provenance to report: this binding is not stamped with a spec commit. The
            // field exists so provenance need never be smuggled into `version`.
            revision: None,
            scope: None,
            base: self.public_base.clone(),
            links: crate::wire::WireServiceLinks {
                service_desc: Some("/bdp/openapi".into()),
                service_meta: Some("/sys/capabilities".into()),
                changes: Some("/sys/changes".into()),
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
            ("/bdp/openapi", REL_SERVICE_DESC, desc.links.service_desc.as_deref()),
            ("/sys/capabilities", REL_SERVICE_META, desc.links.service_meta.as_deref()),
            ("/sys/changes", REL_CHANGES, desc.links.changes.as_deref()),
        ]
        .iter()
        .filter_map(|(_, rel, href)| href.map(|h| format!("<{h}>; rel=\"{rel}\"")))
        .collect::<Vec<_>>()
        .join(", ");
        let body = serde_json::to_vec(&desc).unwrap();
        HttpResponse::json(200, body).header("link", &link)
    }

    /// `GET /sys/capabilities` — the scope's live capabilities, as a `get` on a bead would read
    /// them. Advertising the wrapped scope's REAL set is what makes advertised⟹implemented
    /// checkable, and what lets a `RemoteScope` proxy instead of guess.
    fn do_capabilities(&self) -> HttpResponse {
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
            self.scope.capabilities().into_iter().filter(binding_routes).collect();
        // `call` is ALWAYS offered: the binding itself answers `/sys/packages/stdlib/reflect` for every
        // scope (gastownhall/bdp#687). Over a scope with no `call` of its own, reflect is the only
        // op path that does not answer 405 — and it lists only itself, so the advertisement and
        // the catalogue agree.
        if !advertised.iter().any(|c| matches!(c, p::PrimitiveCapabilities::Call(_))) {
            advertised.push(p::PrimitiveCapabilities::Call(p::CallCaps { async_supported: false }));
        }
        let doc = crate::wire::WireCapabilitiesDoc {
            core: crate::wire::caps_to_wire(&advertised),
            scope: crate::wire::WireScopeCapabilities::from_trait(&self.scope.scope_capabilities()),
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
            body: doc,
        };
        HttpResponse::json(200, serde_json::to_vec(&rep).unwrap())
    }

    /// `GET /sys/changes` — a `get` of the changefeed's DESCRIPTOR, the `rep<Channel>` the spec
    /// places at that id ("the changefeed at `/sys/changes` (type `channel`)", core.lumen
    /// `Authority` FIXED CORE TYPE PATHS). gastownhall/bdp#649 moved the feed itself onto the fence
    /// (`/sys/changes/-/pull`), which leaves the bare path an ordinary `get`.
    ///
    /// The binding answers it, like `/sys/capabilities`: the stores hold no descriptor bead. It is
    /// served only when the scope offers the changefeed (`pull` or `changes` advertised); a scope
    /// without one has no channel there, so 404, the same answer `/sys/changes/-/pull` would give.
    ///
    /// READINGS (each recorded in the PR, none settled by the spec):
    /// * `memberName` is `sys/changes`, the channel's path in the scope's namespace; there is no
    ///   `packageAuthority` (the core authority has no URL this binding could cite). The envelope
    ///   omits `authority` for the same reason, as `/sys/capabilities` does.
    /// * `pullSchema` names core's `ChangeEvent` through the `JsonType` escape by URL (core.schema.json
    ///   pinned at the bdp commit this binding implements), because a structural `BeadSchema` for
    ///   ChangeEvent would be invented here and `Ref` is `ref<T>`, not a type citation.
    /// * `retention` is `forever`: no store here trims its feed (their `cursor-expired` is an
    ///   unknown cursor, not a floor). `cardinality` is `broadcast`: every reader sees every event.
    fn do_changefeed_descriptor(&self) -> HttpResponse {
        let offers_feed = self
            .scope
            .capabilities()
            .iter()
            .any(|c| matches!(c, p::PrimitiveCapabilities::Pull(_) | p::PrimitiveCapabilities::Changes(_)));
        if !offers_feed {
            return problem_response(&p::BdpError::NotFound(p::ResourceId::head(
                p::Scope::This,
                p::Id(p::CHANGEFEED_ID.into()),
            )));
        }
        HttpResponse::json(200, serde_json::to_vec(&changefeed_descriptor()).unwrap())
    }

    /// `GET /bdp/openapi` — the static contract. This binding does not ship the generated document
    /// (it is projected from core.lumen by the spec toolchain, not written here).
    ///
    /// **404 `resource-not-found`**, and the previous answer — 501 `capability-not-supported` —
    /// was mis-scoped on BOTH axes (adjudicated 2026-11-27, verified at source).
    ///
    /// The CODE is capability-scoped: core.lumen:1611 makes `capability-not-supported` the enforce
    /// side of the `/sys/capabilities` advertisement — "a request that needs an un-offered
    /// primitive is refused `capability-not-supported`… an optional feature is never
    /// half-present". It belongs to un-offered primitives and advertised optional features, i.e.
    /// the à-la-carte capability surface. `/bdp/openapi` is none of those: `/bdp/*` is reserved for
    /// the protocol and "holds static artifacts only", and the mandatory floor is `get`, the
    /// `GET /` ServiceDescriptor and a readable `/sys/capabilities` — this route is outside it. A
    /// fixed artifact path is not a capability, so the code never applied.
    ///
    /// The STATUS was absent from the spec entirely: 501 occurs nowhere in core.lumen, and D.8's
    /// rows are 200/201/202/400/404/405/409/410/412/413/414/415/422 plus the `4xx/5xx` catch-all.
    ///
    /// NOT 405 either, which was the tempting repair: 405 is method-shaped and `GET` is not
    /// disallowed here, so pairing it with `capability-not-supported` would have moved the
    /// mis-scoping from the status to the code rather than fixing it.
    ///
    /// The objection to 404 was that it makes "we do not serve this" indistinguishable from a
    /// typo'd path. It does not bite here: `/bdp/openapi` is a RESERVED CONSTANT path, so nobody
    /// arrives by mistyping, and the distinguishing information lives in the `detail` — where
    /// free-form explanation belongs — rather than in a mis-scoped status and code. Live discovery
    /// runs through the ServiceDescriptor and `/sys/capabilities` regardless.
    ///
    /// The detail string is kept verbatim from the 501 answer: everything it was trying to say
    /// survives, carried by the member built for saying it.
    ///
    /// Beyond this route: `capability-not-supported` being capability-SCOPED means any future
    /// advertised-but-unserved surface that is not a `/sys/capabilities` capability needs its own
    /// answer, not this code.
    fn do_openapi(&self) -> HttpResponse {
        problem(
            404,
            WireProblem::of(
                404,
                "resource-not-found",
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
        // `?select=` ON LIST WAS DROPPED ENTIRELY — not ignored downstream, DROPPED here: this
        // function never mentioned `select`, so nothing below it ever saw one. A client asking for a
        // projection got 200 and whole bodies, which govern-the-flag (core.lumen:1654, merged) names
        // outright: a scope "MUST NOT silently ignore the parameter and return an unqualified
        // success", and `ListCaps.selector: false` is advertised here.
        //
        // READ OFF THE ADVERTISEMENT, not hardcoded, so the guard follows the flag rather than
        // restating today's value of it: a scope that later advertises a list selector gets the
        // honouring path by changing its capabilities, not by remembering to delete this.
        //
        // THE ROUTE-ONLY WEAKNESS IS CLOSED, and this guard stays — the two are not duplicates.
        //
        // It used to say the refusal "is not portable across transports — a non-HTTP caller
        // reaching the trait directly still gets no refusal, and the grid cannot exercise this one
        // because the grid goes through the trait", and that the durable fix was a selector
        // parameter on the trait's `list`. The hold on that signature change was lifted on
        // 2026-11-30; `BdpScope::list` now takes one and refuses through
        // `reject_unsupported_selector(SelectorSite::List, ..)`, so the `direct` subjects are
        // covered and the grid can reach it.
        //
        // KEEPING BOTH IS NOT THE SHADOWED-GUARD DEFECT. The two read DIFFERENT INPUTS on
        // DIFFERENT PATHS: this one sees `?select=` on the request line, which no in-process
        // caller can produce, and the trait's sees the `Option<&Selector>` argument, which no HTTP
        // request can produce — because this binding has no selector PARSER, and passes `None`
        // down a few lines below. Breaking either leaves a reachable silent success, which is the
        // test a pair of guards has to pass before both are worth having.
        if req.query.contains_key("select") {
            let advertised = self.scope.capabilities().iter().any(|c| {
                matches!(c, p::PrimitiveCapabilities::List(l) if l.selector)
            });
            if !advertised {
                return bad_param(
                    "select",
                    "this scope advertises no selector on `list` (`ListCaps.selector` is false), \
                     so it refuses one rather than returning unprojected bodies as if `select` \
                     were absent — an advertised capability governs behaviour (core.lumen:1654)",
                );
            }
        }
        if let Err(resp) = self.snapshot_format(req) {
            return resp;
        }
        let mut page = match page_from_query(req) {
            Ok(pg) => pg,
            Err(resp) => return resp,
        };
        let limit = page.limit;
        // #806: the cursor carries its own selection, so a resume re-applies the page-1 `where`
        // without the caller resending it. Determine the EFFECTIVE where value and fix up
        // `page.after` to the store's inner cursor.
        //
        // On resume (`after` present) the wire cursor is a JSON envelope `{w, a}`: unwrap it, hand
        // the store back its inner position (`a`), and take the selection from `w`. A `where=` sent
        // alongside a cursor must MATCH the one the cursor carries — a resume cannot re-select
        // mid-walk — else 400.
        let where_value: serde_json::Value = if let Some(cur) = page.after.clone() {
            let (cur_where, inner) = match list_cursor_unwrap(&cur.0) {
                Some(x) => x,
                None => return bad_param("after", "not a valid list cursor"),
            };
            page.after = Some(p::Cursor(bytes::Bytes::from(inner)));
            if let Some(wq) = req.query.get("where") {
                let req_w: serde_json::Value = match serde_json::from_str(wq) {
                    Ok(v) => v,
                    Err(e) => return bad_param("where", &e.to_string()),
                };
                if req_w != cur_where {
                    return bad_param(
                        "where",
                        "a resuming request must not change the selection the cursor carries (#806)",
                    );
                }
            }
            cur_where
        } else {
            match req.query.get("where").map(|s| serde_json::from_str::<serde_json::Value>(s)).transpose() {
                Ok(v) => v.unwrap_or(serde_json::Value::Null),
                Err(e) => return bad_param("where", &e.to_string()),
            }
        };
        let filter = if where_value != serde_json::Value::Null {
            match crate::wire::filter_from_json(&where_value.to_string()) {
                Ok(f) => f,
                Err(e) => return bad_param("where", &e),
            }
        } else {
            p::Filter::default()
        };
        // `None`, NOT the request's `select`: nothing in this binding parses a selector off the
        // wire (every `"select"` site here refuses on PRESENCE alone, and so does the client), so
        // there is no value to forward. The day a scope advertises `ListCaps.selector` the wire
        // encoding has to be settled first — the same question the `changes` site leaves to the spec.
        match self.scope.list(&filter, None, page).await {
            Ok(res) if res.not_implemented => not_offered("list is not implemented by this scope"),
            Ok(mut res) => {
                // #806: re-wrap the store's inner cursor in the selection envelope, so the next
                // resume carries the same `where` back.
                if let Some(inner) = res.protocol.cursor.take() {
                    res.protocol.cursor =
                        Some(p::Cursor(bytes::Bytes::from(list_cursor_wrap(&where_value, &inner.0))));
                }
                // `WireRep`, NOT `WireResourceId` — and the same two lines `do_revisions` has run
                // all along. bdp#487 pins both reads' 200 to `ResourcePage`, so the two routes
                // emitting different element types was the divergence; now one shape, one mapper.
                let reps = res.value.unwrap_or_default();
                let items: Vec<WireRep> = reps.iter().map(WireRep::from_trait).collect();
                attach(page_response(items, limit, &res.protocol), &res.protocol)
            }
            Err(e) => problem_response(&e),
        }
    }

    /// `GET /{channel}/-/pull` (gastownhall/bdp#649). This binding's only channel is the
    /// changefeed; any other id is no pullable channel, and the store says which kind of absent:
    /// retired → its 410, anything else (nothing there, or a non-channel resource) → 404, per the
    /// 2026-11-26/27 channel rulings.
    async fn do_pull(&self, req: &HttpRequest, channel: &str) -> HttpResponse {
        if channel == p::CHANGEFEED_ID {
            return self.do_changes(req).await;
        }
        let rid = p::ResourceId::head(p::Scope::This, p::Id(channel.into()));
        // A SEEDED `source` CHANNEL (the ones stdlib `query` parks its tail in) is served through
        // `pull` and answered as `{ items, cursor? }` — the shape `playtest/rc4/queryproxy.py`'s
        // `pull` returns and `bd` resumes from. The store's `pull` override holds these channels; it
        // cedes an id it never seeded (and the well-known changefeed, handled above) back here with
        // `not_implemented`, where the absent/retired resolution below answers 404/410.
        let page = match page_from_query(req) {
            Ok(pg) => pg,
            Err(resp) => return resp,
        };
        match self.scope.pull(&rid, page, None, None).await {
            Ok(res) if !res.not_implemented => {
                let items = res.value.unwrap_or_default();
                let raw: Vec<&serde_json::value::RawValue> = match items
                    .iter()
                    .map(|r| serde_json::from_slice(&r.0))
                    .collect::<Result<_, _>>()
                {
                    Ok(v) => v,
                    Err(e) => {
                        return problem_response(&p::BdpError::Backend(format!(
                            "the channel served an item that is not one JSON representation: {e}"
                        )))
                    }
                };
                // `cursor` rides the BODY (not a header): the stand-in puts it there and `bd` reads
                // it there, and it is omitted at the end of the channel. base64url so a re-sent
                // `?after=` round-trips through `page_from_query`'s decoder.
                let cursor = if res.protocol.head == Some(true) {
                    None
                } else {
                    res.protocol.cursor.as_ref().map(|c| crate::http::b64url_encode(&c.0))
                };
                let mut doc = serde_json::json!({ "items": raw });
                if let Some(c) = cursor {
                    doc["cursor"] = serde_json::Value::String(c);
                }
                HttpResponse::json(200, serde_json::to_vec(&doc).unwrap())
            }
            Err(e) => problem_response(&e),
            // `not_implemented`: not a channel this scope seeded. Resolve absent-vs-retired the same
            // way the previous handler did — a retired id is 410, anything else 404.
            Ok(_) => match self.scope.get(&rid, None).await {
                Err(e @ p::BdpError::Erased { .. }) => problem_response(&e),
                _ => problem_response(&p::BdpError::NotFound(rid)),
            },
        }
    }

    /// `GET /sys/changes/-/pull` — the built-in changefeed, read as `pull` over a channel resource.
    ///
    /// `?select=` is REFUSED, and before this it was silently dropped: this handler passed `None`
    /// for the selector unconditionally, so a caller's projection never reached the scope and
    /// never produced an error either. That is the same defect as bdp-rs#5 one layer out — the
    /// store ignored a selector it was handed, and the binding ignored one it was never going to
    /// hand on. `export` and `revisions` already refuse here; this makes the three consistent.
    async fn do_changes(&self, req: &HttpRequest) -> HttpResponse {
        if req.query.contains_key("select") {
            // Class 1, advertised-false: `ChangesCaps.selector` exists and every backend here
            // advertises it `false`, so 400 `invalid-parameter` (ea2495c6 + ae703386). The defect
            // is that this is HARDCODED rather than read from that field — see the trait sites.
            // `changes` is also not one of core.lumen's 13 operationIds, and `ChangesCaps` mirrors
            // `PullCaps` field-for-field while no backend advertises `Pull`; that naming question
            // is for the spec and does not change the status.
            return bad_param(
                "select",
                "this changefeed does not support `select`; re-send without it",
            );
        }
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
        // SERVE THE ROUTE FROM THE PRIMITIVE IT NAMES, and fall back to the older trait spelling.
        //
        // This route is `Route::Pull` and the capability it advertises is `pull`, so `pull` is
        // asked first; `changes` is the spelling the STORES implement and remains the fallback.
        // Both produce the same bytes — `pull` hands back already-serialized `WireChangeEvent`s
        // and the `changes` arm serializes through the same type — so this is one shape served two
        // ways, not two encodings.
        //
        // WITHOUT THE `pull` ARM A `Server` OVER A `RemoteScope` SERVES NOTHING: the client's
        // `changes` retired to `not_implemented` when the capability name moved, so the outer
        // server asked a method that no longer answers. Found on the Mixed subjects,
        // which are the only ones that nest a server over a client — the test SHAPE was the
        // deciding property again, not the assertions.
        //
        // Only `not_implemented` falls through. An `Err` is an answer and is reported as one.
        let channel = p::ResourceId::head(p::Scope::This, p::Id(p::CHANGEFEED_ID.into()));
        match self.scope.pull(&channel, page.clone(), filter.as_ref(), None).await {
            Ok(res) if !res.not_implemented => {
                let items = res.value.unwrap_or_default();
                let raw: Vec<&serde_json::value::RawValue> = match items
                    .iter()
                    .map(|r| serde_json::from_slice(&r.0))
                    .collect::<Result<_, _>>()
                {
                    Ok(v) => v,
                    Err(e) => return problem_response(&p::BdpError::Backend(format!(
                        "the channel served an item that is not one JSON event: {e}"
                    ))),
                };
                return changefeed_page(raw, &res.protocol);
            }
            Err(e) => return problem_response(&e),
            Ok(_) => {}
        }
        match self.scope.changes(page, filter.as_ref(), None).await {
            Ok(res) if res.not_implemented => not_offered("the changefeed is not implemented by this scope"),
            Ok(res) => {
                let evs = res.value.unwrap_or_default();
                let wire: Vec<WireChangeEvent> = evs.iter().map(WireChangeEvent::from_trait).collect();
                changefeed_page(wire, &res.protocol)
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
                        "invalid-parameter",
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
        let strategy = match crate::wire::import_strategy_from_query(&req.query) {
            Ok(st) => st,
            Err(e) => return bad_param("strategy", &e),
        };
        let records = match crate::wire::export_from_jsonl(&req.body) {
            Ok(r) => r,
            Err(e) => return malformed(&format!("bad import stream: {e}")),
        };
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
    /// `select` is refused for the same reason as on `export`: `RevisionsCaps` is empty, so no
    /// scope advertises a selector. The code is `invalid-parameter` (400) — the caller omits
    /// `select` and no smaller request succeeds (ea2495c6 + ae703386; core.lumen:1457). `revisions`
    /// declares `[400,404]` and never 422, so the 422 this answered was undeclared for the operation.
    ///
    /// THIS IS IN-VOCABULARY, NOT OUT OF IT, AND THE SPEC SAYS SO IN TWO PLACES THAT DISAGREE.
    /// `fn revisions` DECLARES `select?: selector` in its signature (core.lumen:1223, "Projection
    /// per revision"), so the parameter is squarely part of the operation — while `RevisionsCaps {}`
    /// is empty, so no field can advertise it. In-vocabulary and unadvertisable is a THIRD class,
    /// distinct from D.8's out-of-vocabulary guard case (`If-None-Match` on `patch`, where no field
    /// exists AND the input is not a parameter of the op). Which 400-adjacent code it takes is
    /// unruled; `invalid-parameter` is what this answers.
    ///
    /// AND the `openapi =` annotation one line above `fn revisions` lists only `after`/`limit`/
    /// `format` — it omits the `select` the signature declares. Two renderings of one operation,
    /// disagreeing. Carried to the spec owner. I had measured the annotation and called `select`
    /// absent; a peer measured the signature and called it declared. Both readings were right about
    /// their own artefact, which is why neither of us caught it alone.
    async fn do_revisions(&self, req: &HttpRequest, id: &str) -> HttpResponse {
        if req.query.contains_key("select") {
            // `RevisionsCaps` carries no selector field, so none is advertised: 400
            // `invalid-parameter` (ea2495c6 + ae703386, PR #460; core.lumen:1457). `revisions` declares
            // [400,404] and never 422, so the old code answered an undeclared status.
            return bad_param("select", "this scope does not advertise a selector on revisions");
        }
        if let Err(resp) = self.snapshot_format(req) {
            return resp;
        }
        let page = match page_from_query(req) {
            Ok(pg) => pg,
            Err(resp) => return resp,
        };
        let limit = page.limit;
        let target = resource_id_from(id, None);
        match self.scope.revisions(&target, None, page).await {
            Ok(res) if res.not_implemented => {
                not_offered("revisions is not implemented by this scope")
            }
            Ok(res) => {
                let reps = res.value.unwrap_or_default();
                let items: Vec<WireRep> = reps.iter().map(WireRep::from_trait).collect();
                attach(page_response(items, limit, &res.protocol), &res.protocol)
            }
            Err(e) => problem_response(&e),
        }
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
        if req.query.contains_key("select") {
            // #461 set export's selector refusal at 400 `invalid-parameter` in
            // `reject_unsupported_selector`; this binding still answered 422, so the two layers
            // disagreed on the same request. core.lumen:1457 is normative for it.
            return bad_param(
                "select",
                "this scope does not advertise a selector on export; re-send without `select`",
            );
        }
        let req_revisions = match req.query.get("revisions").map(|s| s.as_str()) {
            None => None,
            Some("true") => Some(true),
            Some("false") => Some(false),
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
        // `from` IS PULL-ONLY (gastownhall/bdp#470): export is a snapshot read and resumes by a cut
        // `Cursor` (`after`), not a fresh ordinal. Refused here with `invalid-parameter` — the
        // binding now frames export itself, so this guard moves up from the (no longer called with a
        // paging `from`) scope `export` to this route. `after`/`limit` are honoured below.
        if page.from.is_some() {
            return bad_param(
                "from",
                "`from` (an ordinal) is pull-only: `export` is a snapshot read and resumes from a \
                 cut `Cursor` with `after` (gastownhall/bdp#470)",
            );
        }
        // `format` IS A FLOOR CONTROL AND WAS BEING IGNORED, which rc2 names as non-conformant in
        // so many words (core.lumen#ReadRequest): "Silently ignoring a resume cursor or a transport
        // selector — returning the whole set from the start, or the default encoding, as if the
        // param were absent — is NON-CONFORMANT (the silent-failure class, like a dropped
        // `where`). A declared floor param is a promise to act on it."
        //
        // It rides as a HEADER, not a query param (generated OpenAPI: `format in=header` on export,
        // list, revisions and pull alike), which is easy to miss because every other control on
        // this route is on the request line.
        // EXPORT IS JSONL-NATIVE, and `page` is no longer one of its transports.
        //
        // main `f620400b` (RC3, CATR3): *"the success media type is `application/jsonl` — `export`
        // is jsonl-native, self-framed by `ExportBegin`/`ExportEnd`; `format` other than `jsonl`
        // (including `page`) faults `400`, since a backup is a stream, not a windowed `Page`."*
        // The return-unified resolution was amended with it: the WINDOWED reads return a `Page`,
        // and `export` is the one exception.
        //
        // This binding served `format=page` with 200 and `application/json` until that landed —
        // correctly, under the text it was written against, which said the media type FOLLOWS
        // `format`. The windowing code is gone rather than left unreachable: a transport nothing
        // may ask for is dead weight that reads like an available option.
        //
        // `jsonl` and an ABSENT `format` both serve the stream; everything else, `page` included,
        // is a value outside this read's vocabulary.
        let fmt = req.header("format").map(|v| v.trim().to_ascii_lowercase());
        match fmt.as_deref() {
            None | Some("jsonl") => {}
            Some("page") => {
                return bad_param(
                    "format",
                    "`page` is not a transport for `export` — a backup is a self-framed `jsonl` \
                     stream, not a windowed `Page` (RC3 CATR3). Use `format: jsonl` or omit it.",
                )
            }
            // `sse` is valid only on a `source`; export is a snapshot.
            Some("sse") => {
                return bad_param(
                    "format",
                    "`sse` is valid only on a live `source`; export is a jsonl backup stream",
                )
            }
            Some(other) => {
                return bad_param("format", &format!("unknown transport `{other}`; use `jsonl`"))
            }
        }

        // ---- THE SELECTION AND THE RESUME POSITION (ported from queryproxy.py `export`) ----
        //
        // An export's cursor carries its OWN selection (`where`, `revisions`), so a resume
        // (`?after=`) re-applies them without the caller resending them — and a resume that ALSO
        // sends a selection must send the cursor's own, else 400. The first part (`start == 0`) is
        // framed with a begin record; a later part is not. A CUT part carries no end record and a
        // `BDP-Cursor` response header; the LAST part carries the end record with the WHOLE total.
        let (where_value, revisions, start) = if let Some(cur) = &page.after {
            let token: serde_json::Value = match serde_json::from_slice(&cur.0) {
                Ok(v) => v,
                Err(_) => return bad_param("after", "that cursor is not one this service made"),
            };
            let cur_where = token.get("w").cloned().unwrap_or(serde_json::Value::Null);
            let cur_rev = token.get("rev").and_then(serde_json::Value::as_bool).unwrap_or(false);
            let at = token.get("at").and_then(serde_json::Value::as_u64).unwrap_or(0) as usize;
            // A repeated selection must be the cursor's own — a resume cannot re-select mid-walk.
            if let Some(s) = req.query.get("where") {
                let req_w: serde_json::Value = match serde_json::from_str(s) {
                    Ok(v) => v,
                    Err(e) => return bad_param("where", &e.to_string()),
                };
                if req_w != cur_where {
                    return bad_param(
                        "where",
                        "the selection differs from the one this cursor was made with",
                    );
                }
            }
            if req_revisions.is_some_and(|r| r != cur_rev) {
                return bad_param(
                    "revisions",
                    "the selection differs from the one this cursor was made with",
                );
            }
            (cur_where, cur_rev, at)
        } else {
            let w = match req.query.get("where") {
                Some(s) => match serde_json::from_str::<serde_json::Value>(s) {
                    Ok(v) => v,
                    Err(e) => return bad_param("where", &e.to_string()),
                },
                None => serde_json::Value::Null,
            };
            (w, req_revisions.unwrap_or(false), 0usize)
        };
        let partial = where_value != serde_json::Value::Null;
        let filter = if partial {
            match crate::wire::filter_from_json(&where_value.to_string()) {
                Ok(f) => f,
                Err(e) => return bad_param("where", &e),
            }
        } else {
            p::Filter::default()
        };

        // ---- DRAIN THE WHOLE SELECTION, then frame the requested part here ----
        //
        // `scope.export` with no page limit yields the matching set as a self-framed stream; the
        // binding re-frames it (begin at `start==0`, end only on the last part, a cursor header on a
        // cut) rather than trusting the store's framing, because the store knows nothing of this
        // op's paging. The records are sorted by `id.id` so the walk is stable.
        let drained = match self.scope.export(&filter, None, revisions, p::Page::default()).await {
            Ok(res) if res.not_implemented => return not_offered("export is not implemented by this scope"),
            Ok(res) => res.value.unwrap_or_default(),
            Err(e) => return problem_response(&e),
        };
        let mut rows: Vec<p::Resource> = drained
            .into_iter()
            .filter_map(|r| match r {
                p::ExportRecord::Record(res) => Some(res),
                _ => None,
            })
            .collect();
        rows.sort_by(|a, b| a.id.id.0.cmp(&b.id.id.0));
        let total = rows.len();

        let limit = page.limit.map(|l| l as usize);
        let end = match limit {
            Some(l) => (start + l).min(total),
            None => total,
        };
        let start = start.min(total);
        let last = end >= total;
        let part: Vec<p::Resource> = if start < end { rows[start..end].to_vec() } else { Vec::new() };

        // Build the stream: a begin ONLY on the first part, then the part's records, then an end
        // record ONLY on the last part (its count is the WHOLE total). A cut part sets the
        // `BDP-Cursor` header instead — base64url so a re-sent `?after=` round-trips.
        let mut records: Vec<p::ExportRecord> = Vec::new();
        if start == 0 {
            records.push(p::ExportRecord::Begin(p::ExportBegin {
                cursor: p::Cursor(bytes::Bytes::from_static(b"export")),
                partial,
            }));
        }
        records.extend(part.into_iter().map(p::ExportRecord::Record));
        if last {
            records.push(p::ExportRecord::End(p::ExportEnd { count: total as u64 }));
        }
        let body = crate::wire::export_to_jsonl(&records, &self.scope_base(req));
        let mut r = HttpResponse::new(200);
        r.headers.push(("content-type".into(), crate::wire::JSONL_MEDIA_TYPE.into()));
        r.body = body;
        if !last {
            let token = serde_json::json!({ "w": where_value, "rev": revisions, "at": end });
            let raw = serde_json::to_vec(&token).unwrap();
            r = r.header("BDP-Cursor", &crate::http::b64url_encode(&raw));
        }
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

    /// Read the `format` header for a SNAPSHOT read (`list`, `revisions`): `Ok(())` to proceed
    /// with a `Page` body, or the fault to return.
    ///
    /// `page` is also the answer for an ABSENT `format`, and that is rc2's rule rather than a
    /// default I chose: the return-unified resolution says every read "wire-returns a `Page` window
    /// `{ items, cursor, head? }` … so `list`/`query` return a Page, NOT a bare array."
    ///
    /// `jsonl` IS REFUSED AS AN INVALID PARAMETER VALUE, and that is now ruled rather than held.
    ///
    /// Ruled 2026-11-26: **`list`/`revisions` are page-only — jsonl is dropped.** That dissolves
    /// the three-way contradiction this comment used to record, rather than patching it. The old
    /// problem was that refusing a *declared* floor param had no honest grounding: jsonl's
    /// resume-cursor framing is unspecified for these two reads (`page` carries the cursor in-body,
    /// `sse` as the event id, and jsonl has no channel for it here), while
    /// `capability-not-supported` asserts an ADVERTISED absence and neither `ListCaps` nor
    /// `RevisionsCaps` has a transport field to advertise it with. Mandated, unframable, and
    /// undeclinable at once.
    ///
    /// Dropping jsonl from these reads' format set removes the first horn, and with it the other
    /// two: there is no longer a declared option being refused, so the refusal needs no caps field
    /// to ground it. `format: jsonl` is simply a value outside the vocabulary for a snapshot read
    /// — `invalid-parameter` (400), per D.8's "AN INVALID PARAMETER VALUE" row.
    ///
    /// THIS CHANGED THE STATUS, 405 → 400, and the precedent was one arm below all along: `sse` is
    /// a real protocol format that is wrong *for a snapshot*, and this binding has always answered
    /// `invalid-parameter` for it. jsonl now sits in exactly that position, so the two arms agree
    /// instead of one claiming a capability decline it cannot ground.
    ///
    /// `page` remains the answer for an ABSENT `format`, which is rc2's rule and not a default
    /// chosen here: every read wire-returns a `Page` window `{ items, cursor, head? }`.
    fn snapshot_format(&self, req: &HttpRequest) -> Result<(), HttpResponse> {
        match req.header("format").map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            None | Some("page") => Ok(()),
            Some("jsonl") => Err(bad_param(
                "format",
                "`jsonl` is not a format for this read — `list`/`revisions` are page-only \
                 (ruled 2026-11-26). `page` carries the resume cursor in the body and `sse` \
                 carries it as the event id; jsonl has no cursor channel here. Use `format: page`.",
            )),
            Some("sse") => Err(bad_param(
                "format",
                "`sse` is valid only on a live `source`; this is a snapshot (`page`)",
            )),
            Some(other) => Err(bad_param(
                "format",
                &format!("unknown transport `{other}`; this snapshot offers `page`"),
            )),
        }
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
        if let Some(body_id) = &body.id {
            if body_id.id != id {
                return malformed(&format!(
                    "body `id` names `{}` but the request targets `{id}`; the URL is authoritative \
                     and a body id cannot re-target a `put`",
                    body_id.id
                ));
            }
        }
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
        let target = resource_id_from(id, None);
        // `?dryRun=true` (#807) PREVIEWS the delete and commits nothing. An existence check still
        // runs first, so a missing target 404s and a retired one 410s exactly as the real delete
        // would — a preview of a delete that could not happen is misleading. The success body is the
        // delete's own shape minus any committed effect: an empty `cascaded` and the `dryRun` flag.
        if req.query.get("dryRun").map(|s| s.as_str()) == Some("true") {
            match self.scope.get(&target, None).await {
                Err(e) => return problem_response(&e),
                _ => {}
            }
            return HttpResponse::json(
                200,
                serde_json::to_vec(&serde_json::json!({"cascaded": [], "dryRun": true})).unwrap(),
            );
        }
        let guards = match guards_from(req, false) {
            Ok(g) => g,
            Err(resp) => return resp,
        };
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

/// The primitives THIS BINDING serves. The capabilities document is intersected with it, so the
/// advertisement and the routing table are one statement rather than two that can drift.
///
/// Deliberately a mirror of `client::remote_forwards`. They are two functions rather than one
/// because they answer different questions — what a server routes, what a client forwards — and a
/// single shared list would make the next asymmetry unrepresentable instead of merely absent.
///
/// BOTH `Changes` AND `Pull` are matched, and the pair is the point. A store-backed scope carries
/// the changefeed as trait `C::Changes`; a `RemoteScope`-backed scope carries it as `C::Pull`,
/// because it decoded the `pull` key off the wire. Both are the same routed feed, and
/// `caps_to_wire` maps either to the `pull` key, so dropping `Changes` here would strip a store's
/// changefeed out of its own advertisement and dropping `Pull` strips a proxied one — which is
/// exactly what broke the Mixed subjects (a `Server` over a `RemoteScope` over a `Server`).
///
/// The old comment claimed "`Pull` is not [here] (a declared channel's pull has no route)". The
/// first half became false with the `changes`→`pull` remap; the second half is still true and is
/// why the route is only ever the changefeed.
/// Collect a `Request`'s `arguments` into a name→value map. A later repeat of a name wins; the
/// batch ops take each argument at most once, so a repeat is a client error that reads harmlessly
/// as "the last value given". `bytes` that are not a JSON object yield an empty map.
fn call_args_map(body: &[u8]) -> std::collections::BTreeMap<String, serde_json::Value> {
    let v: serde_json::Value = serde_json::from_slice(body).unwrap_or(serde_json::Value::Null);
    let mut m = std::collections::BTreeMap::new();
    if let Some(args) = v.get("arguments").and_then(|a| a.as_array()) {
        for a in args {
            if let Some(name) = a.get("name").and_then(|n| n.as_str()) {
                m.insert(name.to_string(), a.get("value").cloned().unwrap_or(serde_json::Value::Null));
            }
        }
    }
    m
}

/// A batch `ref` is a `ResourceRef` object (its string `id`) or a bare id string; a `rev` on the
/// ref is ignored, as the stand-in's `ref_id` ignores it. Any other JSON shape has no id.
fn ref_id_str(r: &serde_json::Value) -> Option<String> {
    match r {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Object(o) => o.get("id").and_then(|v| v.as_str()).map(str::to_string),
        _ => None,
    }
}

/// A synthetic in-process request for re-dispatching a batch item through this binding's own
/// single-resource handler (`do_get`/`do_delete`). Those handlers read only the id (passed
/// separately) and `query`, so `raw_path`/`path`/`headers`/`body` are left empty.
fn item_request(method: &str, query: std::collections::HashMap<String, String>) -> HttpRequest {
    HttpRequest {
        method: method.to_string(),
        raw_path: String::new(),
        path: String::new(),
        query,
        headers: Vec::new(),
        body: Vec::new(),
    }
}

fn binding_routes(cap: &p::PrimitiveCapabilities) -> bool {
    use p::PrimitiveCapabilities as C;
    matches!(
        cap,
        C::Get(_)
            | C::List(_)
            | C::Changes(_)
            | C::Pull(_)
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

/// Build a `Page` body for a snapshot read.
///
/// `head` is false only when a limit was supplied and the items filled it — the conservative rule
/// export uses, for the same reason: telling a caller it holds the whole set when it holds a prefix
/// is the error they cannot detect later. `cursor` is `null` once `head`, per rc2's "null/absent
/// once `head`".
///
/// THE CURSOR COMES FROM THE SCOPE, never from this layer. Where the store supplied one in
/// `protocol.cursor` it is used; where it did not, a truncated page carries `null` rather than a
/// fabricated value that would resolve to nothing. That `list` supplies none is a real gap, and it
/// is now VISIBLE as a null cursor on a truncated page — before, there was no envelope to carry it,
/// so the absence could not be seen at all.
fn page_response<T: serde::Serialize>(
    items: Vec<T>,
    limit: Option<u32>,
    meta: &p::ProtocolMeta,
) -> HttpResponse {
    // THE SCOPE'S OWN `head` WINS where it supplied one, and the limit heuristic is only the
    // fallback. My first cut used the heuristic unconditionally and it was wrong on the LAST page
    // of a walk: a final page that exactly fills the limit reports `items.len() < limit` as false,
    // so `head` said "more remains" at the end and a caller looping on it never terminates.
    //
    // inmem and postgres already compute the real answer for `revisions` (whether any row remains
    // past the last emitted ordinal) and put it in `protocol.head`. Preferring a heuristic over an
    // authoritative signal that was already in hand is the error here, not the heuristic itself —
    // which still earns its place for a store that supplies nothing, where a filled limit is the
    // only evidence available and "assume more" is the safe direction.
    let head = match meta.head {
        Some(h) => h,
        None => match limit {
            Some(l) => items.len() < l as usize,
            None => true,
        },
    };
    let cursor = if head {
        None
    } else {
        meta.cursor.as_ref().map(|c| crate::http::b64url_encode(&c.0))
    };
    let body = serde_json::to_vec(&crate::wire::WirePage { items, cursor, head }).unwrap();
    HttpResponse::json(200, body)
}

// #806: the list cursor is opaque and carries its selection. The wire cursor is base64url of this
// envelope; `page_from_query` does the base64url layer, this does the JSON-envelope layer on top.
fn list_cursor_wrap(where_value: &serde_json::Value, inner: &[u8]) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({ "w": where_value, "a": String::from_utf8_lossy(inner) })).unwrap()
}
fn list_cursor_unwrap(raw: &[u8]) -> Option<(serde_json::Value, Vec<u8>)> {
    let env: serde_json::Value = serde_json::from_slice(raw).ok()?;
    let a = env.get("a")?.as_str()?.as_bytes().to_vec();
    let w = env.get("w").cloned().unwrap_or(serde_json::Value::Null);
    Some((w, a))
}

/// Attach the `BdpResult` protocol-meta as the D.6 reply-context headers.
fn attach(mut resp: HttpResponse, meta: &p::ProtocolMeta) -> HttpResponse {
    for (k, v) in crate::wire::protocol_to_headers(meta) {
        resp = resp.header(&k, &v);
    }
    resp
}

/// #815: the changefeed (`GET /sys/changes/-/pull`) with no `format` answers a `Page`, NOT a bare
/// array — "omitted format = page" is the floor across every read nature, the changefeed included
/// (Lydia, 2026-12-10, from Core `main` 6344d67d — reading (A), already in the text). A LIVE source
/// carries `head: true` when caught up to the live edge AND a cursor to resume future events; Core's
/// `Page.head` is literally "Caught up to the live edge?", and the cursor bullet carves the live
/// source out of #492's snapshot rule ("ABSENT once head on a snapshot; a live source always carries
/// one"). So the body carries `cursor` (always, on the live feed) and `head`.
///
/// `cursor` and `head` ride the BODY. `BDP-Cursor` is a jsonl-read header (export, a jsonl pull) and
/// does NOT belong on a page, so it is not emitted here; `BDP-Head` is not in Core and is kept only
/// as a non-normative convenience mirror of the body field.
fn changefeed_page<T: serde::Serialize>(items: Vec<T>, meta: &p::ProtocolMeta) -> HttpResponse {
    let cursor = meta.cursor.as_ref().map(|c| crate::http::b64url_encode(&c.0));
    let head = meta.head.unwrap_or(false);
    let body = serde_json::to_vec(&crate::wire::WirePage { items, cursor, head }).unwrap();
    let mut resp = HttpResponse::json(200, body);
    if let Some(h) = meta.head {
        resp = resp.header("BDP-Head", &h.to_string());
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
/// THE `bdp` ARM IS CURRENTLY UNREACHABLE, measured: `PUT /bdp/x` answers `404`
/// `resource-not-found` from fixed routing before any write handler is entered, so this function
/// never sees it. It is kept as defence in depth against a routing change and is NOT evidence that
/// writes under `bdp/` are guarded here — the `sys` arm is the one the tests exercise.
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
/// `requestedId` is read by `create` and ignored by `put`.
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

/// A `query` parse/eval fault as a bare-Problem response. A missing `where` is `malformed-request`;
/// every other fault is `invalid-parameter` — both D.9 codes already emitted here, so this adds no
/// new (status, code) pair. The two refusals the conformance check pins (an expression with
/// `--cursor`, an unknown field) are raised by `bd` before a request is sent, so they never reach
/// this path.
fn query_fault(e: crate::query::QueryError) -> HttpResponse {
    if e.malformed {
        malformed(&e.detail)
    } else {
        bad_param("query", &e.detail)
    }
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

fn not_offered(detail: &str) -> HttpResponse {
    // 405, NOT 501, and the positive answer is in D.8's own 405 line: "pull / push on the wrong
    // channel direction; **patch where a Scope offers no patch**". An un-offered primitive is a
    // 405, and `capability-not-supported` is its code.
    //
    // A review flagged that 501 is absent from D.8 and D.9; checking the lists gave the sharper
    // version — the CODE is in the closed D.9 vocabulary and the STATUS is not. D.8 enumerates
    // 200/201/202/400/404/405/409/410/412/413/414/415/422, and 501 is nowhere in it. So this was
    // emitting an in-vocabulary code at an out-of-vocabulary status on five routes, and I had
    // documented it as "the spec's code for exactly that" — true of the code, which is what made
    // the status look settled too.
    //
    // 405 is shared with "wrong channel direction", so the code is the discriminator rather than
    // the status; the client pairs them.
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

        assert_eq!(
            sites.len(),
            8,
            "expected 8 literal emit CALLS in server.rs, found {} (the marker is mentioned \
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
            5,
            "expected 5 distinct (status, code) pairs, found {}: {pairs:?}. Pinned SEPARATELY from \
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

/// The bdp commit whose core.schema.json the changefeed descriptor's `pullSchema` cites.
pub const CORE_SCHEMA_URL: &str =
    "https://raw.githubusercontent.com/gastownhall/bdp/893a9ed63bab6a050cbb28f0b148769e12a7788c/specs/generated/schema/core.schema.json";

/// The changefeed's `rep<Channel>` (see [`Server::do_changefeed_descriptor`] for the readings).
pub fn changefeed_descriptor() -> serde_json::Value {
    serde_json::json!({
        "id": crate::wire::WireResourceId::well_known(p::CHANGEFEED_ID),
        "type": "channel",
        "storageClass": "intrinsic",
        "body": {
            "memberName": p::CHANGEFEED_ID,
            "pullSchema": {
                "kind": "json-type",
                "jsonSchema": { "kind": "url", "url": CORE_SCHEMA_URL },
                "id": "#/$defs/ChangeEvent"
            },
            "direction": "source",
            "retention": "forever",
            "cardinality": "broadcast"
        }
    })
}
