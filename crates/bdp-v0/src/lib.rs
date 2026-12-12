//! `rust:v0:<url>` — a BDP scope that answers `call` by tunnelling to a vanilla `bd serve`.
//!
//! The v0 bridge (plan: donnabox/bdp-rs `docs/plans/2026-12-06-v0-bridge-service.md`, speclet
//! `docs/bridge/01-bdp-rust-v0-scope.md`). The mapping is MECHANICAL on purpose — every choice is
//! read off bd's own OpenAPI, and anything the mapping cannot express is filed as a `bdpbridge`
//! issue on gastownhall/bdp rather than papered over here.
//!
//! * Addressing: `call /sys/packages/asbuilt/<operationId>` (gastownhall/bdp#727). An unknown operation, and `watchEvents` (the one
//!   streaming operation), are a PRE-dispatch `404` with no `Outcome`.
//! * S2, arguments → HTTP: [`translate`]. Each `Request.arguments` name is looked up in the
//!   operation's row; a path parameter fills the template (escaped as ONE segment), a query or
//!   header parameter goes there (an array parameter repeated), a body member goes into the JSON
//!   body.
//! * S3, HTTP → `Outcome`: [`settle`]. 2xx → `success` with the JSON body; a 409 whose `code` is
//!   one the operation declares under 409 `x-bd-codes` → `failure` with the v0 problem verbatim;
//!   anything else → `fault`, a Core code chosen by status ([`fault_code`]) with the v0 problem
//!   verbatim as the extension member `v0`.

use bytes::Bytes;

use bdp_primitives::{
    BdpError, BdpResult, BdpScope, CallCaps, CallReply, CallValue, IdModel, OperationDecl, Outcome, ParameterDecl,
    PrimitiveCapabilities, RawJson, Refusal, Reply, Request, Resource, ResourceId, RevisionModel,
    ScopeCapabilities, Selector,
};

mod table;
pub use table::OPERATIONS;

// ---- S1: the table's row types (rows themselves are generated into `table.rs`) ----------------

/// Where an argument of this name goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loc {
    Path,
    Query,
    Header,
    /// A top-level member of the operation's JSON request body.
    Body,
}

/// Whether the spec types the value as an array. Only query and header use it (an array is sent
/// repeated); a body member's value is passed through as whatever JSON the caller sent, so an
/// object member is `Scalar` here — one JSON value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Scalar,
    Array,
}

#[derive(Clone, Copy, Debug)]
pub struct Param {
    pub name: &'static str,
    pub loc: Loc,
    pub shape: Shape,
}

/// One declared response status and its `x-bd-codes` (empty where the spec lists none).
#[derive(Clone, Copy, Debug)]
pub struct Resp {
    pub status: u16,
    pub codes: &'static [&'static str],
}

/// One v0 operation, generated from the spec.
#[derive(Clone, Copy, Debug)]
pub struct Op {
    pub operation_id: &'static str,
    pub method: &'static str,
    pub path: &'static str,
    /// The operation declares an `application/json` request body.
    pub has_body: bool,
    /// The success body is `text/event-stream` — `watchEvents`, which this bridge refuses.
    pub streaming: bool,
    pub params: &'static [Param],
    pub responses: &'static [Resp],
}

impl Op {
    pub fn param(&self, name: &str) -> Option<&'static Param> {
        self.params.iter().find(|p| p.name == name)
    }
    /// The codes this operation declares for `status`.
    pub fn codes(&self, status: u16) -> &'static [&'static str] {
        self.responses.iter().find(|r| r.status == status).map(|r| r.codes).unwrap_or(&[])
    }
}

/// The operation path prefix: `call /sys/packages/asbuilt/<operationId>`. Package operations are
/// called at their `/sys/packages/<binding>/<name>` address (Donna's ruling, gastownhall/bdp#727);
/// `asbuilt` is the binding for bd's as-built v0 operations. The old `v0/` prefix is not kept.
pub const OP_PREFIX: &str = "sys/packages/asbuilt/";

/// Resolve `sys/packages/asbuilt/<operationId>` to its row. `None` for an unknown name, a missing prefix, and the
/// streaming operation, all of which are the same pre-dispatch 404 to a caller.
pub fn lookup(op_path: &str) -> Option<&'static Op> {
    let id = op_path.trim_start_matches('/').strip_prefix(OP_PREFIX)?;
    OPERATIONS.iter().find(|o| o.operation_id == id && !o.streaming)
}

// ---- S2: arguments → HTTP ------------------------------------------------------------------

/// A v0 HTTP request, built but not sent. `path_and_query` is relative to the base URL.
#[derive(Clone, Debug, PartialEq)]
pub struct V0Request {
    pub method: &'static str,
    pub path_and_query: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<serde_json::Value>,
}

fn bad(param: &str, detail: impl Into<String>) -> BdpError {
    BdpError::InvalidParameter { param: param.to_string(), detail: detail.into() }
}

/// RFC 3986 percent-encoding of everything outside `unreserved`. Used for a path segment and for
/// query names and values alike, so a `/`, `?`, `#`, `:` or `%` in a value never changes the URL's
/// structure.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// A JSON value as the text of a path segment, query value or header. Strings go as they are;
/// numbers and booleans in their JSON spelling. `null`, an array where a scalar is wanted, and an
/// object have no spelling here and are refused.
fn scalar_text(name: &str, v: &serde_json::Value) -> Result<String, BdpError> {
    match v {
        serde_json::Value::String(s) => Ok(s.clone()),
        serde_json::Value::Number(n) => Ok(n.to_string()),
        serde_json::Value::Bool(b) => Ok(b.to_string()),
        other => Err(bad(name, format!("a {} has no spelling outside the JSON body", json_kind(other)))),
    }
}

fn json_kind(v: &serde_json::Value) -> &'static str {
    match v {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "boolean",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

/// S2. Build the v0 request for `op` from `call` arguments (core.lumen#Request's
/// `[ { name, value } ]`).
///
/// Every failure here is a PRE-dispatch `invalid-parameter`: the request never reaches bd.
/// * a name the operation does not declare (bd's bodies are `additionalProperties: false`, and an
///   operation with no body has nowhere else to put it);
/// * a path parameter missing, or a scalar parameter given twice;
/// * a value with no text spelling in a path, query or header position.
pub fn translate(op: &Op, arguments: &[(String, serde_json::Value)]) -> Result<V0Request, BdpError> {
    let mut path_vals: Vec<(&str, String)> = Vec::new();
    let mut query: Vec<(&str, String)> = Vec::new();
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut body = serde_json::Map::new();
    let mut seen: Vec<&str> = Vec::new();

    for (name, value) in arguments {
        let Some(param) = op.param(name) else {
            return Err(bad(name, format!("v0 operation `{}` declares no argument of this name", op.operation_id)));
        };
        let repeatable = param.shape == Shape::Array && matches!(param.loc, Loc::Query | Loc::Header);
        if seen.contains(&param.name) && !repeatable {
            return Err(bad(name, "given more than once"));
        }
        seen.push(param.name);
        match param.loc {
            Loc::Path => path_vals.push((param.name, scalar_text(name, value)?)),
            Loc::Query | Loc::Header => {
                let texts = match (param.shape, value) {
                    (Shape::Array, serde_json::Value::Array(items)) => {
                        items.iter().map(|v| scalar_text(name, v)).collect::<Result<Vec<_>, _>>()?
                    }
                    _ => vec![scalar_text(name, value)?],
                };
                for t in texts {
                    if param.loc == Loc::Query {
                        query.push((param.name, t));
                    } else {
                        headers.push((param.name.to_string(), t));
                    }
                }
            }
            Loc::Body => {
                body.insert(param.name.to_string(), value.clone());
            }
        }
    }

    // Fill the template. A `{name}` is replaced by its value escaped as ONE segment; the literal
    // text around it (`/v0/beads/issues/`, `:claim`) is kept as written.
    let mut path = String::with_capacity(op.path.len());
    let mut rest = op.path;
    while let Some(open) = rest.find('{') {
        let close = rest[open..].find('}').map(|i| open + i).expect("a template brace closes");
        let name = &rest[open + 1..close];
        let val = path_vals
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| v)
            .ok_or_else(|| bad(name, "required path argument missing"))?;
        path.push_str(&rest[..open]);
        path.push_str(&escape(val));
        rest = &rest[close + 1..];
    }
    path.push_str(rest);
    if !query.is_empty() {
        let q: Vec<String> = query.iter().map(|(k, v)| format!("{}={}", escape(k), escape(v))).collect();
        path.push('?');
        path.push_str(&q.join("&"));
    }

    Ok(V0Request {
        method: op.method,
        path_and_query: path,
        headers,
        // Every body-declaring operation is sent a body, `{}` when no member was given, so bd's
        // own validation answers a missing required member rather than this bridge guessing.
        body: op.has_body.then_some(serde_json::Value::Object(body)),
    })
}

/// The `arguments` of a `call` Request, in order. A malformed Request is a pre-dispatch
/// `malformed-request`; `async: true` is refused `invalid-parameter`, since this scope advertises
/// `CallCaps { async: false }`.
pub fn parse_request(request: &Request) -> Result<Vec<(String, serde_json::Value)>, BdpError> {
    let v: serde_json::Value = serde_json::from_slice(&request.0 .0)
        .map_err(|e| BdpError::Unprocessable(format!("call Request is not JSON: {e}")))?;
    if v.get("async").and_then(serde_json::Value::as_bool) == Some(true) {
        return Err(bad("async", "this service has no asynchronous call"));
    }
    let args = match v.get("arguments") {
        None | Some(serde_json::Value::Null) => return Ok(Vec::new()),
        Some(serde_json::Value::Array(a)) => a,
        Some(_) => return Err(BdpError::Unprocessable("Request.arguments is not an array".into())),
    };
    args.iter()
        .map(|a| {
            let name = a
                .get("name")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| BdpError::Unprocessable("an argument has no string `name`".into()))?;
            Ok((name.to_string(), a.get("value").cloned().unwrap_or(serde_json::Value::Null)))
        })
        .collect()
}

// ---- S3: HTTP → Outcome --------------------------------------------------------------------

/// The extension member a tunnelled v0 problem rides under in a `fault`: `Upstream.extensions`
/// is `{"v0": <the v0 problem verbatim>}`.
pub const V0_MEMBER: &str = "v0";

/// The Core `(status, code)` a v0 fault at `v0_status` becomes — closest Core code by status.
///
/// Only CORE codes appear here; `bdp-protocol`'s fault census calls this for every status
/// 100..=599 and checks each answer against the register, so a new row cannot slip a non-Core
/// code through. The table is recorded on gastownhall/bdp#672 (question 2) and is provisional.
///
/// | v0 status | v0 codes at c9d5848a9 | BDP status, Core code |
/// |---|---|---|
/// | 400 | invalid_argument, invalid_cursor | 400 `invalid-parameter` |
/// | 401 | unauthenticated | 401 `unauthenticated` |
/// | 403 | — | 403 `forbidden` |
/// | 404 | not_found | 404 `resource-not-found` |
/// | 405 | — | 405 `capability-not-supported` |
/// | 409 (code NOT declared for the op) | — | 409 `identity-taken` (Core's only 409) |
/// | 410 | idempotency_expired, events_journal_truncated | 410 `cursor-expired` |
/// | 412 | — | 412 `precondition-failed` |
/// | 413 | — | 413 `request-too-large` |
/// | 429 | — | 429 `rate-limited` |
/// | any other 4xx | — | 400 `malformed-request` |
/// | 5xx, and anything not 2xx/4xx | internal, busy, db_unavailable, events_watch_saturated | 503 `temporarily-unavailable` (the off-surface convention `Backend` already uses) |
pub fn fault_code(v0_status: u16) -> (u16, &'static str) {
    match v0_status {
        400 => (400, "invalid-parameter"),
        401 => (401, "unauthenticated"),
        403 => (403, "forbidden"),
        404 => (404, "resource-not-found"),
        405 => (405, "capability-not-supported"),
        409 => (409, "identity-taken"),
        410 => (410, "cursor-expired"),
        412 => (412, "precondition-failed"),
        413 => (413, "request-too-large"),
        429 => (429, "rate-limited"),
        402..=499 => (400, "malformed-request"),
        _ => (503, "temporarily-unavailable"),
    }
}

/// S3. Settle one v0 response for `op`.
pub fn settle(op: &Op, status: u16, body: &[u8]) -> Outcome<CallValue, Refusal> {
    let parsed: Option<serde_json::Value> = serde_json::from_slice(body).ok();
    if (200..300).contains(&status) {
        if parsed.is_some() {
            return Outcome::Ok(CallValue::Reply(Reply(RawJson(Bytes::copy_from_slice(body)))));
        }
        // A 2xx that is not JSON breaks the spec's own contract for every non-streaming
        // operation; it is bd's fault, not the caller's.
        let payload = serde_json::Value::String(String::from_utf8_lossy(body).into_owned());
        return Outcome::Fault(upstream(status.max(500), "v0 success body is not JSON", &payload));
    }
    let payload = parsed.unwrap_or_else(|| serde_json::Value::String(String::from_utf8_lossy(body).into_owned()));
    if status == 409 {
        if let Some(code) = payload.get("code").and_then(serde_json::Value::as_str) {
            if op.codes(409).contains(&code) {
                return Outcome::Refused(Refusal(RawJson(Bytes::copy_from_slice(body))));
            }
        }
    }
    let title = payload.get("title").and_then(serde_json::Value::as_str).unwrap_or("v0 fault").to_string();
    Outcome::Fault(upstream(status, &title, &payload))
}

/// A `fault` for a v0 response at `v0_status`, the v0 problem carried verbatim under `v0`.
fn upstream(v0_status: u16, title: &str, payload: &serde_json::Value) -> BdpError {
    let (status, code) = fault_code(v0_status);
    let detail = payload.get("detail").and_then(serde_json::Value::as_str).map(str::to_string);
    BdpError::Upstream {
        status,
        code,
        title: title.to_string(),
        detail,
        extensions: RawJson(Bytes::from(
            serde_json::to_vec(&serde_json::json!({ V0_MEMBER: payload })).unwrap_or_default(),
        )),
    }
}

// ---- reflection: the table as core.lumen#Operation descriptors -------------------------------

/// The BeadSchema wire form for "any value": the table records no parameter types (the typed
/// schemas come later from the OpenAPI → Lumen translator), so `JsonType { jsonSchema: Inline
/// { text: "{}" } }` — the empty JSON Schema, which every value satisfies — is the one arm that
/// claims nothing false (core.lumen#BeadSchema at gastownhall/bdp#653). No v0 parameter is a
/// `ref<T>`, so none uses the `Ref` arm.
const ANY_SCHEMA: &str = r#"{"kind":"json-type","jsonSchema":{"kind":"inline","text":"{}"}}"#;
const ANY_ARRAY_SCHEMA: &str =
    r#"{"kind":"array","element":{"kind":"json-type","jsonSchema":{"kind":"inline","text":"{}"}}}"#;

/// The `packageAuthority` of every v0 operation: bd's v0 API, named by its defining document — the
/// OpenAPI file in gastownhall/beads — pinned at the vendored commit (`spec/PIN`). The URL is the
/// stable identity; `rev` moves when the spec is re-vendored. Recorded on gastownhall/bdp#687.
pub const V0_AUTHORITY_URL: &str =
    "https://github.com/gastownhall/beads/blob/main/internal/httpapi/spec/openapi.v0.yaml";
/// The vendored commit, as in `spec/PIN`.
pub const V0_AUTHORITY_REV: &str = "c9d5848a9";

/// Every operation `call` answers, as an `Operation` member bead (gastownhall/bdp#653 shape).
///
/// * identity: `packageAuthority` [`V0_AUTHORITY_URL`]@[`V0_AUTHORITY_REV`], `memberName` the bare
///   `operationId` (`getIssue`) — NO call prefix; that prefix is this scope's CALL address
///   (`call /sys/packages/asbuilt/getIssue`).
/// * the streaming `watchEvents` is LEFT OUT, because `call` refuses it (pre-dispatch 404,
///   [`lookup`]) and listing an operation that cannot be called would be false.
/// * parameters by their spec name, in table order. `required: true` only for a PATH parameter
///   (OpenAPI makes every path parameter required); every other is unstated — the table does not
///   carry `required`, and absent is the spec's "unknown".
/// * `safe: true` for a GET (HTTP's safe method, which is what bd's spec declares by choosing it);
///   nothing else is claimed. `async: "no"` — this scope is sync-only.
///
/// Built from the static table alone: no request ever reaches bd.
pub fn operation_decls() -> Vec<OperationDecl> {
    OPERATIONS
        .iter()
        .filter(|o| !o.streaming)
        .map(|o| OperationDecl {
            package_authority: Some(ResourceId {
                scope: bdp_primitives::Scope::Web,
                id: bdp_primitives::Id(V0_AUTHORITY_URL.into()),
                rev: Some(bdp_primitives::Rev(V0_AUTHORITY_REV.into())),
            }),
            member_name: o.operation_id.to_string(),
            parameters: o
                .params
                .iter()
                .map(|p| ParameterDecl {
                    name: p.name.to_string(),
                    ty: RawJson(Bytes::from_static(match p.shape {
                        Shape::Scalar => ANY_SCHEMA.as_bytes(),
                        Shape::Array => ANY_ARRAY_SCHEMA.as_bytes(),
                    })),
                    required: (p.loc == Loc::Path).then_some(true),
                    ..Default::default()
                })
                .collect(),
            pure: None,
            safe: (o.method == "GET").then_some(true),
            address: Some(format!("{OP_PREFIX}{}", o.operation_id)),
            ..Default::default()
        })
        .collect()
}

// ---- S4: the scope ---------------------------------------------------------------------------

/// A call-only scope over a `bd serve` at `base` (e.g. `http://127.0.0.1:54321`).
pub struct V0Scope {
    base: String,
    http: reqwest::Client,
    token: Option<String>,
}

/// An optional bearer token for bd, from the environment. Absent by default: the bridge's
/// reference deployment is a loopback `bd serve`.
pub const TOKEN_ENV: &str = "BDP_V0_TOKEN";

impl V0Scope {
    pub fn new(base: &str) -> Result<Self, BdpError> {
        let base = base.trim_end_matches('/').to_string();
        if !(base.starts_with("http://") || base.starts_with("https://")) {
            return Err(BdpError::Unprocessable(format!(
                "rust:v0: needs a bd serve base URL, e.g. rust:v0:http://127.0.0.1:54321 (got `{base}`)"
            )));
        }
        let http = reqwest::Client::builder()
            // A redirect is answered by `settle` like any other non-2xx, never followed.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| BdpError::Backend(format!("http client: {e}")))?;
        Ok(Self { base, http, token: std::env::var(TOKEN_ENV).ok().filter(|t| !t.is_empty()) })
    }

    /// One round trip: send `req`, return (status, body bytes).
    pub async fn send(&self, req: &V0Request) -> Result<(u16, Bytes), BdpError> {
        let method = reqwest::Method::from_bytes(req.method.as_bytes()).expect("table methods are valid");
        let mut rb = self.http.request(method, format!("{}{}", self.base, req.path_and_query));
        rb = rb.header("Accept", "application/json");
        for (k, v) in &req.headers {
            rb = rb.header(k.as_str(), v.as_str());
        }
        if let Some(t) = &self.token {
            rb = rb.header("Authorization", format!("Bearer {t}"));
        }
        if let Some(b) = &req.body {
            rb = rb
                .header("Content-Type", "application/json")
                .body(serde_json::to_vec(b).unwrap_or_default());
        }
        let resp = rb.send().await.map_err(|e| BdpError::Backend(format!("v0 request failed: {e}")))?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(|e| BdpError::Backend(format!("v0 response body: {e}")))?;
        Ok((status, body))
    }
}

impl BdpScope for V0Scope {
    fn capabilities(&self) -> Vec<PrimitiveCapabilities> {
        vec![PrimitiveCapabilities::Call(CallCaps {})]
    }

    /// REQUIRED with no default, so a call-only scope must still answer. It hosts no resources:
    /// no storage class, and the weakest revision and id models (gastownhall/bdp bdpbridge issue
    /// on call-only scopes).
    fn scope_capabilities(&self) -> ScopeCapabilities {
        ScopeCapabilities {
            storage_classes: vec![],
            revision_model: RevisionModel::Unversioned,
            id_model: IdModel::Reusable,
            aliases: None,
            body_form_spill: false,
        }
    }

    async fn get(&self, _r: &ResourceId, _selector: Option<&Selector>) -> Result<BdpResult<Resource>, BdpError> {
        Ok(BdpResult::not_implemented())
    }

    async fn call(&self, operation: &ResourceId, request: Request)
        -> Result<BdpResult<CallReply>, BdpError> {
        let op = lookup(&operation.id.0).ok_or_else(|| BdpError::NotFound(operation.clone()))?;
        let args = parse_request(&request)?;
        let req = translate(op, &args)?;
        // A transport failure happens AFTER dispatch (the operation was entered and could not
        // reach its service), so it is a `fault`, not a bare Problem.
        let outcome = match self.send(&req).await {
            Ok((status, body)) => settle(op, status, &body),
            Err(e) => Outcome::Fault(e),
        };
        // The v0 wire carries no BDP correlation, so none to report; the binding mints it.
        Ok(BdpResult::ok(CallReply::bare(outcome)))
    }

    fn operations(&self) -> Vec<OperationDecl> {
        operation_decls()
    }
}
