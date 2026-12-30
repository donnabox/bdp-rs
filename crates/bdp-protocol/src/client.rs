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
    WireCreateBody, WireDeleteResult, WireProblem, WireRep, WireRequestedId,
    WireResourceId,
    JSON_PATCH_MEDIA_TYPE,
};

/// Client presentation preference for the user's request. Internal discovery
/// and ordinary library calls keep their independent machine formats.
#[derive(Clone, Copy)]
pub enum OutputFormat { Markdown, Json, Jsonl }

impl OutputFormat {
    pub fn name(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::Json => "json",
            Self::Jsonl => "jsonl",
        }
    }

    // An explicit output mode selects exactly one offered representation.
    fn accept(self) -> &'static str {
        match self {
            Self::Markdown => "text/markdown",
            Self::Json => "application/json",
            Self::Jsonl => "application/jsonl",
        }
    }
}

pub struct RemoteScope {
    output: Option<OutputFormat>,
    basis_list: bool,
    inventories: (bool,bool),
    optional_key: bool,
    /// The scope's base, scheme and all — `https://host[:port][/prefix]`, no trailing slash.
    ///
    /// It was a bare `"host:port"` dialed as a raw `TcpStream`, so this client could not reach ANY
    /// https endpoint. By decision, 2026-12-01: use well-adopted HTTP/TLS crates rather than hand-roll
    /// them in a reference implementation.
    base: String,
    mirror_call_provenance: bool,
    /// Reuse the network pool or one private child for the lifetime of this scope.
    http: Transport,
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
            | C::Changes(_)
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

/// The best human-readable representation returned by a single GET.
pub enum TextRead {
    Markdown(String),
    Json(serde_json::Value),
}

/// Supplies one presentation per transmission. Implementations own private IPC.
pub trait Authorizer: Send + Sync {
    /// Discard a terminally rejected presentation without replaying the request.
    fn rejected<'a>(&'a self, _token: &'a str)
        -> std::pin::Pin<Box<dyn std::future::Future<Output=()> + Send + 'a>>
    {
        Box::pin(async {})
    }
    fn authorize<'a>(&'a self, refused: Option<(&'a str, &'a str)>)
        -> std::pin::Pin<Box<dyn std::future::Future<Output=Result<String,p::BdpError>> + Send + 'a>>;
}

enum Transport {
    Protected(reqwest::Client, Box<dyn Authorizer>),
    Network(reqwest::Client),
    Child(crate::stdio::Session),
}

impl RemoteScope {
    pub fn set_output_format(&mut self, output: OutputFormat) {
        self.output = Some(output);
    }

    fn show_target(
        &self,
        target: WireResourceId,
        select: Option<&serde_json::Value>,
    ) -> Result<(p::ResourceId, String), p::BdpError> {
        if target.scope.as_deref().is_some_and(|s| s != self.base)
            || target
                .id
                .split('/')
                .any(|part| matches!(part, "" | "." | ".." | "-"))
        {
            return Err(p::BdpError::InvalidParameter {
                param: "target".into(),
                detail: "expected a local resource".into(),
            });
        }
        let mut r = target.to_trait();
        r.scope = p::Scope::This;
        let mut path = target_for(&r.id, r.rev.as_ref());
        if let Some(selection) = select {
            path.push(if r.rev.is_some() { '&' } else { '?' });
            path.push_str("select=");
            path.push_str(&pct_encode(&selection.to_string()));
        }
        Ok((r, path))
    }

    /// Core show is a singular GET, including when discovered under a different mount.
    /// Projected results may omit fields required by a full WireRep.
    pub async fn show_document(
        &self,
        target: WireResourceId,
        select: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value, p::BdpError> {
        let (r, path) = self.show_target(target, select)?;
        let response = self.request("GET", &path, vec![], vec![]).await?;
        if response.status != 200 {
            return Err(error_from(response.status, &response.body, &r));
        }
        serde_json::from_slice(&response.body)
            .map_err(|e| p::BdpError::Backend(format!("bad show document: {e}")))
    }

    /// Read an explicitly selected discovery representation without changing
    /// its framing. Structured readers always select JSON separately.
    pub async fn discovery_bytes(&self, path: &str, media: &str) -> Result<Vec<u8>, p::BdpError> {
        Self::check_discovery_path(path)?;
        self.read_bytes(path, media).await
    }

    fn check_discovery_path(path: &str) -> Result<(), p::BdpError> {
        if !matches!(
            path,
            "/" | "/sys/capabilities" | "/-/types" | "/-/operations"
        ) {
            return Err(p::BdpError::InvalidParameter {
                param: "path".into(),
                detail: "expected discovery route".into(),
            });
        }
        Ok(())
    }

    pub fn offers_basis_list(&self) -> bool {
        self.basis_list
    }

    pub async fn list_lines(
        &self,
        after: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Vec<u8>, p::BdpError> {
        self.list_bytes("application/jsonl", after, limit).await
    }

    pub async fn list_bytes(
        &self,
        media: &str,
        after: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Vec<u8>, p::BdpError> {
        let mut query = Vec::new();
        if let Some(after) = after {
            query.push(format!("after={}", pct_encode(after)))
        }
        if let Some(limit) = limit {
            query.push(format!("limit={limit}"))
        }
        self.read_bytes(&with_query("/-/list", &query), media)
            .await
    }

    async fn read_bytes(&self, path: &str, media: &str) -> Result<Vec<u8>, p::BdpError> {
        let response = self
            .request("GET", path, vec![("Accept".into(), media.into())], vec![])
            .await?;
        if response.status != 200 {
            return Err(p::BdpError::Backend(format!(
                "{path}: HTTP {}",
                response.status
            )));
        }
        if !response.header_value("content-type").is_some_and(|v| {
            v.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case(media)
        }) {
            return Err(p::BdpError::Backend(format!("expected {media}")));
        }
        Ok(response.body)
    }

    /// Prefer the server's designated title/body. A JSON-only service can
    /// supply its ordinary document for local rendering in the same request.
    async fn text_read(&self, path: &str, id: &p::ResourceId) -> Result<TextRead, p::BdpError> {
        if let Some(format) = self.output {
            let bytes = self.read_bytes(path, format.accept()).await?;
            return String::from_utf8(bytes).map(TextRead::Markdown)
                .map_err(|_| p::BdpError::Backend("invalid Markdown encoding".into()));
        }
        let accept = "text/markdown, application/json;q=0.5";
        let response = self.request("GET", path, vec![("Accept".into(), accept.into())], vec![]).await?;
        if response.status != 200 {
            return Err(error_from(response.status, &response.body, id));
        }
        let media = response.header_value("content-type").unwrap_or("")
            .split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        match media.as_str() {
            "text/markdown" => String::from_utf8(response.body).map(TextRead::Markdown)
                .map_err(|_| p::BdpError::Backend("invalid Markdown encoding".into())),
            "application/json" => serde_json::from_slice(&response.body).map(TextRead::Json)
                .map_err(|e| p::BdpError::Backend(format!("bad JSON document: {e}"))),
            _ => Err(p::BdpError::Backend("expected Markdown or JSON".into())),
        }
    }

    pub async fn show_text(&self, target: WireResourceId, select: Option<&serde_json::Value>)
        -> Result<TextRead, p::BdpError> {
        let (id, path) = self.show_target(target, select)?;
        self.text_read(&path, &id).await
    }

    pub async fn discovery_text(&self, path: &str) -> Result<TextRead, p::BdpError> {
        Self::check_discovery_path(path)?;
        let id = p::ResourceId::head(p::Scope::This, p::Id(path.trim_start_matches('/').into()));
        self.text_read(path, &id).await
    }

    pub async fn show_markdown(
        &self,
        target: WireResourceId,
        select: Option<&serde_json::Value>,
    ) -> Result<Vec<u8>, p::BdpError> {
        let (_, path) = self.show_target(target, select)?;
        self.read_bytes(&path, "text/markdown").await
    }

    /// Opt in only for older services that read caller provenance from a header.
    /// Ordinary calls carry it exclusively in the Core Request.
    pub fn with_call_provenance_header(mut self) -> Self {
        self.mirror_call_provenance = true;
        self
    }

    /// Connect to a scope at `target` and PROXY its advertised capabilities.
    ///
    /// `target` may be a full URL (`https://bdp.example.com`) or a bare `host:port`,
    /// which is assumed `http://` — the grid and the older tests pass a socket address, and a
    /// reference client should still reach a plain local server without ceremony.
    pub async fn connect(target: impl Into<String>) -> Result<Self, p::BdpError> {
        let base = normalize_base(&target.into())?;
        Self::discover(base, Transport::Network(build_http_client()?)).await
    }

    /// Bind credentials before discovery. Never follow redirects. Only safe reads may replay once after a 401.
    pub async fn connect_protected(base: &str, auth: Box<dyn Authorizer>) -> Result<Self,p::BdpError> {
        let client = reqwest::Client::builder().no_proxy()
            .retry(reqwest::retry::never()).redirect(reqwest::redirect::Policy::none())
            .build().map_err(|_| p::BdpError::Backend("cannot build protected client".into()))?;
        Self::discover(normalize_base(base)?, Transport::Protected(client, auth)).await
    }

    /// Launch one trusted HTTP/2 provider. The caller controls argv, environment and stderr.
    /// The command must speak BDP on its pipes. There is no network fallback or respawn.
    pub async fn connect_stdio(command: tokio::process::Command) -> Result<Self, p::BdpError> {
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            let session = crate::stdio::Session::spawn(command).await?;
            Self::discover(crate::STDIO_BASE.into(), Transport::Child(session)).await
        }).await.map_err(|_| p::BdpError::Backend("stdio provider discovery timed out after 30 seconds".into()))?
    }

    /// Attach to an existing Unix socket, with no TCP or proxy fallback.
    #[cfg(unix)]
    pub async fn connect_uds(path: &std::path::Path) -> Result<Self, p::BdpError> {
        if !path.is_absolute() { return Err(p::BdpError::Backend("uds: requires an absolute socket path".into())); }
        let client = reqwest::Client::builder().no_proxy().unix_socket(path.to_path_buf())
            .redirect(reqwest::redirect::Policy::none()).build()
            .map_err(|e| p::BdpError::Backend(format!("Unix socket transport: {e}")))?;
        Self::discover(crate::usp::UDS_BASE.into(), Transport::Network(client)).await
    }

    /// Launch a trusted provider on an inherited Unix socket pair. The caller
    /// chooses stdin, stdout, stderr and the environment. No shell is involved.
    #[cfg(unix)]
    pub async fn connect_usp(command: tokio::process::Command) -> Result<Self, p::BdpError> {
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            let session = crate::stdio::Session::spawn_usp(command).await?;
            Self::discover(crate::usp::USP_BASE.into(), Transport::Child(session)).await
        }).await.map_err(|_| p::BdpError::Backend("pipe: provider discovery timed out after 30 seconds".into()))?
    }

    /// Close the transport, waiting for an activated child to exit and reporting its status.
    /// Dropping the scope instead initiates best-effort cleanup on the Tokio runtime.
    pub async fn close(self) -> Result<(), p::BdpError> {
        match self.http {
            Transport::Network(_) | Transport::Protected(..) => Ok(()),
            Transport::Child(session) => session.close().await,
        }
    }

    async fn discover(base: String, http: Transport) -> Result<Self, p::BdpError> {
        let (caps, scope, inventories, optional_key, basis_list) = fetch_capabilities(&http, &base).await?;
        Ok(Self { output: None, basis_list, optional_key, inventories, base, http, caps, scope, mirror_call_provenance: false })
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
        let http = Transport::Network(build_http_client().unwrap_or_default());
        Self { output: None, basis_list:false, optional_key:false, inventories:(false,false), base, http, caps, scope, mirror_call_provenance: false }
    }

    /// The legacy Call binding requires a key, even for reads.
    pub fn accepts_unkeyed_calls(&self) -> bool { self.optional_key }

    /// Get the complete installed catalog when Basis advertises operations.
    pub async fn installed_members(&self)->Result<Option<serde_json::Value>,p::BdpError>{
        if !self.inventories.0 { return Ok(None) }
        let mut members=Vec::new();
        for target in ["/-/operations","/-/types"] {
            if target=="/-/types" && !self.inventories.1 {continue}
            let response=self.request("GET",target,vec![("accept".into(),"application/json".into())],vec![]).await?;
            if response.status!=200 {return Err(p::BdpError::Backend(format!("{target} returned {}",response.status)))}
            let rows:Vec<serde_json::Value>=serde_json::from_slice(&response.body).map_err(|e|p::BdpError::Backend(format!("{target}: {e}")))?;
            members.extend(rows);
        }
        Ok(Some(serde_json::Value::Array(members)))
    }

    async fn request(
        &self,
        method: &str,
        target: &str,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> Result<crate::http::HttpResponse, p::BdpError> {
        let mut headers = headers;
        if method == "POST" && target.ends_with("/-/call") && self.output.is_none() {
            headers.push(("Accept".into(), "application/json".into()));
        }
        if let Some(output) = self.output {
            if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("accept"))
                && target.split('?').next() != Some("/-/export")
            {
                headers.push(("Accept".into(), output.accept().into()));
            }
        }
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
    if ["pipe:", "stdio:", "uds:", "usp:"].iter().any(|scheme|target.starts_with(scheme)) {
        return Err(p::BdpError::Backend("local transports require an explicit --remote".into()));
    }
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
    http: &Transport,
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
    let mut headers = headers;
    if method=="GET" && !headers.iter().any(|(k,_)|k.eq_ignore_ascii_case("accept")){
        let media=if target.split('?').next()==Some("/-/export") {"application/jsonl"} else {"application/json"};
        headers.push(("Accept".into(), media.into()));
    }
    let resp = match http {
        Transport::Child(session) => {
            let mut req = hyper::Request::builder().method(m).uri(url.as_str());
            for (k, v) in headers { req = req.header(k, v); }
            let request = req.body(body).map_err(|e| p::BdpError::Backend(format!("request: {e}")))?;
            session.send(request).await?
        }
        Transport::Network(client) | Transport::Protected(client, _) => {
            let mut req = client.request(m, url.clone());
            if matches!(http, Transport::Protected(..)) &&
                (!url.as_str().starts_with(&format!("{base}/"))
                 || headers.iter().any(|(k,_)| k.eq_ignore_ascii_case("authorization"))) {
                return Err(p::BdpError::Backend("invalid protected request".into()));
            }
            for (k, v) in headers { req = req.header(k, v); }
            if !body.is_empty() { req = req.body(body); }
            if let Transport::Protected(_, auth) = http {
                let send = |token: &str| {
                    let denied = || p::BdpError::Backend("invalid protected request".into());
                    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
                        return Err(denied());
                    }
                    let mut value = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))
                        .map_err(|_| denied())?;
                    value.set_sensitive(true);
                    Ok(req.try_clone().ok_or_else(denied)?.header(reqwest::header::AUTHORIZATION, value).send())
                };
                let transport = |_| p::BdpError::Backend("protected request failed".into());
                let token = auth.authorize(None).await?;
                let response = send(&token)?.await.map_err(transport)?;
                if response.status() == 401 && matches!(method, "GET" | "HEAD") {
                    let challenge = response.headers().get_all("www-authenticate").iter()
                        .map(|h| String::from_utf8_lossy(h.as_bytes())).collect::<Vec<_>>().join(", ");
                    let next = auth.authorize(Some((&token, &challenge))).await?;
                    if next != token {
                        let retry = send(&next)?.await.map_err(transport)?;
                        if retry.status() == 401 { auth.rejected(&next).await; }
                        retry
                    } else { response }
                } else {
                    if response.status() == 401 { auth.rejected(&token).await; }
                    response
                }
            } else {
                req.send().await.map_err(|e| p::BdpError::Backend(format!("transport: {e}")))?
            }
        }
    };
    let status = resp.status().as_u16();
    let stream = target.ends_with("/-/call") && resp.headers().get("content-type")
        .and_then(|v| v.to_str().ok()).is_some_and(|v| v.split(';').next() == Some("application/jsonl"));
    if status == 200 && (target.split('?').next() == Some("/-/changes") || stream)
        && matches!(resp.version(), reqwest::Version::HTTP_10 | reqwest::Version::HTTP_11)
        && !resp.headers().contains_key("content-length")
        && !resp.headers().contains_key("transfer-encoding")
    {
        return Err(p::BdpError::Backend("stream requires explicit HTTP completion framing".into()));
    }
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
    http: &Transport,
    base: &str,
) -> Result<(Vec<p::PrimitiveCapabilities>, p::ScopeCapabilities, (bool,bool), bool, bool), p::BdpError> {
    let resp = request_via(http, base, "GET", "/sys/capabilities", vec![], vec![]).await?;
    if resp.status != 200 {
        return Err(p::BdpError::Backend(format!("capabilities discovery failed: http {}", resp.status)));
    }
    // A REPRESENTATION, not a bare record: this path is a `get` and `get` returns a `Resource`
    // (core.lumen:985/:1633/:1668/:2028, schema pinned by bdp#487). This used to parse the bare
    // `{core, scope}` its own server emitted, so the pair agreed and no test here could disagree;
    // a real peer serving the spec's shape failed with `missing field \`core\``.
    #[derive(serde::Deserialize)]
    struct Discovery {
        scope: crate::wire::WireScopeCapabilities,
        core: Option<serde_json::Map<String, serde_json::Value>>,
        basis: Option<serde_json::Map<String, serde_json::Value>>,
    }
    let rep: crate::wire::WireCapabilitiesRep<Discovery> = serde_json::from_slice(&resp.body)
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
    let basis_list = doc.basis.as_ref().and_then(|b| b.get("list")).is_some_and(|v| v.is_object());
    let inventories=doc.basis.as_ref().map(|b|(b.get("operations").is_some_and(|v|v.is_object()),b.get("types").is_some_and(|v|v.is_object()))).unwrap_or_default();
    let primitives = match (doc.basis, doc.core) {
        (Some(mut basis), _) => {
            // Only these transports carry over. Basis list is not legacy
            // enumerate, and its page size says nothing about installed list.
            basis.retain(|name, _| matches!(name.as_str(), "show" | "call"));
            basis
        }
        (None, Some(core)) => core,
        _ => return Err(p::BdpError::Backend("missing basis or core capabilities".into())),
    };
    let frozen = rep.authority.as_ref().is_some_and(|a|
        a.rev.as_deref() == Some("71e0cc743517af5233f83bbafad309e82c92ad11"));
    Ok((crate::wire::caps_from_wire(primitives), scope, inventories, inventories.0 && !frozen, basis_list))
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
    if guards.if_present { headers.push(("if-match".into(), "*".into())); }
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
/// Check the Problem code as well as the HTTP status.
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
        // Resource pages have no ordinals, so an ordinal start cannot be carried.
        page.positive_limit()?;
        if page.from.is_some() {
            return Err(no_ordinal_start("enumerate"));
        }
        let mut q = Vec::new();
        if !filter.0.is_empty() {
            q.push(format!("where={}", pct_encode(&crate::wire::filter_to_json(filter))));
        }
        q.extend(resource_query(&page)?);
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

    async fn changes(
        &self, page: p::Page, filter: Option<&p::Filter>, selector: Option<&p::Selector>,
    ) -> Result<p::BdpResult<Vec<p::ChangeEvent>>, p::BdpError> {
        if filter.is_some() || selector.is_some() || page.limit == Some(0) {
            return Err(p::BdpError::InvalidParameter {
                param: if filter.is_some() { "where" } else if selector.is_some() { "select" } else { "limit" }.into(),
                detail: "changes accepts only after and a positive limit".into(),
            });
        }
        Ok(self.change_log(page).await?.resource_events())
    }

    fn forwards_calls(&self) -> bool {
        self.caps.iter().any(|c| matches!(c, p::PrimitiveCapabilities::Call(_)))
    }

    async fn change_log(&self, page: p::Page) -> Result<p::BdpResult<Vec<p::ChangeRecord>>, p::BdpError> {
        page.positive_limit()?;
        let after = match (&page.after, &page.from) {
            (None, Some(n)) => n.0.saturating_sub(1),
            (None, None) => 0,
            (Some(c), None) => std::str::from_utf8(&c.0).ok().and_then(|s| s.parse().ok())
                .ok_or_else(|| p::BdpError::CursorExpired(c.clone()))?,
            _ => return Err(no_ordinal_start("changes")),
        };

        let mut q = Vec::new();
        if page.after.is_some() || page.from.is_some() { q.push(format!("after={after}")); }
        if let Some(n) = page.limit { q.push(format!("limit={n}")); }
        let target = with_query("/-/changes", &q);
        let resp = self.request("GET", &target, vec![("Accept".into(), "application/jsonl".into())], vec![]).await?;
        if is_unoffered(&resp) { return not_implemented(); }
        if resp.status != 200 { return Err(error_from(resp.status, &resp.body, &scopeless())); }
        let media = resp.header_value("content-type").unwrap_or("").split(';').next().unwrap_or("");
        if !media.trim().eq_ignore_ascii_case(crate::wire::JSONL_MEDIA_TYPE) {
            return Err(p::BdpError::Backend("expected application/jsonl for changes".into()));
        }
        let mut events = Vec::new();
        let mut last = after;
        for line in resp.body.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
            let (ordinal, event) = crate::wire::decode_change(line)?;
            if ordinal <= last || page.limit.is_some_and(|n| events.len() >= n as usize) {
                return Err(p::BdpError::Backend("invalid change ordinal or excess events".into()));
            }
            last = ordinal;
            events.push(event);
        }
        let mut result = p::BdpResult::ok(events);
        result.protocol.cursor = Some(p::Cursor(bytes::Bytes::from(last.to_string())));
        Ok(result)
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
        page.positive_limit()?;
        if page.from.is_some() {
            return Err(no_ordinal_start("revisions"));
        }
        let base = format!("{}/-/revisions", id_target(&resource.id.0));
        let target = with_query(&base, &resource_query(&page)?);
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
        self.call_with_body(operation, request, &mut None).await
    }
}

// Only the unterminated final record can settle a JSONL Call. Buffer items
// until then so a missing Reply cannot be mistaken for a successful result.
fn decode_call_lines(bytes: &[u8]) -> Result<Vec<u8>, p::BdpError> {
    use serde_json::Value;
    let invalid = || p::BdpError::Backend("invalid or incomplete JSONL Call Reply".into());
    let mut lines = bytes.split(|b| *b == b'\n');
    let mut reply: Value = serde_json::from_slice(lines.next_back().ok_or_else(invalid)?)
        .map_err(|_| invalid())?;
    let items = lines.map(serde_json::from_slice).collect::<Result<Vec<Value>, _>>()
        .map_err(|_| invalid())?;
    if !reply["callId"].is_string() || !reply["cause"].is_string() || !reply["outcome"]["kind"].is_string() {
        return Err(invalid());
    }
    if reply["outcome"]["kind"] == "success" {
        if reply.pointer("/outcome/value") != Some(&Value::Null) { return Err(invalid()); }
        reply["outcome"]["value"] = Value::Array(items);
    }
    serde_json::to_vec(&reply).map_err(|_| invalid())
}

impl RemoteScope {
    /// Call once, retaining the peer's JSON for lossless CLI rendering even
    /// when the typed result is a Problem or an unknown open-union arm.
    pub async fn call_with_body(
        &self,
        operation: &p::ResourceId,
        request: p::Request,
        document: &mut Option<serde_json::Value>,
    ) -> Result<p::BdpResult<p::CallReply>, p::BdpError> {
        *document = None;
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
        let mut resp = self.request("POST", &target, headers, request.0 .0.to_vec()).await?;
        if resp.header_value("content-type").is_some_and(|v| v.split(';').next() == Some("application/jsonl")) {
            resp.body = decode_call_lines(&resp.body)?;
        } else if resp.status == 200 && matches!(self.output, Some(OutputFormat::Jsonl | OutputFormat::Markdown)) {
            return Err(p::BdpError::Backend("Call did not honor the requested output mode".into()));
        }
        let parsed = serde_json::from_slice(&resp.body);
        if is_unoffered(&resp) {
            *document = parsed.ok();
            return not_implemented();
        }
        let body = document.insert(parsed.map_err(|e| {
            p::BdpError::Backend(format!("call answered http {} with a non-JSON body: {e}", resp.status))
        })?);
        let raw = |v: &serde_json::Value| p::RawJson(bytes::Bytes::from(serde_json::to_vec(v).unwrap_or_default()));
        let Some(outcome) = body.get("outcome") else {
            // No `Outcome`: a pre-dispatch Problem. Kept whole, at its status.
            return Err(upstream_from(resp.status, body));
        };
        let kind = outcome.get("kind").and_then(serde_json::Value::as_str).unwrap_or_default();
        let null = serde_json::Value::Null;
        let settled = match kind {
            "success" => {
                let value = outcome.get("value").ok_or_else(|| {
                    p::BdpError::Backend("malformed call reply: success is missing value".into())
                })?;
                p::Outcome::Ok(p::CallValue::Reply(p::Reply(raw(value))))
            }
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

fn first_window(
    op: &str,
    resp: &crate::http::HttpResponse,
) -> Result<p::BdpResult<Vec<p::Resource>>, p::BdpError> {
    let page: crate::wire::WirePage<WireRep> = serde_json::from_slice(&resp.body)
        .map_err(|e| p::BdpError::Backend(format!("bad {op} response: {e}")))?;
    // A peer chooses the token syntax. Return its exact bytes on the same read.
    let next = page.cursor.map(|s| p::Cursor(bytes::Bytes::from(s)));
    let mut res = p::BdpResult::ok(page.items.iter().map(|w| w.to_trait()).collect::<Vec<_>>());
    res.protocol = crate::wire::protocol_from_headers(resp);
    res.protocol.head = Some(next.is_none());
    res.protocol.cursor = next;
    Ok(res)
}

fn no_ordinal_start(op: &str) -> p::BdpError {
    p::BdpError::InvalidParameter {
        param: "from".into(),
        detail: format!("{op} resumes only by cursor"),
    }
}

fn resource_query(page: &p::Page) -> Result<Vec<String>, p::BdpError> {
    let mut q = Vec::new();
    if let Some(c) = &page.after {
        let token = std::str::from_utf8(&c.0).map_err(|_| p::BdpError::InvalidParameter {
            param: "after".into(), detail: "expected an opaque string cursor".into(),
        })?;
        q.push(format!("after={}", pct_encode(token)));
    }
    if let Some(n) = page.limit { q.push(format!("limit={n}")); }
    Ok(q)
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
    fn resource_cursor_round_trips_non_base64_tokens() {
        let response = crate::http::HttpResponse::json(200, br#"{"items":[],"cursor":"x/y+z="}"#.to_vec());
        let page = first_window("enumerate", &response).unwrap();
        let q = resource_query(&p::Page { after: page.protocol.cursor, ..Default::default() }).unwrap();
        assert_eq!(crate::http::parse_query(&q.join("&"))["after"], "x/y+z=");
    }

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
