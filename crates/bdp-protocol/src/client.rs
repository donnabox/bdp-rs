//! The CLIENT: `RemoteScope` IS a `BdpScope`, calling a [`Server`](crate::Server) over the v0.2.3
//! HTTP binding. The symmetry is the point — a remote scope substitutes for a local one at the same
//! trait, which is what lets the conformance suite run the identical cases over the wire.
//!
//! `capabilities()` PROXIES the backing scope's advertised set (fetched once at `connect`), so the
//! wire faithfully represents the real scope. A fixed, guessed set violates advertised⟹implemented
//! two ways: it drops the scope-wide markers (`Unversioned` makes unpinned refs look pinned;
//! a wrong `idModel` makes a 404 scope look like a 410 one) and it advertises ops the backend lacks. The
//! proxied set is then INTERSECTED with what this client actually forwards, so it never advertises
//! something it would itself refuse — the same rule, applied to the client.
//!
//! `resolve` and `apply` are NOT forwarded: they are trait conveniences, not 0.2.3 primitives (see
//! the `server` module note), so they keep the trait's not-implemented default and are filtered out
//! of the advertised set rather than being answered over an invented route.

use std::sync::Arc;

use bdp_primitives as p;
use bdp_primitives::BdpScope;

use crate::http::pct_encode;
use crate::route::id_target;
use crate::wire::{
    WireChangeEvent, WireCreateBody, WireDeleteResult, WireProblem, WireRep, WireRequestedId,
    WireResourceId,
    JSON_PATCH_MEDIA_TYPE,
};

pub struct RemoteScope {
    /// The scope's base, scheme and all — `https://host[:port][/prefix]`, no trailing slash.
    ///
    /// It was a bare `"host:port"` dialed as a raw `TcpStream`, so this client could not reach ANY
    /// https endpoint. By decision, 2026-12-01: use well-adopted HTTP/TLS crates rather than hand-roll
    /// them in a reference implementation.
    base: String,
    mirror_call_provenance: bool,
    /// Built once per scope and cloned per request — `reqwest::Client` is a connection pool, and
    /// constructing one per call throws away keep-alive and re-does the TLS handshake every time.
    http: reqwest::Client,
    /// The backing scope's advertised capabilities, fetched once at `connect`. `capabilities()`
    /// returns these filtered to what this client forwards.
    caps: Vec<p::PrimitiveCapabilities>,
    /// The backing scope's SCOPE-WIDE traits, proxied verbatim. Never filtered and never defaulted:
    /// a scope-wide trait decides how a client reads EVERY answer, so dropping or guessing one is
    /// worse than dropping an op. `revisionModel` wrong makes unpinned refs look pinned; `idModel`
    /// wrong makes a 404 scope look like a 410 one.
    scope: p::ScopeCapabilities,
}

/// The ops `RemoteScope` forwards over the wire, plus the scope-wide markers it must pass through
/// faithfully. Anything else the backend advertises is NOT re-advertised, because this client would
/// refuse it.
fn remote_forwards(cap: &p::PrimitiveCapabilities) -> bool {
    use p::PrimitiveCapabilities as C;
    matches!(
        cap,
        C::Get(_)
            | C::List(_)
            | C::Pull(_)
            | C::Revisions(_)
            | C::Export(_)
            | C::Import(_)
            | C::Create(_)
            | C::Put(_)
            | C::Patch(_)
            | C::Delete(_)
            // Forwarded since the v0 bridge's call plumbing (2026-12-06): `call` below.
            | C::Call(_)
    )
}

impl RemoteScope {
    /// Opt in only for older services that read caller provenance from a header.
    /// Ordinary calls carry it exclusively in the Core Request.
    pub fn with_call_provenance_header(mut self) -> Self {
        self.mirror_call_provenance = true;
        self
    }

    /// One later window of a walk: a `pull` of the channel a [`walk_cursor`] names, from its
    /// position. The window's own cursor continues the walk; none means the channel ended.
    async fn pull_walk(
        &self,
        op: &str,
        c: &p::Cursor,
        limit: Option<u32>,
    ) -> Result<p::BdpResult<Vec<p::Resource>>, p::BdpError> {
        let (channel, after) = read_walk_cursor(op, c)?;
        let mut q = Vec::new();
        if let Some(a) = &after {
            q.push(format!("after={}", pct_encode(a)));
        }
        if let Some(l) = limit {
            q.push(format!("limit={l}"));
        }
        let target = with_query(&format!("{}/-/pull", id_target(&channel)), &q);
        let resp = self.request("GET", &target, vec![], vec![]).await?;
        if resp.status != 200 {
            let ch = p::ResourceId::head(p::Scope::This, p::Id(channel.as_str().into()));
            return Err(error_from(resp.status, &resp.body, &ch));
        }
        let page: crate::wire::WirePage<WireRep> = serde_json::from_slice(&resp.body)
            .map_err(|e| p::BdpError::Backend(format!("bad {op} pull response: {e}")))?;
        let next = page.cursor.as_deref().map(|n| walk_cursor(&channel, Some(n)));
        let mut res = p::BdpResult::ok(page.items.iter().map(|w| w.to_trait()).collect::<Vec<_>>());
        res.protocol = crate::wire::protocol_from_headers(&resp);
        res.protocol.head = Some(next.is_none());
        res.protocol.cursor = next;
        Ok(res)
    }

    /// `GET /sys/changes/-/pull` — the changefeed read, now reached only through [`BdpScope::pull`].
    ///
    /// Kept as a private helper rather than inlined into `pull` so the route, its query-string
    /// projection and its decode stay in ONE place; `changes` on the trait is the thing that
    /// retired, not the request.
    /// Read ONE channel. Ruled (2026-11-26) that `pull` advertises the OPERATION and not a
    /// channel inventory, so this takes the channel rather than assuming the changefeed: which
    /// channels exist is discovered per-channel, and an absent one is the origin's 404 / a retired
    /// one its 410, not a local refusal. Hard-coding `/sys/changes` here was what forced `pull` to
    /// decline every other channel locally — and declining locally contradicted this scope's own
    /// capability record, which advertises `pull`.
    async fn fetch_channel(
        &self,
        channel: &p::ResourceId,
        page: p::Page,
        filter: Option<&p::Filter>,
    ) -> Result<p::BdpResult<Vec<p::ChangeEvent>>, p::BdpError> {
        let mut q = Vec::new();
        if let Some(f) = filter {
            if !f.0.is_empty() {
                q.push(format!("where={}", pct_encode(&crate::wire::filter_to_json(f))));
            }
        }
        q.extend(page_query(&page));
        // `pull` rides the action fence: `GET /{channel}/-/pull` (gastownhall/bdp#649). The bare
        // `GET /{channel}` is a `get` of the channel's descriptor, not its feed.
        let target = with_query(&format!("{}/-/pull", target_for(&channel.id, None)), &q);
        let resp = self.request("GET", &target, vec![], vec![]).await?;
        if resp.status == 200 {
            // A 200 THAT IS NOT A FEED MEANS THERE IS NO CHANNEL HERE — 404, per an
            // adjudication (2026-11-27): `pull` of an id that exists and is
            // NOT a channel answers `404 resource-not-found`, extending the absent-channel rule on
            // the low-bar ground that from `pull`'s view the target is the channel space — whether
            // there is nothing at the id or a non-channel at it, there is no pullable channel, and
            // the client needs no finer distinction. 405 is more HTTP-pure (the resource exists, so
            // "method not allowed") but makes the handler resolve the resource, check its kind and
            // emit a kind-specific fault for a difference no client acts on.
            //
            // Since #649 the fenced `pull` and a bare `get` are different requests, so a conformant
            // server 404s a non-channel itself. The STRUCTURAL check stays for a peer that answers
            // the fence with a resource anyway: a feed read is a `Page` — an object carrying an
            // `items` array — while a representation is an object WITHOUT `items`. Checked as a
            // shape rather than inferred from a parse failure, so a genuinely malformed feed still
            // reports as a backend fault rather than as an absent channel.
            //
            // #815: the changefeed body is a `Page` ({items, cursor, head}), not a bare array, and
            // `cursor`/`head` ride the BODY (`BDP-Cursor` is a jsonl-read header, not a page's).
            // This is the client end of the shape the binding emits — both move together or a
            // RemoteScope stops reading its own server, which is how the Mixed subjects would catch
            // a one-sided change.
            let shape: serde_json::Value = serde_json::from_slice(&resp.body)
                .map_err(|e| p::BdpError::Backend(format!("bad channel response: {e}")))?;
            if shape.get("items").and_then(|i| i.as_array()).is_none() {
                return Err(p::BdpError::NotFound(channel.clone()));
            }
            let page: crate::wire::WirePage<WireChangeEvent> = serde_json::from_value(shape)
                .map_err(|e| p::BdpError::Backend(format!("bad changefeed response: {e}")))?;
            let mut res =
                p::BdpResult::ok(page.items.into_iter().map(|w| w.into_trait()).collect());
            // Headers carry etag/transaction/warnings; `cursor`/`head` come from the Page BODY,
            // which #815 makes authoritative (and where the server now puts them).
            res.protocol = crate::wire::protocol_from_headers(&resp);
            res.protocol.cursor = page
                .cursor
                .as_deref()
                .and_then(crate::http::b64url_decode)
                .map(|raw| p::Cursor(bytes::Bytes::from(raw)));
            res.protocol.head = page.head;
            Ok(res)
        } else if is_unoffered(&resp) {
            not_implemented()
        } else {
            Err(error_from(resp.status, &resp.body, channel))
        }
    }

    /// Connect to a scope at `target` and PROXY its advertised capabilities.
    ///
    /// `target` may be a full URL (`https://bdp.example.com`) or a bare `host:port`,
    /// which is assumed `http://` — the grid and the older tests pass a socket address, and a
    /// reference client should still reach a plain local server without ceremony.
    pub async fn connect(target: impl Into<String>) -> Result<Self, p::BdpError> {
        let base = normalize_base(&target.into())?;
        let http = build_http_client()?;
        let (caps, scope) = fetch_capabilities(&http, &base).await?;
        Ok(Self { base, http, caps, scope, mirror_call_provenance: false })
    }

    /// Construct with a known advertisement and no discovery round-trip (tests / embedding).
    pub fn with_capabilities(
        host: impl Into<String>,
        caps: Vec<p::PrimitiveCapabilities>,
        scope: p::ScopeCapabilities,
    ) -> Self {
        // Infallible by signature, so a malformed base degrades to the string as given rather than
        // panicking in a test helper; the first request then fails with a URL error that names it.
        let raw = host.into();
        let base = normalize_base(&raw).unwrap_or(raw);
        let http = build_http_client().unwrap_or_default();
        Self { base, http, caps, scope, mirror_call_provenance: false }
    }

    async fn request(
        &self,
        method: &str,
        target: &str,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> Result<crate::http::HttpResponse, p::BdpError> {
        request_via(&self.http, &self.base, method, target, headers, body).await
    }
}

/// Fetch the server scope's advertised capabilities from the FIXED discovery path. `GET
/// /sys/capabilities` is one of the three paths a client may hardcode, which is what makes this
/// handshake possible without first parsing a descriptor.
/// Normalize a connect target to `scheme://host[:port][/prefix]` with no trailing slash.
///
/// A bare `host:port` means `http://` — that is what the grid passes. The trailing slash is
/// stripped because every request target in this file already begins with one.
fn normalize_base(target: &str) -> Result<String, p::BdpError> {
    let with_scheme = if target.contains("://") {
        target.to_string()
    } else {
        format!("http://{target}")
    };
    let url = url::Url::parse(&with_scheme)
        .map_err(|e| p::BdpError::Backend(format!("not a usable scope URL ({target:?}): {e}")))?;
    match url.scheme() {
        "http" | "https" => {}
        other => {
            return Err(p::BdpError::Backend(format!(
                "scope URL scheme {other:?} is not supported; BDP is an HTTP binding"
            )))
        }
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}

/// One client for every request to a scope.
///
/// REDIRECTS ARE NOT FOLLOWED, on purpose. A redirect is not part of this protocol: the routes are
/// fixed well-known paths, and a 3xx means the deployment is not where the caller was told it is.
/// Following one silently would turn a misconfiguration into a successful read of some other
/// resource, and would re-issue a write to an address the caller never named.
fn build_http_client() -> Result<reqwest::Client, p::BdpError> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| p::BdpError::Backend(format!("could not build an HTTP client: {e}")))
}

/// Send one request and adapt the response back to this crate's own [`crate::http::HttpResponse`].
///
/// Adapting rather than replacing is deliberate: `protocol_from_headers`, `error_from` and
/// `is_unoffered` all read that struct, and every status code and header rule in this binding stays
/// this crate's own choice. The dependency buys the TRANSPORT (TLS, connection reuse, chunked
/// bodies); it does not get to decide protocol semantics.
async fn request_via(
    http: &reqwest::Client,
    base: &str,
    method: &str,
    target: &str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
) -> Result<crate::http::HttpResponse, p::BdpError> {
    // Parsed, not handed over as a string: `target` is ALREADY percent-encoded by `pct_encode`, and
    // `Url::parse` preserves existing `%XX` rather than escaping the `%` again. Concatenating onto
    // the base (instead of `Url::join`) keeps a scope mounted under a path prefix — `join` with an
    // absolute path would discard that prefix.
    let url = url::Url::parse(&format!("{base}{target}"))
        .map_err(|e| p::BdpError::Backend(format!("bad request URL {base}{target}: {e}")))?;
    let m = reqwest::Method::from_bytes(method.as_bytes())
        .map_err(|e| p::BdpError::Backend(format!("bad method {method:?}: {e}")))?;
    let mut req = http.request(m, url);
    for (k, v) in &headers {
        req = req.header(k.as_str(), v.as_str());
    }
    if !body.is_empty() {
        req = req.body(body);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| p::BdpError::Backend(format!("transport: {e}")))?;
    let status = resp.status().as_u16();
    // Collected BEFORE the body, which consumes the response.
    let hdrs: Vec<(String, String)> = resp
        .headers()
        .iter()
        .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or_default().to_string()))
        .collect();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| p::BdpError::Backend(format!("reading response body: {e}")))?;
    Ok(crate::http::HttpResponse { status, headers: hdrs, body: bytes.to_vec() })
}

async fn fetch_capabilities(
    http: &reqwest::Client,
    base: &str,
) -> Result<(Vec<p::PrimitiveCapabilities>, p::ScopeCapabilities), p::BdpError> {
    let resp = request_via(http, base, "GET", "/sys/capabilities", vec![], vec![]).await?;
    if resp.status != 200 {
        return Err(p::BdpError::Backend(format!("capabilities discovery failed: http {}", resp.status)));
    }
    // A REPRESENTATION, not a bare record: this path is a `get` and `get` returns a `Resource`
    // (core.lumen:985/:1633/:1668/:2028, schema pinned by bdp#487). This used to parse the bare
    // `{core, scope}` its own server emitted, so the pair agreed and no test here could disagree;
    // a real peer serving the spec's shape failed with `missing field \`core\``.
    let rep: crate::wire::WireCapabilitiesRep = serde_json::from_slice(&resp.body)
        .map_err(|e| p::BdpError::Backend(format!("bad capabilities response: {e}")))?;
    let doc = rep.body;
    // A scope-wide trait this client cannot read is a HARD failure, not a default. Guessing would
    // hand the caller a guarantee the server never made — the whole reason these are required fields
    // with no implicit default rather than presence markers.
    let scope = doc.scope.to_trait().ok_or_else(|| {
        p::BdpError::Backend(
            "capabilities advertise a revisionModel or idModel this client does not recognize; \
             refusing to guess a scope-wide guarantee"
                .into(),
        )
    })?;
    Ok((crate::wire::caps_from_wire(doc.core), scope))
}

fn target_for(id: &p::Id, rev: Option<&p::Rev>) -> String {
    let base = id_target(&id.0);
    match rev {
        Some(r) => format!("{base}?revision={}", pct_encode(&r.0)),
        None => base,
    }
}

/// Render the guards onto the request line: headers and query parameters, never the body.
/// Returns `(extra headers, query suffix)`.
fn guards_onto_request(guards: &p::Guards) -> (Vec<(String, String)>, String) {
    let mut headers = Vec::new();
    if let Some(rev) = &guards.if_revision {
        // A double-quoted STRONG entity-tag, so this is a conformant ETag check.
        headers.push(("if-match".into(), format!("\"{}\"", rev.0)));
    }
    if guards.if_absent {
        headers.push(("if-none-match".into(), "*".into()));
    }
    let mut params = Vec::new();
    if let Some(f) = &guards.precondition {
        params.push(format!("precondition={}", pct_encode(&crate::wire::filter_to_json(f))));
    }
    if guards.revive {
        params.push("revive=true".to_string());
    }
    let query = if params.is_empty() { String::new() } else { format!("?{}", params.join("&")) };
    (headers, query)
}

/// Decode a non-2xx response into a `BdpError`, keyed on the Problem `code` — the machine-readable
/// member, not the status, because several codes share a status (412 `revision-mismatch` vs
/// `precondition-failed`; 400 `malformed-request` vs `invalid-parameter` vs `validation-failed`).
///
/// THE EXAMPLE USED TO BE "409 `identity-taken` vs `validation-failed`" AND THAT PAIR NO LONGER
/// SHARES A STATUS: `validation-failed` moved to 400 on 2026-11-28 (Decision 2; PR #466 merged at
/// `bf3b6b67`). The point it illustrated survives and is now carried by the 400 block, where three
/// codes share one status — which is a better example, since that is the status this binding
/// discriminates most often.
/// Is this reply "the scope does not offer this primitive"?
///
/// 405 WITH THE CODE, not 405 alone. D.8 gives 405 two meanings — "pull / push on the wrong channel
/// direction" AND "patch where a Scope offers no patch" — so the status cannot discriminate and
/// `capability-not-supported` is what does. Treating every 405 as not-implemented would turn a
/// pushed-to-a-source-channel fault into "this scope has no push", which is a different thing and
/// would silently hide a caller's mistake.
///
/// 501 is still accepted as LEGACY TOLERANCE, deliberately kept: it was this binding's own answer
/// until the D.8 status list was checked, and refusing to understand it would break interop with an
/// older version of ourselves. 501 occurs nowhere in core.lumen, so against a conformant peer this
/// branch is dead — it is here for the peers that have not moved, not for the protocol.
///
/// Confirmed to stay (2026-11-27): lenient inbound, strict outbound, which is the right way
/// round. Nothing emits 501 here any more — the last site, `/bdp/openapi`, now answers 404
/// `resource-not-found`.
fn is_unoffered(resp: &crate::http::HttpResponse) -> bool {
    if resp.status == 501 {
        return true;
    }
    if resp.status != 405 {
        return false;
    }
    serde_json::from_slice::<WireProblem>(&resp.body)
        .map(|pb| pb.code == "capability-not-supported")
        .unwrap_or(false)
}

/// Rebuild a received Problem as [`p::BdpError::Upstream`], keeping its extension members.
///
/// The code must resolve through [`crate::wire::core_code`]: `Upstream.code` is a literal some
/// table chose, and on this hop the table is Core's register. A code that does not resolve (a pack
/// code, a v0 code a peer forgot to translate, or no Problem at all) is NOT smuggled into
/// `Upstream`; it becomes `Backend`, naming what arrived.
fn upstream_from(status: u16, body: &serde_json::Value) -> p::BdpError {
    let prob = match serde_json::from_value::<WireProblem>(body.clone()) {
        Ok(pb) => pb,
        Err(e) => return p::BdpError::Backend(format!("http {status}: not a Problem ({e}): {body}")),
    };
    let Some(code) = crate::wire::core_code(&prob.code, status) else {
        return p::BdpError::Backend(format!(
            "http {status}: Problem code `{}` is not a Core ProblemCode: {body}",
            prob.code
        ));
    };
    let extensions = serde_json::to_vec(&prob.extensions).unwrap_or_else(|_| b"{}".to_vec());
    p::BdpError::Upstream {
        status,
        code,
        title: prob.title,
        detail: prob.detail,
        extensions: p::RawJson(bytes::Bytes::from(extensions)),
    }
}

fn error_from(status: u16, body: &[u8], rid: &p::ResourceId) -> p::BdpError {
    let prob = serde_json::from_slice::<WireProblem>(body).ok();
    let code = prob.as_ref().map(|pb| pb.code.as_str());
    let detail = prob.as_ref().and_then(|pb| pb.detail.clone()).unwrap_or_default();
    match (status, code) {
        (404, _) => p::BdpError::NotFound(rid.clone()),
        (410, Some("cursor-expired")) => p::BdpError::CursorExpired(p::Cursor(bytes::Bytes::new())),
        // The tombstone revision comes from the Problem's structured `revision`, not from the
        // request: an unpinned read carries no rev, so reconstructing `at` from `rid` would hand the
        // caller an empty one where the server knew the real value.
        (410, _) => p::BdpError::Erased {
            id: rid.clone(),
            at: prob
                .as_ref()
                .and_then(|pb| pb.revision.clone())
                .map(|s| p::Rev(Arc::from(s.as_str())))
                .or_else(|| rid.rev.clone())
                .unwrap_or(p::Rev(Arc::from(""))),
        },
        (409, Some("identity-taken")) => p::BdpError::IdentityTaken(rid.clone()),
        // 400 since the Decision 2 relay; the `(409, …)` spelling is kept TOLERANT below for a
        // peer still answering the old status, exactly as the `(422, _)` arm is kept for the
        // pre-ruling `limit-exceeded` spelling.
        (400, Some("validation-failed")) | (409, Some("validation-failed")) => {
            let pb = prob.as_ref().expect("code came from a parsed problem");
            // Reconstruct the specific violation from the `constraint` discriminator. Uniqueness is
            // the fully-structured case (property + existing holder); the others carry the
            // discriminator and detail.
            match pb.constraint.as_deref() {
                Some("uniqueness") => p::BdpError::Conflict(p::ConstraintViolation::Uniqueness {
                    fromprop: pb.property.clone().unwrap_or_default(),
                    to: p::ResourceId::head(
                        p::Scope::This,
                        p::Id(Arc::from(pb.conflicts_with.clone().unwrap_or_default().as_str())),
                    ),
                }),
                Some("cycle") => p::BdpError::Conflict(p::ConstraintViolation::Cycle {
                    family: String::new(),
                    from: rid.clone(),
                    to: rid.clone(),
                }),
                Some("fidelity") => p::BdpError::Conflict(p::ConstraintViolation::Fidelity {
                    property: pb.property.clone().unwrap_or_default(),
                    detail,
                }),
                other => p::BdpError::Conflict(p::ConstraintViolation::Cardinality {
                    fromprop: pb.property.clone().unwrap_or_default(),
                    detail: format!("constraint {other:?}: {detail}"),
                }),
            }
        }
        (412, Some("precondition-failed")) => {
            p::BdpError::PreconditionFailed { id: rid.clone(), detail }
        }
        (412, _) => {
            let expected = prob
                .as_ref()
                .and_then(|pb| pb.expected.clone())
                .map(|s| p::Rev(Arc::from(s.as_str())))
                .or_else(|| rid.rev.clone())
                .unwrap_or(p::Rev(Arc::from("")));
            let found = prob
                .as_ref()
                .and_then(|pb| pb.found.clone())
                .map(|s| p::Rev(Arc::from(s.as_str())));
            p::BdpError::RevisionMismatch { id: rid.clone(), expected, found }
        }
        (413, _) => p::BdpError::RequestTooLarge {
            capability: prob.as_ref().and_then(|pb| pb.capability.clone()).unwrap_or_default(),
            detail,
        },
        // 400 FIRST, 422 KEPT AS THE TOLERANT ARM. #469 (ACK'd 2026-11-28) moves an
        // over-bound request from 422 to 400 and leaves the `limit-exceeded` CODE alone, so this
        // decodes on the code and accepts either status: a peer still on the old status is READ,
        // not rejected, which is the same tolerant-reader shape the `(422, _)` catch-all below
        // already had. Both arms are spelled out rather than matched with a status wildcard, so a
        // reader can see which status this binding now EMITS and which it merely still accepts.
        (400, Some("limit-exceeded")) | (422, Some("limit-exceeded")) => {
            let pb = prob.as_ref().expect("code came from a parsed problem");
            p::BdpError::LimitExceeded {
                capability: pb.capability.clone().unwrap_or_default(),
                limit: pb.limit.clone().unwrap_or_default(),
                detail,
            }
        }
        // CODE-DISCRIMINATED before the status catch-all: 400 carries both `malformed-request`
        // (a bad body) and `invalid-parameter` (a bad parameter VALUE), and collapsing them would
        // lose the distinction the FieldPath ruling turns on.
        (400, Some("invalid-parameter")) => p::BdpError::InvalidParameter {
            param: String::new(),
            detail: detail.clone(),
        },
        (400, _) | (415, _) | (422, _) => p::BdpError::Unprocessable(if detail.is_empty() {
            format!("http {status} {code:?}")
        } else {
            detail
        }),
        (503, _) => p::BdpError::Backend(if detail.is_empty() {
            "service temporarily unavailable".into()
        } else {
            detail
        }),
        (s, c) => p::BdpError::Backend(format!("http {s} {c:?}")),
    }
}

/// Decode a write response — the bare pinned ref — into the trait's write return.
fn write_result(resp: &crate::http::HttpResponse) -> Result<p::BdpResult<p::ResourceId>, p::BdpError> {
    let wref: WireResourceId = serde_json::from_slice(&resp.body)
        .map_err(|e| p::BdpError::Backend(format!("bad write response: {e}")))?;
    let mut res = p::BdpResult::ok(wref.to_trait());
    res.protocol = crate::wire::protocol_from_headers(resp);
    if res.protocol.rev.is_none() {
        res.protocol.rev = res.value.as_ref().and_then(|r| r.rev.clone());
    }
    Ok(res)
}

/// A 501 from the server means the backing scope does not offer this primitive. `RemoteScope` IS a
/// `BdpScope`, so it answers with the not-implemented SIGNAL (an `Ok`), mirroring the trait default,
/// rather than a transport error — which also stops a 501 drifting into a 500 one hop out.
fn not_implemented<T>() -> Result<p::BdpResult<T>, p::BdpError> {
    Ok(p::BdpResult::not_implemented())
}

impl BdpScope for RemoteScope {
    fn capabilities(&self) -> Vec<p::PrimitiveCapabilities> {
        self.caps.iter().filter(|c| remote_forwards(c)).cloned().collect()
    }

    /// Proxied VERBATIM and never filtered — unlike the per-primitive set, which is intersected with
    /// what this client forwards. A scope-wide trait is not an op this client might or might not
    /// implement; it is a fact about the backing store that every answer must be read against.
    fn scope_capabilities(&self) -> p::ScopeCapabilities {
        self.scope.clone()
    }

    async fn get(
        &self,
        r: &p::ResourceId,
        _selector: Option<&p::Selector>,
    ) -> Result<p::BdpResult<p::Resource>, p::BdpError> {
        let target = target_for(&r.id, r.rev.as_ref());
        let resp = self.request("GET", &target, vec![], vec![]).await?;
        if resp.status == 200 {
            let wire: WireRep = serde_json::from_slice(&resp.body)
                .map_err(|e| p::BdpError::Backend(format!("bad representation: {e}")))?;
            let rep = wire.to_trait();
            let mut res = p::BdpResult::ok(rep.clone());
            res.protocol = crate::wire::protocol_from_headers(&resp);
            if res.protocol.rev.is_none() {
                res.protocol.rev = rep.id.rev.clone();
            }
            Ok(res)
        } else if is_unoffered(&resp) {
            not_implemented()
        } else {
            Err(error_from(resp.status, &resp.body, r))
        }
    }

    async fn list(
        &self,
        filter: &p::Filter,
        selector: Option<&p::Selector>,
        page: p::Page,
    ) -> Result<p::BdpResult<Vec<p::Resource>>, p::BdpError> {
        // REFUSED LOCALLY, for the same reason as the `revisions`, `export` and `changes` sites in
        // this file: no client here has ever serialized a selector, so sending `select=` would mean
        // INVENTING A WIRE ENCODING, and `do_list` only tests `contains_key("select")` without
        // parsing a value. That is a protocol question for the spec, not a gap to fill in a client.
        //
        // The alternative is the defect this parameter exists to remove. `list` took no selector
        // until today, so a caller driving a `RemoteScope` in process could pass one nowhere —
        // and the moment the parameter arrives, the easy thing is `let _ = selector;`, which is
        // precisely the silent drop that cost the `changes` path a 200 over the whole feed.
        //
        // Still HARDCODED rather than read from `ListCaps.selector`, exactly like its siblings: a
        // peer advertising `selector: true` would be refused by this client. That derivation is
        // the #461 move and it is the same cell left to the spec.
        if selector.is_some() {
            return Err(p::BdpError::InvalidParameter {
                param: "select".into(),
                detail: "this client does not serialize a selector on `list`; re-send without it"
                    .into(),
            });
        }
        // These channels have no ordinals, so an ordinal start cannot be carried.
        if page.from.is_some() {
            return Err(no_ordinal_start("enumerate"));
        }
        // A resumed walk is a `pull` of the channel; the selection travelled once, already.
        if let Some(c) = &page.after {
            return self.pull_walk("enumerate", c, page.limit).await;
        }
        let mut q = Vec::new();
        if !filter.0.is_empty() {
            q.push(format!("where={}", pct_encode(&crate::wire::filter_to_json(filter))));
        }
        q.extend(page_query(&page));
        let target = with_query("/-/enumerate", &q);
        let resp = self.request("GET", &target, vec![], vec![]).await?;
        if resp.status == 200 {
            first_window("enumerate", &resp)
        } else if is_unoffered(&resp) {
            not_implemented()
        } else {
            Err(error_from(resp.status, &resp.body, &scopeless()))
        }
    }

    /// RETIRED on the client, and that is conformance rather than a regression.
    ///
    /// The peer advertises `pull` (the wire has no `changes` key any more), so this client
    /// advertises `pull`, and an op it does not advertise MUST NOT be implemented — the suite's Q2.
    /// The changefeed is still fully reachable here, through `pull` with the well-known channel.
    ///
    /// Note which direction this runs: the request did not go away, the CAPABILITY NAME did. A
    /// caller that wants the changefeed from a remote scope asks `pull(CHANGEFEED_ID)`, and the
    /// CLI does exactly that when a scope answers `changes` with `not_implemented`.
    async fn changes(
        &self,
        _page: p::Page,
        _filter: Option<&p::Filter>,
        _selector: Option<&p::Selector>,
    ) -> Result<p::BdpResult<Vec<p::ChangeEvent>>, p::BdpError> {
        not_implemented()
    }


    /// `pull` over the well-known changefeed, which is one of exactly two targets the primitive's
    /// own description names (core.lumen L668: "Read a Channel — the changefeed (well-known
    /// `/sys/changes`) or a declared stream"). This binding's router had already made the same
    /// identification independently — `GET /sys/changes/-/pull` parses to `Route::Pull` — so routing
    /// `pull` here reuses that route rather than adding a second way to read the same stream.
    ///
    /// A declared stream is the other target and is `not_implemented` here, because no store
    /// here has one. That is the honest answer, not a gap: a scope implementing one of two
    /// targets advertises `pull` truthfully.
    ///
    /// Landed one commit BEFORE the advertisement, on the argument that
    /// `advertised ⇒ implemented` is an ordering rule. **That argument was wrong**, and it was
    /// measured two ways: the suite's invariant is a BICONDITIONAL — Q1 and Q2 together say
    /// advertisement and implementation must AGREE — so a tree with `pull` implemented and
    /// unadvertised is non-conformant in the Q2 direction, which is what `268bd2a` was for the
    /// hour it stood alone (6 rows, reproduced independently on two trees). There is no safe
    /// intermediate; the implementation and the re-advertisement are one change.
    ///
    /// The channel ref's `rev` is NOT honored, and the reason is normative rather than a shortcut:
    /// a Channel bead's revision does not change when events arrive (core.lumen L558), so pinning
    /// it selects no events and there is nothing to honor. No line obliges a refusal, so a pinned
    /// channel ref reads the live feed. **Spec-expiring**: that leniency rests on the absence of a
    /// rule, so re-read L558 and `pull`'s params on every revision rather than trusting this note.
    async fn pull(
        &self,
        channel: &p::ResourceId,
        page: p::Page,
        filter: Option<&p::Filter>,
        selector: Option<&p::Selector>,
    ) -> Result<p::BdpResult<Vec<p::RawJson>>, p::BdpError> {
        // The URL cannot carry a `rev`, so it is refused here rather than dropped.
        channel.require_unpinned("channel")?;
        // NO LOCAL REFUSAL. This scope advertises `pull`, so answering `not_implemented` for a
        // channel it does not hold would contradict its own capability record (core.lumen:1611 —
        // a primitive is supported iff its capability is present). The channel is a resource, so
        // its absence is the origin's to report: 404 for one that never existed, 410 for a
        // retired one, which `error_from` already maps. Ruled 2026-11-26.
        // A SELECTOR WAS DISCARDED HERE AND THE DROP WAS SILENT. `let _ = selector;` meant the
        // client never sent it, the server never saw it, and the caller got 200 with the whole
        // feed — rc2's named silent-failure class, on the one path the trait-level guards cannot
        // reach. Found by `query/changes-refuses-unadvertised-options`, which failed on exactly
        // the `protocol` and `mixed` subjects while every Direct one passed.
        //
        // REFUSED LOCALLY, matching the `revisions` and `export` selector sites in this file. The
        // alternative — send `select=` and let the server answer — would mean INVENTING A WIRE
        // ENCODING: no client here has ever serialized a selector, and `do_changes` only tests
        // `contains_key("select")` without parsing a value. That is a protocol question for
        // the spec, not a gap to fill in a client.
        //
        // NOT A NEW CHOICE OF FAULT: the same request answers `invalid-parameter` at the trait and
        // at the binding, so this makes the three agree. Still HARDCODED rather than read from
        // `PullCaps.selector`, exactly like its two siblings — a scope advertising `selector:
        // true` would be refused by this client. That derivation is the #461 move and it is the
        // same cell left to the spec.
        if selector.is_some() {
            return Err(p::BdpError::InvalidParameter {
                param: "select".into(),
                detail: "this changefeed does not support `select`; re-send without it".into(),
            });
        }
        let res = self.fetch_channel(channel, page, filter).await?;
        // `pull`'s element type is the channel's own (`ChangeEvent` for the changefeed, per
        // L658), carried as the opaque bytes `pull` returns. Re-encoding through the SAME wire
        // type the changefeed read decoded keeps one serialized shape for the stream instead of
        // hand-writing a second one.
        let mut out = p::BdpResult::<Vec<p::RawJson>>::ok(Vec::new());
        out.protocol = res.protocol;
        out.scope = res.scope;
        // A peer that does not offer the changefeed must leave `pull` unimplemented too, not
        // answer an empty feed: propagating this is what keeps the delegation from inventing a
        // capability the peer never advertised.
        out.not_implemented = res.not_implemented;
        let mut items = Vec::new();
        for e in res.value.iter().flatten() {
            let bytes = serde_json::to_vec(&crate::wire::WireChangeEvent::from_trait(e))
                .map_err(|err| p::BdpError::Backend(format!("bad change event: {err}")))?;
            items.push(p::RawJson(bytes.into()));
        }
        out.value = res.value.is_some().then_some(items);
        Ok(out)
    }

    /// `GET /{id}/-/revisions` — one resource's history, as a JSON array of representations.
    async fn revisions(
        &self,
        resource: &p::ResourceId,
        selector: Option<&p::Selector>,
        page: p::Page,
    ) -> Result<p::BdpResult<Vec<p::Resource>>, p::BdpError> {
        resource.require_unpinned("resource")?;
        if selector.is_some() {
            // Matches the server's answer for the same request (ea2495c6 + ae703386; core.lumen:1457) so a
            // RemoteScope and a local scope refuse identically — the symmetry this crate exists
            // to hold.
            return Err(p::BdpError::InvalidParameter {
                param: "select".into(),
                detail: "revisions advertises no selector".into(),
            });
        }
        if page.from.is_some() {
            return Err(no_ordinal_start("revisions"));
        }
        if let Some(c) = &page.after {
            return self.pull_walk("revisions", c, page.limit).await;
        }
        let base = format!("{}/-/revisions", id_target(&resource.id.0));
        let target = with_query(&base, &page_query(&page));
        let resp = self.request("GET", &target, vec![], vec![]).await?;
        if resp.status == 200 {
            first_window("revisions", &resp)
        } else if is_unoffered(&resp) {
            not_implemented()
        } else {
            Err(error_from(resp.status, &resp.body, resource))
        }
    }

    /// `GET /-/export` — the JSONL bulk read.
    ///
    /// The selector is refused HERE rather than round-tripped: `ExportCaps` carries no selector
    /// knob, so no scope this client can reach advertises one, and the answer is the same
    /// `invalid-parameter` (400) the server would give. Refusing locally keeps the client's set
    /// and its behaviour the same statement — the rule this module already applies to ops, applied
    /// to one op's options.
    ///
    /// NOT verified against the terminator here. `ExportRecord::check_terminated` is the reader's
    /// obligation and it belongs to whoever consumes a WHOLE export; this method is transport, and
    /// a `page`d export is a prefix by design. Checking here would refuse exactly the paged read
    /// the `page` argument exists to make.
    async fn export(
        &self,
        filter: &p::Filter,
        selector: Option<&p::Selector>,
        revisions: bool,
        page: p::Page,
    ) -> Result<p::BdpResult<Vec<p::ExportRecord>>, p::BdpError> {
        if selector.is_some() {
            // Matches the server's answer and `reject_unsupported_selector` (#461) for the same
            // request, so a RemoteScope and a local scope refuse identically.
            return Err(p::BdpError::InvalidParameter {
                param: "select".into(),
                detail: "export advertises no selector".into(),
            });
        }
        let mut q = Vec::new();
        if !filter.0.is_empty() {
            q.push(format!("where={}", pct_encode(&crate::wire::filter_to_json(filter))));
        }
        if revisions {
            q.push("revisions=true".to_string());
        }
        q.extend(page_query(&page));
        let target = with_query("/-/export", &q);
        let resp = self.request("GET", &target, vec![], vec![]).await?;
        if resp.status == 200 {
            let records = crate::wire::export_from_jsonl(&resp.body)
                .map_err(|e| p::BdpError::Backend(format!("bad export stream: {e}")))?;
            let mut res = p::BdpResult::ok(records);
            res.protocol = crate::wire::protocol_from_headers(&resp);
            Ok(res)
        } else if is_unoffered(&resp) {
            not_implemented()
        } else {
            Err(error_from(resp.status, &resp.body, &scopeless()))
        }
    }

    /// `POST /-/import` — the stream as the JSONL body, the strategy on the query string.
    async fn import(
        &self,
        records: &[p::ExportRecord],
        strategy: p::ImportStrategy,
    ) -> Result<p::BdpResult<p::ImportAck>, p::BdpError> {
        // The begin line's `scope` is stamped by the SERVER on the way out and the trait's
        // `ExportBegin` has nowhere to keep it, so re-encoding here supplies this client's own base.
        // It is a member the receiving scope does not read — it names where the export came FROM —
        // so a round-trip through a client is lossy in that one field and nothing else.
        let body = crate::wire::export_to_jsonl(records, &self.base);
        let mut q = Vec::new();
        if strategy.dedup {
            q.push("dedup=true".to_string());
        }
        if strategy.allow_stale {
            q.push("allowStale=true".to_string());
        }
        if strategy.dry_run {
            q.push("dryRun=true".to_string());
        }
        if let Some(root) = &strategy.id_root {
            q.push(format!("idRoot={}", pct_encode(root)));
        }
        let target = with_query("/-/import", &q);
        let headers = vec![("content-type".into(), crate::wire::JSONL_MEDIA_TYPE.to_string())];
        let resp = self.request("POST", &target, headers, body).await?;
        if resp.status == 200 {
            let wire: crate::wire::WireImportAck = serde_json::from_slice(&resp.body)
                .map_err(|e| p::BdpError::Backend(format!("bad import ack: {e}")))?;
            let mut res = p::BdpResult::ok(wire.into_trait());
            res.protocol = crate::wire::protocol_from_headers(&resp);
            Ok(res)
        } else if is_unoffered(&resp) {
            not_implemented()
        } else {
            Err(error_from(resp.status, &resp.body, &scopeless()))
        }
    }

    async fn create(
        &self,
        requested: Option<p::RequestedId>,
        body: p::CreateBody,
    ) -> Result<p::BdpResult<p::ResourceId>, p::BdpError> {
        // THE PROPOSAL RIDES THE BODY (#472; MERGED at e96a7f04), as the tagged
        // `requestedId`.
        //
        // It rode `?id=` here, under a comment saying "the body is only ever the representation, so
        // there is nowhere in it for an identity to live". That reasoning was sound and the premise
        // moved: `WriteBody` is now the representation PLUS `requestedId`, so there is somewhere,
        // and it is the one proposal channel.
        //
        // BOTH ARMS NOW CROSS THE WIRE. The comment here used to say this client "cannot express
        // the `prefix` arm and never emits one" — true of the signature it had, which took an
        // `Option<Id>`, and that was the whole reason the arm could not be exercised end to end.
        // The tag is written from the ARM rather than hardcoded to `"exact"`, so the two sides
        // cannot disagree about which arm a proposal is.
        let mut wire = WireCreateBody::from_trait(&body);
        wire.requested_id = requested.as_ref().map(|r| match (r.exact(), r.base()) {
            (Some(exact), _) => WireRequestedId {
                kind: "exact".to_string(),
                value: exact.0.to_string(),
            },
            (None, Some(base)) => WireRequestedId {
                kind: "prefix".to_string(),
                value: base.to_string(),
            },
            (None, None) => unreachable!("RequestedId has exactly two arms"),
        });
        let payload = serde_json::to_vec(&wire).unwrap();
        let headers = vec![("content-type".into(), "application/json".into())];
        let target = "/-/create".to_string();
        let resp = self.request("POST", &target, headers, payload).await?;
        if resp.status == 201 {
            write_result(&resp)
        } else if is_unoffered(&resp) {
            not_implemented()
        } else {
            // THE FAULT'S SUBJECT IS THE PROPOSED ID WHERE THERE IS ONE TO NAME. A `prefix`
            // proposal names no id — the server would have minted the leaf — so there is nothing
            // to put here but the empty id, which is what an absent proposal already used.
            let rid = p::ResourceId::head(
                p::Scope::This,
                requested
                    .as_ref()
                    .and_then(|r| r.exact().cloned())
                    .unwrap_or(p::Id(Arc::from(""))),
            );
            Err(error_from(resp.status, &resp.body, &rid))
        }
    }

    async fn put(
        &self,
        target: p::ResourceId,
        body: p::CreateBody,
        guards: p::Guards,
    ) -> Result<p::BdpResult<p::ResourceId>, p::BdpError> {
        target.require_unpinned("resource")?;
        let payload = serde_json::to_vec(&WireCreateBody::from_trait(&body)).unwrap();
        let (mut headers, query) = guards_onto_request(&guards);
        headers.push(("content-type".into(), "application/json".into()));
        let t = format!("{}{query}", id_target(&target.id.0));
        let resp = self.request("PUT", &t, headers, payload).await?;
        if resp.status == 200 {
            write_result(&resp)
        } else if is_unoffered(&resp) {
            not_implemented()
        } else {
            Err(error_from(resp.status, &resp.body, &target))
        }
    }

    async fn patch(
        &self,
        target: p::ResourceId,
        patch: p::JsonPatch,
        guards: p::Guards,
    ) -> Result<p::BdpResult<p::ResourceId>, p::BdpError> {
        target.require_unpinned("resource")?;
        let (mut headers, query) = guards_onto_request(&guards);
        // REQUIRED for a direct patch: a different media type is a 415, never a silent merge-patch.
        headers.push(("content-type".into(), JSON_PATCH_MEDIA_TYPE.into()));
        let t = format!("{}{query}", id_target(&target.id.0));
        let resp = self.request("PATCH", &t, headers, patch.0 .0.to_vec()).await?;
        if resp.status == 200 {
            write_result(&resp)
        } else if is_unoffered(&resp) {
            not_implemented()
        } else {
            Err(error_from(resp.status, &resp.body, &target))
        }
    }

    async fn delete(
        &self,
        target: p::ResourceId,
        guards: p::Guards,
    ) -> Result<p::BdpResult<p::ResourceId>, p::BdpError> {
        target.require_unpinned("resource")?;
        let (headers, query) = guards_onto_request(&guards);
        let t = format!("{}{query}", id_target(&target.id.0));
        let resp = self.request("DELETE", &t, headers, vec![]).await?;
        if resp.status == 200 {
            // `delete` returns a `DeleteResult` (core.lumen#DeleteResult). The trait's return is the
            // written ref, so the tombstone rev — ABSENT on an unversioned scope — is folded back
            // onto the target's identity; `cascaded`/`dryRun` are not carried on the trait return.
            let result: WireDeleteResult = serde_json::from_slice(&resp.body)
                .map_err(|e| p::BdpError::Backend(format!("bad delete response: {e}")))?;
            let mut reference = target.clone();
            reference.rev = result
                .rev
                .filter(|r| !r.is_empty())
                .map(|r| p::Rev(Arc::from(r.as_str())));
            let mut res = p::BdpResult::ok(reference);
            res.protocol = crate::wire::protocol_from_headers(&resp);
            if res.protocol.rev.is_none() {
                res.protocol.rev = res.value.as_ref().and_then(|r| r.rev.clone());
            }
            Ok(res)
        } else if is_unoffered(&resp) {
            not_implemented()
        } else {
            Err(error_from(resp.status, &resp.body, &target))
        }
    }

    /// `POST {base}/{opPath}/-/call` with the `Request`, decoding the `Reply` (core.lumen#call).
    ///
    /// Added for the v0 bridge (2026-12-06; donnabox/bdp-rs docs/bridge/03).
    ///
    /// SENT ONLY WHEN DISCOVERY ADVERTISED `call` — otherwise refused locally with the
    /// not-implemented signal, as every other un-advertised primitive is. This binding advertises
    /// `call` for every scope it serves (it answers `/sys/packages/stdlib/reflect`; see the server's
    /// `do_capabilities`), so against it the op is always sent and a scope that has no such op
    /// faults 404 `resource-not-found` (exit 4), NOT the old local exit-3 refusal. The guard below
    /// still protects against a foreign peer that genuinely does not offer `call`.
    ///
    /// THE ARM IS READ FROM `outcome.kind`, NEVER FROM THE STATUS (core.lumen#Outcome: "a reader
    /// never infers the arm from the status alone"). A 409 is not assumed to be `failure`, nor a
    /// 4xx a bare Problem: a body with an `outcome` is a `Reply` whatever its status, and only a
    /// body without one is a pre-dispatch Problem.
    ///
    /// A BARE PROBLEM AND A `fault`'S PROBLEM ARE BOTH REBUILT AS [`p::BdpError::Upstream`] at
    /// their own status (see [`upstream_from`]), rather than re-typed by `error_from`.
    /// `error_from` keys on code+status and folds anything it does not recognise into `Backend`
    /// (→ 503), which would turn an operation's 404 into exit 5 instead of 4, and it drops every
    /// extension member — the v0 bridge's `v0` among them, which the bd client maps errors by.
    async fn call(
        &self,
        operation: &p::ResourceId,
        request: p::Request,
    ) -> Result<p::BdpResult<p::CallReply>, p::BdpError> {
        if !self.caps.iter().any(|c| matches!(c, p::PrimitiveCapabilities::Call(_))) {
            return not_implemented();
        }
        let target = format!("{}/-/call", id_target(&operation.id.0));
        let mut headers = vec![("content-type".into(), "application/json".into())];
        if self.mirror_call_provenance {
            let body: serde_json::Value = serde_json::from_slice(&request.0 .0)
                .map_err(|e| p::BdpError::Backend(e.to_string()))?;
            if let Some(provenance) = body.get("provenance").filter(|v| v.is_object()) {
                headers.push(("BDP-Provenance".into(), provenance.to_string()));
            }
        }
        let resp = self.request("POST", &target, headers, request.0 .0.to_vec()).await?;
        if is_unoffered(&resp) {
            return not_implemented();
        }
        let body: serde_json::Value = serde_json::from_slice(&resp.body).map_err(|e| {
            p::BdpError::Backend(format!("call answered http {} with a non-JSON body: {e}", resp.status))
        })?;
        let raw = |v: &serde_json::Value| p::RawJson(bytes::Bytes::from(serde_json::to_vec(v).unwrap_or_default()));
        let Some(outcome) = body.get("outcome") else {
            // No `Outcome`: a pre-dispatch Problem. Kept whole, at its status.
            return Err(upstream_from(resp.status, &body));
        };
        let kind = outcome.get("kind").and_then(serde_json::Value::as_str).unwrap_or_default();
        let null = serde_json::Value::Null;
        let settled = match kind {
            "success" => p::Outcome::Ok(p::CallValue::Reply(p::Reply(raw(outcome.get("value").unwrap_or(&null))))),
            "failure" => p::Outcome::Refused(p::Refusal(raw(outcome.get("error").unwrap_or(&null)))),
            "fault" => {
                let prob = outcome.get("problem").unwrap_or(&null);
                // The problem's own `status` when it has one: it is the fault's status by
                // definition, and the response line merely aligns to it.
                let status = prob
                    .get("status")
                    .and_then(serde_json::Value::as_u64)
                    .and_then(|s| u16::try_from(s).ok())
                    .unwrap_or(resp.status);
                p::Outcome::Fault(upstream_from(status, prob))
            }
            "canceled" => p::Outcome::Canceled,
            // core.lumen#Outcome is a declared-OPEN union: a reader MUST tolerate an arm it does not
            // know. Tolerate = do not crash and do not call it success; it surfaces as a fault that
            // names the arm, at the status the server chose.
            other => p::Outcome::Fault(p::BdpError::Backend(format!(
                "call settled with an outcome arm this client does not know: `{other}` (http {})",
                resp.status
            ))),
        };
        // The `Reply` envelope's correlation (core.lumen#Reply): read off the wire and KEPT, so a
        // proxying `bdp serve` can forward it and `bdp call` can print the `callId`
        // (gastownhall/bdp#682). Previously these were ignored and the envelope collapsed to the
        // outcome alone.
        let str_member = |k: &str| body.get(k).and_then(serde_json::Value::as_str).map(|s| s.into());
        let reply = p::CallReply {
            outcome: settled,
            call_id: str_member("callId").map(p::CallId),
            cause: str_member("cause").map(p::Cause),
            transaction: str_member("transaction").map(p::Transaction),
        };
        Ok(p::BdpResult::ok(reply))
    }
}

/// The first answer of `enumerate` or `revisions`: its items, and a [`walk_cursor`] when it names
/// a channel. A channel with no wire cursor (`limit: 0`) resumes at its first value; no channel
/// means every value is in `items`.
fn first_window(
    op: &str,
    resp: &crate::http::HttpResponse,
) -> Result<p::BdpResult<Vec<p::Resource>>, p::BdpError> {
    let page: crate::wire::WirePage<WireRep> = serde_json::from_slice(&resp.body)
        .map_err(|e| p::BdpError::Backend(format!("bad {op} response: {e}")))?;
    let next = page.channel.as_ref().map(|ch| walk_cursor(&ch.id, page.cursor.as_deref()));
    let mut res = p::BdpResult::ok(page.items.iter().map(|w| w.to_trait()).collect::<Vec<_>>());
    res.protocol = crate::wire::protocol_from_headers(resp);
    res.protocol.head = Some(next.is_none());
    res.protocol.cursor = next;
    Ok(res)
}

/// The position of a walk over an opened channel, as THIS CLIENT'S cursor.
///
/// The wire walk takes two request shapes (the factory read, then `pull` on the channel it named)
/// and the trait resumes by `page.after` alone. So the cursor handed back carries both halves, the
/// channel's id and the wire cursor, and is as opaque to the caller as the wire cursor is to us.
fn walk_cursor(channel: &str, after: Option<&str>) -> p::Cursor {
    let doc = serde_json::json!({ "channel": channel, "after": after });
    p::Cursor(bytes::Bytes::from(serde_json::to_vec(&doc).expect("a cursor serializes")))
}

/// Unpack [`walk_cursor`]: the channel id, and the wire cursor to resume after, if any.
fn read_walk_cursor(op: &str, c: &p::Cursor) -> Result<(String, Option<String>), p::BdpError> {
    let foreign = || p::BdpError::InvalidParameter {
        param: "after".into(),
        detail: format!("`{op}` was handed a cursor this client did not mint"),
    };
    let doc: serde_json::Value = serde_json::from_slice(&c.0).map_err(|_| foreign())?;
    let channel = doc["channel"].as_str().ok_or_else(foreign)?.to_string();
    Ok((channel, doc["after"].as_str().map(str::to_string)))
}

fn no_ordinal_start(op: &str) -> p::BdpError {
    p::BdpError::InvalidParameter {
        param: "from".into(),
        detail: format!("the channel `{op}` opens has no ordinals: it resumes only by cursor"),
    }
}

fn page_query(page: &p::Page) -> Vec<String> {
    let mut q = Vec::new();
    if let Some(c) = &page.after {
        q.push(format!("after={}", pct_encode(&crate::http::b64url_encode(&c.0))));
    }
    if let Some(o) = &page.from {
        q.push(format!("from={}", o.0));
    }
    if let Some(l) = page.limit {
        q.push(format!("limit={l}"));
    }
    q
}

fn with_query(path: &str, q: &[String]) -> String {
    if q.is_empty() {
        path.to_string()
    } else {
        format!("{path}?{}", q.join("&"))
    }
}

/// A placeholder identity for a scope-level fault, which names no single resource.
fn scopeless() -> p::ResourceId {
    p::ResourceId::head(p::Scope::This, p::Id(Arc::from("")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rid() -> p::ResourceId {
        p::ResourceId::head(p::Scope::This, p::Id(Arc::from("x")))
    }

    /// A 5xx from a proxy or gateway need not be a `Problem` (bdp#615). It must read as a
    /// transport failure, never as a protocol outcome.
    #[test]
    fn a_5xx_that_is_not_a_problem_is_a_backend_failure() {
        for status in [500, 502, 503, 504] {
            for body in [&b"<html>Bad Gateway</html>"[..], b"", br#"{"error":"upstream"}"#] {
                let got = error_from(status, body, &rid());
                assert!(matches!(got, p::BdpError::Backend(_)), "{status}: {got:?}");
            }
        }
    }

    /// Serialize through the REAL producer. A hand-built problem body drifts from `WireProblem`'s
    /// required members, and a body that fails to deserialize reads as "no code" — which lands on
    /// the tolerant arms and looks like the mapping working.
    fn wire(e: &p::BdpError) -> (u16, Vec<u8>) {
        let (status, prob) = WireProblem::from_error(e);
        (status, serde_json::to_vec(&prob).unwrap())
    }

    /// THE TWO FAULTS THAT SHARED 422 ARE NOW BOTH ON 400, AND MUST STILL STAY APART.
    ///
    /// History, because the seam moved twice and the reason differs each time:
    /// `malformed-request` was ruled to 400 on 2026-11-23, leaving 422 to `limit-exceeded` alone as D.8
    /// described it; #469 (ACK'd 2026-11-28) then dropped 422 from the fault surface
    /// entirely, so `limit-exceeded` moves to 400 too and keeps its CODE. The status no longer
    /// separates them at all — only `code` does, which is what makes the code-discriminated arm in
    /// `error_from` load-bearing rather than a convenience. Flattening either into the other is
    /// now a one-character mistake away, so both directions are asserted here.
    #[test]
    fn malformed_request_and_limit_exceeded_share_400_and_stay_distinct() {
        let (status, body) = wire(&p::BdpError::Unprocessable("bad".into()));
        assert_eq!(status, 400, "malformed-request is answered on 400");
        let back = error_from(status, &body, &rid());
        assert!(matches!(back, p::BdpError::Unprocessable(_)), "400 must resolve back: {back:?}");

        let (status, body) = wire(&p::BdpError::LimitExceeded {
            capability: "list".into(),
            limit: "maxConditions".into(),
            detail: "too many".into(),
        });
        assert_eq!(status, 400, "#469 drops 422: an over-bound request is answered on 400");
        // ...and it is NOT flattened into `Unprocessable` by the `(400, _)` catch-all beside it,
        // which is the failure mode the shared status creates: same status, and the capability and
        // limit are carried by the problem rather than by the code.
        match error_from(status, &body, &rid()) {
            p::BdpError::LimitExceeded { capability, limit, .. } => {
                assert_eq!(capability, "list");
                assert_eq!(limit, "maxConditions");
            }
            other => panic!("400 limit-exceeded must stay LimitExceeded, got {other:?}"),
        }

        // THIS BINDING EMITS NO 422 AT ALL NOW. Asserted on the one error that used to produce it,
        // because "we dropped 422" is the kind of claim that stays true in prose long after an arm
        // is added back.
        let (status, _) = wire(&p::BdpError::LimitExceeded {
            capability: "push".into(),
            limit: "maxBatch".into(),
            detail: "batch over bound".into(),
        });
        assert_ne!(status, 422, "#469 leaves this binding with no 422 producer");
    }

    /// A PEER STILL ANSWERING 422 IS READ, NOT REJECTED — for `limit-exceeded` as well as for a
    /// malformed body.
    ///
    /// The tolerant arms are what make the status migration safe in a mixed deployment: this binding
    /// stopped emitting 422 at #469, but a peer that has not moved still answers it, and dropping
    /// the old status from the DECODER would turn every such reply into an `Unprocessable` with the
    /// capability and limit thrown away. Reading an old status is not the same as emitting it.
    #[test]
    fn a_peer_still_answering_422_is_still_understood() {
        let (_, body) = wire(&p::BdpError::Unprocessable("bad".into()));
        let back = error_from(422, &body, &rid());
        assert!(matches!(back, p::BdpError::Unprocessable(_)), "{back:?}");

        let (_, body) = wire(&p::BdpError::LimitExceeded {
            capability: "list".into(),
            limit: "maxConditions".into(),
            detail: "too many".into(),
        });
        match error_from(422, &body, &rid()) {
            p::BdpError::LimitExceeded { capability, limit, .. } => {
                assert_eq!(capability, "list");
                assert_eq!(limit, "maxConditions");
            }
            other => panic!("a peer's 422 limit-exceeded must still resolve, got {other:?}"),
        }
    }

}
