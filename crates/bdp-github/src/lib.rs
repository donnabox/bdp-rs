//! `rust:github:<owner>/<repo>` — a BDP head over GitHub's REST Issues API (version
//! `2022-11-28`, the `/repos/{owner}/{repo}/issues…` cluster). The hand-authored surface oracle is
//! `docs/heads/github-issues/issues.lumen.md`; this crate implements exactly its §1–§3.
//!
//! The scope is ONE repository. The BDP resource id within it is the per-repo issue `number`
//! (never the global `id`/`node_id`, which ride inside the body). The primitives map so:
//!
//! * `get`    → `GET  /repos/{o}/{r}/issues/{number}`
//! * `list`   → `GET  /repos/{o}/{r}/issues`  (Link-header pagination; PR rows are surfaced, not an error)
//! * `create` → `POST /repos/{o}/{r}/issues`  (server-allocated id = the minted `number`)
//! * `patch`  → `PATCH /repos/{o}/{r}/issues/{number}`  (also carries close/reopen via `state`)
//! * `delete` → LOWERS TO A CLOSE: `PATCH state=closed`. There is NO hard delete on this API, so the
//!   close is REVERSIBLE (reopen) and the retired resource is NOT a tombstone.
//! * `call github/<operationId>` → `createComment`, `listComments`, `addLabels`, `lockIssue` — the
//!   oracle's `/// bdp: call github/<op>` rows, the only ones `call` resolves.
//!
//! GitHub exposes no optimistic-concurrency token on an issue, so `ifRevision`/`precondition` are
//! NOT expressible: every write is last-write-wins, and the guarded-write capabilities are
//! advertised off. A GitHub error body is `{message, errors?, documentation_url}` (NOT RFC 9457);
//! because this scope FRONTS an external service, every error surfaces as [`BdpError::Upstream`],
//! carrying `message` as the title and the whole body verbatim under `extensions.github` — the same
//! shape `bdp-v0` uses, and the reason that choice is uniform here is recorded at [`fault_code`].
//!
//! No live GitHub call is made at build or test time; the bearer token is read from the environment
//! ([`TOKEN_ENV`]/[`TOKEN_ENV_FALLBACK`]) at construction only, and is OPTIONAL — absent means
//! unauthenticated (public repos read; writes 401).
//!
//! CALL ADDRESSING IS FROZEN to `bdp-v0`'s current convention (`call github/<op>`; the CRUD
//! primitives at their own paths). The `/sys/packages/<binding>/<memberName>` ruling
//! (gastownhall/bdp#728) is pending and is NOT implemented here.

use bytes::Bytes;

use bdp_primitives::{
    reject_unsupported_selector, BdpError, BdpResult, BdpScope, CallCaps, CallValue, CreateBody,
    CreateCaps, Cursor, DeleteCaps, Filter, GetCaps, Guards, Id, IdModel, JsonPatch, Kind, ListCaps,
    OperationDecl, Outcome, Page, ParameterDecl, PatchCaps, PrimitiveCapabilities, ProtocolMeta,
    RawJson, Refusal, Reply, Rep, Request, RequestedId, Resource, ResourceId, RevisionModel, Scope,
    ScopeCapabilities, SelectorSite, Selector, StorageClass, Timestamp,
};

mod table;
pub use table::OPERATIONS;

// ---- the table's row types (rows themselves live in `table.rs`) --------------------------------

/// Where an argument of this name goes in the HTTP request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loc {
    Path,
    Query,
    /// A top-level member of the operation's JSON request body.
    Body,
}

/// Whether the oracle types the value as an array. Only query and body use it (a query array is
/// sent repeated; a body array passes through as a JSON array).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Scalar,
    Array,
}

/// Which BDP surface an operation backs. `Call` rows are the only ones `call github/<op>` resolves;
/// the rest are reached through their named primitive. `delete` has no row of its own — it lowers
/// to `updateIssue` (`Patch`) with `state=closed`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bdp {
    Get,
    List,
    Create,
    Patch,
    Call,
}

#[derive(Clone, Copy, Debug)]
pub struct Param {
    pub name: &'static str,
    pub loc: Loc,
    pub shape: Shape,
}

/// One GitHub Issues operation, hand-authored from the oracle.
#[derive(Clone, Copy, Debug)]
pub struct Op {
    pub operation_id: &'static str,
    pub method: &'static str,
    /// The endpoint template. `{owner}`/`{repo}` are filled from the scope; `{issue_number}` from a
    /// path argument.
    pub path: &'static str,
    /// The operation declares an `application/json` request body.
    pub has_body: bool,
    pub bdp: Bdp,
    pub params: &'static [Param],
}

impl Op {
    pub fn param(&self, name: &str) -> Option<&'static Param> {
        self.params.iter().find(|p| p.name == name)
    }
}

/// The operation path prefix: `call github/<operationId>`.
pub const OP_PREFIX: &str = "github/";

/// Resolve `github/<operationId>` to its row, FOR `call` ONLY — so it resolves the four
/// `Bdp::Call` rows and `None` for everything else, including `github/getIssue` (which is the `get`
/// primitive, not a callable). A `None` here is the same pre-dispatch 404 to a caller as an unknown
/// name.
pub fn lookup_call(op_path: &str) -> Option<&'static Op> {
    let id = op_path.trim_start_matches('/').strip_prefix(OP_PREFIX)?;
    OPERATIONS.iter().find(|o| o.operation_id == id && o.bdp == Bdp::Call)
}

/// Resolve an operation by its bare `operationId`, across ALL eight rows. Used to reach the CRUD
/// rows (`getIssue`, …) that back the primitives.
pub fn op(operation_id: &str) -> Option<&'static Op> {
    OPERATIONS.iter().find(|o| o.operation_id == operation_id)
}

// ---- request building --------------------------------------------------------------------------

/// A GitHub HTTP request, built but not sent. `path_and_query` is relative to the base URL.
#[derive(Clone, Debug, PartialEq)]
pub struct GithubRequest {
    pub method: &'static str,
    pub path_and_query: String,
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

/// A JSON value as the text of a path segment or query value. Strings go as they are; numbers and
/// booleans in their JSON spelling. `null`, an array where a scalar is wanted, and an object have no
/// spelling here and are refused.
fn scalar_text(name: &str, v: &serde_json::Value) -> Result<String, BdpError> {
    match v {
        serde_json::Value::String(s) => Ok(s.clone()),
        serde_json::Value::Number(n) => Ok(n.to_string()),
        serde_json::Value::Bool(b) => Ok(b.to_string()),
        other => Err(bad(name, format!("a {} has no spelling outside the JSON body", json_kind(other)))),
    }
}

/// Build the GitHub request for `op` from `(owner, repo)` and the call `arguments`.
///
/// `{owner}`/`{repo}` come from the scope; every other `{name}` is a declared path argument.
/// A failure here is a PRE-dispatch `invalid-parameter`: the request never reaches GitHub —
/// a name the operation does not declare, a path argument missing, a scalar given twice, or a value
/// with no text spelling in a path or query position. A declared body is always sent (`{}` when no
/// member was given), so GitHub's own validation answers a missing required member.
pub fn build(
    op: &Op,
    owner: &str,
    repo: &str,
    arguments: &[(String, serde_json::Value)],
) -> Result<GithubRequest, BdpError> {
    let mut path_vals: Vec<(&str, String)> = Vec::new();
    let mut query: Vec<(&str, String)> = Vec::new();
    let mut body = serde_json::Map::new();
    let mut seen: Vec<&str> = Vec::new();

    for (name, value) in arguments {
        let Some(param) = op.param(name) else {
            return Err(bad(name, format!("github operation `{}` declares no argument of this name", op.operation_id)));
        };
        let repeatable = param.shape == Shape::Array && param.loc == Loc::Query;
        if seen.contains(&param.name) && !repeatable {
            return Err(bad(name, "given more than once"));
        }
        seen.push(param.name);
        match param.loc {
            Loc::Path => path_vals.push((param.name, scalar_text(name, value)?)),
            Loc::Query => {
                let texts = match (param.shape, value) {
                    (Shape::Array, serde_json::Value::Array(items)) => {
                        items.iter().map(|v| scalar_text(name, v)).collect::<Result<Vec<_>, _>>()?
                    }
                    _ => vec![scalar_text(name, value)?],
                };
                for t in texts {
                    query.push((param.name, t));
                }
            }
            Loc::Body => {
                body.insert(param.name.to_string(), value.clone());
            }
        }
    }

    // Fill the template. `{owner}`/`{repo}` are the scope's; any other `{name}` is a path argument.
    let mut path = String::with_capacity(op.path.len());
    let mut rest = op.path;
    while let Some(open) = rest.find('{') {
        let close = rest[open..].find('}').map(|i| open + i).expect("a template brace closes");
        let name = &rest[open + 1..close];
        let val: String = match name {
            "owner" => escape(owner),
            "repo" => escape(repo),
            _ => {
                let v = path_vals
                    .iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, v)| v)
                    .ok_or_else(|| bad(name, "required path argument missing"))?;
                escape(v)
            }
        };
        path.push_str(&rest[..open]);
        path.push_str(&val);
        rest = &rest[close + 1..];
    }
    path.push_str(rest);
    if !query.is_empty() {
        let q: Vec<String> = query.iter().map(|(k, v)| format!("{}={}", escape(k), escape(v))).collect();
        path.push('?');
        path.push_str(&q.join("&"));
    }

    Ok(GithubRequest {
        method: op.method,
        path_and_query: path,
        body: op.has_body.then_some(serde_json::Value::Object(body)),
    })
}

/// The `arguments` of a `call` Request, in order. A malformed Request is a pre-dispatch
/// `malformed-request`; `async: true` is refused `invalid-parameter`, since this scope advertises
/// `CallCaps { async_supported: false }`.
pub fn parse_request(request: &Request) -> Result<Vec<(String, serde_json::Value)>, BdpError> {
    let v: serde_json::Value = serde_json::from_slice(&request.0 .0)
        .map_err(|e| BdpError::Unprocessable(format!("call Request is not JSON: {e}")))?;
    if v.get("async").and_then(serde_json::Value::as_bool) == Some(true) {
        return Err(bad("async", "this scope advertises CallCaps { async_supported: false }"));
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

// ---- JSON Patch → GitHub PATCH body ------------------------------------------------------------

/// The issue fields `patch` may address, each a `/body/<field>` path over the representation.
const PATCHABLE_FIELDS: [&str; 7] =
    ["title", "body", "state", "state_reason", "assignees", "milestone", "labels"];

/// Lower a root-addressed RFC 6902 patch to a GitHub `updateIssue` body.
///
/// The head's `body` IS the whole issue, so a `/body/<field>` op maps to the GitHub field
/// `<field>`. `add`/`replace` set the value; `remove` sets it to `null` (GitHub clears a field by
/// writing null / `[]`). Anything else — a non-`/body/` path, a nested path, an unknown field, an
/// unsupported op — is a pre-dispatch `invalid-parameter`, because no smaller request fixes it. An
/// empty patch is a no-op body (`{}`), which GitHub answers by returning the issue unchanged.
pub fn github_patch_body(patch: &JsonPatch) -> Result<serde_json::Value, BdpError> {
    let ops: serde_json::Value = serde_json::from_slice(&patch.0 .0)
        .map_err(|e| BdpError::Unprocessable(format!("patch is not JSON: {e}")))?;
    let serde_json::Value::Array(ops) = ops else {
        return Err(BdpError::Unprocessable("an RFC 6902 patch is a JSON array of operations".into()));
    };
    let mut out = serde_json::Map::new();
    for step in &ops {
        let op = step.get("op").and_then(serde_json::Value::as_str).ok_or_else(|| {
            bad("patch", "each patch operation needs a string `op`")
        })?;
        let path = step.get("path").and_then(serde_json::Value::as_str).ok_or_else(|| {
            bad("patch", "each patch operation needs a string `path`")
        })?;
        let field = path.strip_prefix("/body/").ok_or_else(|| {
            bad("patch", format!(
                "this head patches only `/body/<field>` paths (the issue is the body); `{path}` is \
                 outside it — `/type`, `/metadata/…` and the immutable envelope are not writable here"
            ))
        })?;
        if field.contains('/') {
            return Err(bad("patch", format!(
                "`{path}` is a nested path; this head sets whole issue fields only, so address one of {PATCHABLE_FIELDS:?}"
            )));
        }
        if !PATCHABLE_FIELDS.contains(&field) {
            return Err(bad("patch", format!(
                "`{field}` is not a writable issue field; this head accepts {PATCHABLE_FIELDS:?}"
            )));
        }
        let value = match op {
            "add" | "replace" => step.get("value").cloned().ok_or_else(|| {
                bad("patch", format!("the `{op}` of `{path}` needs a `value`"))
            })?,
            "remove" => serde_json::Value::Null,
            other => {
                return Err(bad("patch", format!(
                    "this head lowers `add`/`replace`/`remove` to a GitHub field write; `{other}` is \
                     not one of them"
                )))
            }
        };
        out.insert(field.to_string(), value);
    }
    Ok(serde_json::Value::Object(out))
}

// ---- GitHub error → BdpError -------------------------------------------------------------------

/// The extension member a tunnelled GitHub problem rides under in an [`BdpError::Upstream`]:
/// `extensions` is `{"github": <the GitHub error body verbatim>}`.
pub const GITHUB_MEMBER: &str = "github";

/// The Core `(status, code)` a GitHub error at `gh_status` becomes.
///
/// Every GitHub error surfaces as [`BdpError::Upstream`], for the same reasons `bdp-v0` chose it and
/// two reasons specific to this head:
///
/// * This scope FRONTS an external service, which is exactly what `Upstream` was added for — it
///   carries GitHub's own `{message, errors?, documentation_url}` verbatim under `extensions.github`
///   and keeps the upstream status, rather than flattening it into a Core variant that would drop
///   GitHub's `errors` array.
/// * `list` and `call` have no single `ResourceId` target, so a `NotFound`/`Erased` variant cannot
///   be built uniformly across the primitives; mapping only `get`/`patch`/`delete` to `NotFound`
///   would make the fault surface depend on WHICH primitive was entered. And `Erased` needs a `Rev`
///   GitHub does not mint, so a 410 cannot honestly become one. One uniform mapping avoids both.
///
/// The codes are Core D.9 literals (`bdp-protocol`'s `CORE_D9`), chosen by status; `temporarily-
/// unavailable` is the blessed 5xx convention. The upstream status is preserved on the `Upstream`
/// (so `caps`/exit-status mapping still see GitHub's 404/410/422), while the Core code is the
/// nearest fit.
pub fn fault_code(gh_status: u16) -> (u16, &'static str) {
    match gh_status {
        401 => (401, "unauthenticated"),
        403 => (403, "forbidden"),
        404 => (404, "resource-not-found"),
        410 => (410, "resource-erased"),
        422 => (422, "validation-failed"),
        429 => (429, "rate-limited"),
        400..=499 => (400, "malformed-request"),
        _ => (503, "temporarily-unavailable"),
    }
}

/// A `fault` for a GitHub response at `gh_status`, the GitHub problem carried verbatim under
/// `github`. A non-JSON body rides as a JSON string.
fn upstream(gh_status: u16, body: &[u8]) -> BdpError {
    let payload: serde_json::Value = serde_json::from_slice(body)
        .unwrap_or_else(|_| serde_json::Value::String(String::from_utf8_lossy(body).into_owned()));
    let (status, code) = fault_code(gh_status);
    let title = payload
        .get("message")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("github error")
        .to_string();
    let detail = payload
        .get("documentation_url")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    BdpError::Upstream {
        status,
        code,
        title,
        detail,
        extensions: RawJson(Bytes::from(
            serde_json::to_vec(&serde_json::json!({ GITHUB_MEMBER: payload })).unwrap_or_default(),
        )),
    }
}

// ---- response decoding -------------------------------------------------------------------------

/// The issue `type` path: a row carrying a `pull_request` member is a pull request surfaced through
/// the issues API (the oracle's PR discriminator), not a plain issue. Both are surfaced; the type
/// records which.
fn issue_kind(issue: &serde_json::Value) -> Kind {
    if issue.get("pull_request").is_some() {
        Kind("pull_request".into())
    } else {
        Kind("issue".into())
    }
}

/// Build the untyped [`Resource`] for one GitHub issue JSON.
///
/// The ANCHOR is the per-repo `number` — the whole issue (its `id`/`node_id` included) is the body,
/// and the resource id is `number` alone (the oracle's headline shape). A closed issue is NOT a
/// tombstone (`retired` stays absent): on this head a close is reversible, unlike a core delete.
pub fn resource_from_issue(issue: &serde_json::Value) -> Result<Resource, BdpError> {
    let number = issue
        .get("number")
        .and_then(serde_json::Value::as_i64)
        .ok_or_else(|| BdpError::Upstream {
            status: 502,
            code: "temporarily-unavailable",
            title: "github issue carries no `number`".into(),
            detail: None,
            extensions: RawJson(Bytes::from_static(b"{}")),
        })?;
    let created_at = issue
        .get("created_at")
        .and_then(serde_json::Value::as_str)
        .map(|s| Timestamp(s.into()));
    Ok(Rep {
        id: ResourceId::head(Scope::This, Id(number.to_string().into())),
        authority: None,
        r#type: issue_kind(issue),
        body: RawJson(Bytes::from(serde_json::to_vec(issue).unwrap_or_default())),
        metadata: None,
        provenance: None,
        created_at,
        storage_class: Some(StorageClass::Durable),
        retired: None,
    })
}

/// Pull the next-page cursor out of a `Link` header, if it carries a `rel="next"`. The cursor is the
/// `page=` value of that URL as bytes — opaque to a caller, consumed back by [`GithubScope::list`]
/// as the `after` page number. GitHub's pagination is Link-header relative, never a body cursor.
pub fn next_page_cursor(link_header: &str) -> Option<Cursor> {
    for part in link_header.split(',') {
        let part = part.trim();
        if !part.contains("rel=\"next\"") {
            continue;
        }
        let url = part.split('<').nth(1)?.split('>').next()?;
        let query = url.split_once('?').map(|(_, q)| q).unwrap_or("");
        for kv in query.split('&') {
            if let Some(page) = kv.strip_prefix("page=") {
                return Some(Cursor(Bytes::from(page.to_string())));
            }
        }
    }
    None
}

// ---- the scope ---------------------------------------------------------------------------------

/// A BDP head over one GitHub repository's Issues API.
pub struct GithubScope {
    owner: String,
    repo: String,
    base: String,
    http: reqwest::Client,
    token: Option<String>,
}

/// GitHub's REST API base. Overridable only through [`GithubScope::with_parts`] (used by tests).
pub const DEFAULT_BASE: &str = "https://api.github.com";

/// The bearer token environment variable, checked first.
pub const TOKEN_ENV: &str = "BDP_GITHUB_TOKEN";
/// The fallback token environment variable, checked when [`TOKEN_ENV`] is absent or empty.
pub const TOKEN_ENV_FALLBACK: &str = "GITHUB_TOKEN";

/// The `packageAuthority` of every GitHub operation: the REST API, named by its defining document —
/// GitHub's published OpenAPI repository. The URL is the stable identity; `rev` is the API version
/// this head targets. (The oracle offered either the repo URL or the version string; the repo URL
/// is the authority and the version is its revision — recorded here so the choice is deliberate.)
pub const GITHUB_AUTHORITY_URL: &str = "https://github.com/github/rest-api-description";
/// The API version, as sent in `X-GitHub-Api-Version`.
pub const GITHUB_AUTHORITY_REV: &str = "2022-11-28";

impl GithubScope {
    /// Open a scope for `rust:github:<owner>/<repo>` — `spec` is the `<owner>/<repo>` tail (the
    /// `rust:github:` prefix is stripped by the caller). The token is read from the environment;
    /// absent means unauthenticated.
    pub fn new(spec: &str) -> Result<Self, BdpError> {
        let token = std::env::var(TOKEN_ENV)
            .ok()
            .filter(|t| !t.is_empty())
            .or_else(|| std::env::var(TOKEN_ENV_FALLBACK).ok().filter(|t| !t.is_empty()));
        let (owner, repo) = Self::parse_spec(spec)?;
        Self::with_parts(&owner, &repo, DEFAULT_BASE, token)
    }

    /// Split `<owner>/<repo>` — exactly one `/`, neither side empty, no deeper path.
    fn parse_spec(spec: &str) -> Result<(String, String), BdpError> {
        let (owner, repo) = spec.split_once('/').ok_or_else(|| {
            BdpError::Unprocessable(format!(
                "rust:github: needs <owner>/<repo>, e.g. rust:github:octocat/Hello-World (got `{spec}`)"
            ))
        })?;
        if owner.is_empty() || repo.is_empty() || repo.contains('/') {
            return Err(BdpError::Unprocessable(format!(
                "rust:github: needs <owner>/<repo> with one slash and both parts non-empty (got `{spec}`)"
            )));
        }
        Ok((owner.to_string(), repo.to_string()))
    }

    /// The explicit constructor — base URL and token given outright. `new` builds on it; tests point
    /// `base` at a loopback stub so no GitHub call is ever made.
    pub fn with_parts(owner: &str, repo: &str, base: &str, token: Option<String>) -> Result<Self, BdpError> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| BdpError::Backend(format!("http client: {e}")))?;
        Ok(Self {
            owner: owner.to_string(),
            repo: repo.to_string(),
            base: base.trim_end_matches('/').to_string(),
            http,
            token,
        })
    }

    /// One round trip: send `req`, return (status, the `Link` response header, body bytes).
    pub async fn send(&self, req: &GithubRequest) -> Result<(u16, Option<String>, Bytes), BdpError> {
        let method = reqwest::Method::from_bytes(req.method.as_bytes()).expect("table methods are valid");
        let mut rb = self
            .http
            .request(method, format!("{}{}", self.base, req.path_and_query))
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", GITHUB_AUTHORITY_REV)
            // GitHub rejects a request with no User-Agent. A generic, user-free name by design — no
            // user or project identity is ever transmitted.
            .header("User-Agent", "bdp-github");
        if let Some(t) = &self.token {
            rb = rb.header("Authorization", format!("Bearer {t}"));
        }
        if let Some(b) = &req.body {
            rb = rb
                .header("Content-Type", "application/json")
                .body(serde_json::to_vec(b).unwrap_or_default());
        }
        let resp = rb.send().await.map_err(|e| BdpError::Backend(format!("github request failed: {e}")))?;
        let status = resp.status().as_u16();
        let link = resp.headers().get("link").and_then(|v| v.to_str().ok()).map(str::to_string);
        let body = resp.bytes().await.map_err(|e| BdpError::Backend(format!("github response body: {e}")))?;
        Ok((status, link, body))
    }

    /// The issue number carried by a `ResourceId` — this head's anchor is the bare per-repo number.
    fn number_of(target: &ResourceId) -> String {
        target.id.0.to_string()
    }

    /// Refuse a write guard: GitHub issues expose no concurrency token, so `ifRevision` and
    /// `precondition` are not expressible (the headline gap). Advertised off, so a supplied guard is
    /// `400 invalid-parameter` — an advertised-false option governs behaviour.
    fn reject_guards(op: &str, guards: &Guards) -> Result<(), BdpError> {
        if guards.is_empty() {
            return Ok(());
        }
        Err(bad(
            "precondition",
            format!(
                "`{op}` on this head is last-write-wins: GitHub issues carry no revision/etag, so \
                 `ifRevision`/`precondition` are not expressible and are advertised off"
            ),
        ))
    }
}

impl BdpScope for GithubScope {
    fn capabilities(&self) -> Vec<PrimitiveCapabilities> {
        vec![
            PrimitiveCapabilities::Get(GetCaps { selector: false }),
            // GitHub caps `per_page` at 100; no BDP Filter conditions are translated to GitHub's own
            // query vocabulary in this initial slice (oracle §4), and no selector.
            PrimitiveCapabilities::List(ListCaps {
                conditions: vec![],
                selector: false,
                sort: false,
                max_limit: Some(100),
            }),
            // GitHub mints the issue number; a client cannot propose one.
            PrimitiveCapabilities::Create(CreateCaps {
                server_allocates_id: true,
                client_proposed_id: false,
                idempotency_key: false,
            }),
            // No guarded writes — there is no concurrency token to guard on.
            PrimitiveCapabilities::Patch(PatchCaps { if_match: false, precondition: false }),
            PrimitiveCapabilities::Delete(DeleteCaps { if_match: false, precondition: false }),
            PrimitiveCapabilities::Call(CallCaps { async_supported: false }),
        ]
    }

    /// Issues are durable. The scope mints no revisions (no etag/version on an issue), so it is
    /// `Unversioned`. Id model is `Reusable`: this head projects an existing system whose id
    /// allocation it does not control, so it states the weaker guarantee it can keep rather than
    /// claiming `Permanent` (the sanctioned choice for a projection — [[IdModel]]).
    fn scope_capabilities(&self) -> ScopeCapabilities {
        ScopeCapabilities {
            storage_classes: vec![StorageClass::Durable],
            revision_model: RevisionModel::Unversioned,
            id_model: IdModel::Reusable,
            aliases: None,
            body_form_spill: false,
        }
    }

    async fn get(&self, r: &ResourceId, selector: Option<&Selector>) -> Result<BdpResult<Resource>, BdpError> {
        reject_unsupported_selector(SelectorSite::Get, selector, &self.capabilities())?;
        let op = op("getIssue").expect("table has getIssue");
        let number = Self::number_of(r);
        let req = build(op, &self.owner, &self.repo, &[("issue_number".to_string(), serde_json::Value::String(number))])?;
        let (status, _link, body) = self.send(&req).await?;
        if (200..300).contains(&status) {
            let issue: serde_json::Value = serde_json::from_slice(&body)
                .map_err(|e| BdpError::Backend(format!("github issue is not JSON: {e}")))?;
            Ok(BdpResult::ok(resource_from_issue(&issue)?))
        } else {
            Err(upstream(status, &body))
        }
    }

    /// list — the open issues of the repo, paged. `limit` → `per_page` (GitHub caps it at 100);
    /// `after` → the Link-header `page` number carried back as a cursor; `from` is refused (snapshot
    /// read). A non-empty `Filter` is refused: this head advertises no `ListCaps.conditions`, so a
    /// BDP filter is not translated to GitHub's own query vocabulary in this initial slice (oracle
    /// §4) — an advertised-false option governs behaviour rather than being silently ignored.
    async fn list(&self, filter: &Filter, selector: Option<&Selector>, page: Page) -> Result<BdpResult<Vec<Resource>>, BdpError> {
        reject_unsupported_selector(SelectorSite::List, selector, &self.capabilities())?;
        page.reject_from("list")?;
        if !filter.0.is_empty() {
            return Err(bad(
                "where",
                "this head advertises no list conditions: GitHub's own query vocabulary (state, \
                 labels, sort, …) is not yet projected from a BDP Filter (oracle §4). It surfaces \
                 the repo's open issues; narrow with `call github/listIssues` once that is added",
            ));
        }
        let op = op("listIssues").expect("table has listIssues");
        let mut args: Vec<(String, serde_json::Value)> = Vec::new();
        if let Some(limit) = page.limit {
            args.push(("per_page".to_string(), serde_json::json!(limit)));
        }
        if let Some(Cursor(bytes)) = &page.after {
            let n = String::from_utf8_lossy(bytes).into_owned();
            args.push(("page".to_string(), serde_json::Value::String(n)));
        }
        let req = build(op, &self.owner, &self.repo, &args)?;
        let (status, link, body) = self.send(&req).await?;
        if !(200..300).contains(&status) {
            return Err(upstream(status, &body));
        }
        let rows: serde_json::Value = serde_json::from_slice(&body)
            .map_err(|e| BdpError::Backend(format!("github issue list is not JSON: {e}")))?;
        let serde_json::Value::Array(rows) = rows else {
            return Err(BdpError::Backend("github issue list is not a JSON array".into()));
        };
        // Every row — PRs (rows with a `pull_request` member) included — is surfaced, never dropped.
        let items = rows.iter().map(resource_from_issue).collect::<Result<Vec<_>, _>>()?;
        let cursor = link.as_deref().and_then(next_page_cursor);
        Ok(BdpResult::ok(items).with_protocol(ProtocolMeta { cursor, ..Default::default() }))
    }

    /// create — open a new issue. The caller's `body` is the GitHub create payload
    /// (`{title, body?, assignees?, milestone?, labels?}`), sent verbatim; GitHub validates (a
    /// missing `title` is its 422). GitHub mints the number, so a proposed id is refused — this head
    /// advertises `client_proposed_id: false`.
    async fn create(&self, requested: Option<RequestedId>, body: CreateBody) -> Result<BdpResult<ResourceId>, BdpError> {
        if let Some(req) = &requested {
            let arm = match req {
                RequestedId::Exact(_) => "exact",
                RequestedId::Prefix(_) => "prefix",
            };
            return Err(BdpError::Unprocessable(format!(
                "create on this head allocates the id: GitHub mints the issue `number`, so a \
                 `requestedId` ({arm}) is not honoured (clientProposedId is advertised false)"
            )));
        }
        let op = op("createIssue").expect("table has createIssue");
        let mut gh = build(op, &self.owner, &self.repo, &[])?;
        // The body IS the issue representation — passed through, not reassembled member by member.
        let payload: serde_json::Value = serde_json::from_slice(&body.body.0)
            .map_err(|e| BdpError::Unprocessable(format!("create body is not JSON: {e}")))?;
        gh.body = Some(payload);
        let (status, _link, resp) = self.send(&gh).await?;
        if !(200..300).contains(&status) {
            return Err(upstream(status, &resp));
        }
        let issue: serde_json::Value = serde_json::from_slice(&resp)
            .map_err(|e| BdpError::Backend(format!("github create response is not JSON: {e}")))?;
        Ok(BdpResult::ok(resource_from_issue(&issue)?.id))
    }

    /// patch — update an issue by a root-addressed RFC 6902 patch over `/body/<field>`, lowered to a
    /// GitHub `updateIssue` body ([`github_patch_body`]). Setting `/body/state` is how an issue is
    /// closed or reopened — there is no separate verb. Guards are refused (no concurrency token).
    async fn patch(&self, target: ResourceId, patch: JsonPatch, guards: Guards) -> Result<BdpResult<ResourceId>, BdpError> {
        Self::reject_guards("patch", &guards)?;
        let op = op("updateIssue").expect("table has updateIssue");
        let number = Self::number_of(&target);
        let mut gh = build(op, &self.owner, &self.repo, &[("issue_number".to_string(), serde_json::Value::String(number))])?;
        gh.body = Some(github_patch_body(&patch)?);
        let (status, _link, resp) = self.send(&gh).await?;
        if !(200..300).contains(&status) {
            return Err(upstream(status, &resp));
        }
        let issue: serde_json::Value = serde_json::from_slice(&resp)
            .map_err(|e| BdpError::Backend(format!("github update response is not JSON: {e}")))?;
        Ok(BdpResult::ok(resource_from_issue(&issue)?.id))
    }

    /// delete — LOWERED TO A CLOSE. The REST Issues API has no hard delete, so a BDP `delete`
    /// `PATCH`es `state=closed`. The result is REVERSIBLE (reopen) and NOT a tombstone: the id stays
    /// live and readable, unlike a core terminal delete. Guards are refused (no concurrency token).
    async fn delete(&self, target: ResourceId, guards: Guards) -> Result<BdpResult<ResourceId>, BdpError> {
        Self::reject_guards("delete", &guards)?;
        let op = op("updateIssue").expect("table has updateIssue");
        let number = Self::number_of(&target);
        let mut gh = build(op, &self.owner, &self.repo, &[("issue_number".to_string(), serde_json::Value::String(number))])?;
        gh.body = Some(serde_json::json!({ "state": "closed" }));
        let (status, _link, resp) = self.send(&gh).await?;
        if !(200..300).contains(&status) {
            return Err(upstream(status, &resp));
        }
        let issue: serde_json::Value = serde_json::from_slice(&resp)
            .map_err(|e| BdpError::Backend(format!("github close response is not JSON: {e}")))?;
        Ok(BdpResult::ok(resource_from_issue(&issue)?.id))
    }

    /// call — the oracle's `call github/<op>` operations: `createComment`, `listComments`,
    /// `addLabels`, `lockIssue`. An unknown name, and the CRUD rows (`getIssue`, … — reached through
    /// their primitives), are a pre-dispatch 404 with no `Outcome`.
    async fn call(&self, operation: &ResourceId, request: Request) -> Result<BdpResult<Outcome<CallValue, Refusal>>, BdpError> {
        let op = lookup_call(&operation.id.0).ok_or_else(|| BdpError::NotFound(operation.clone()))?;
        let args = parse_request(&request)?;
        let req = build(op, &self.owner, &self.repo, &args)?;
        let outcome = match self.send(&req).await {
            Ok((status, _link, body)) => settle_call(status, &body),
            // A transport failure happens AFTER dispatch, so it is a `fault`, not a bare Problem.
            Err(e) => Outcome::Fault(e),
        };
        Ok(BdpResult::ok(outcome))
    }

    fn operations(&self) -> Vec<OperationDecl> {
        operation_decls()
    }
}

/// Settle one GitHub response for a `call` operation. 2xx → `success` with the JSON body; an empty
/// 2xx (e.g. `lockIssue`'s 204, the oracle's `unit`) → `success` with JSON `null`; anything else →
/// a `fault` carrying GitHub's problem under `github`. There are no declared business refusals on
/// this surface, so no `Refused` arm.
pub fn settle_call(status: u16, body: &[u8]) -> Outcome<CallValue, Refusal> {
    if (200..300).contains(&status) {
        if body.is_empty() {
            return Outcome::Ok(CallValue::Reply(Reply(RawJson(Bytes::from_static(b"null")))));
        }
        if serde_json::from_slice::<serde_json::Value>(body).is_ok() {
            return Outcome::Ok(CallValue::Reply(Reply(RawJson(Bytes::copy_from_slice(body)))));
        }
        // A non-empty 2xx that is not JSON breaks the contract for every operation here; it is
        // GitHub's fault, not the caller's.
        return Outcome::Fault(upstream(status.max(502), body));
    }
    Outcome::Fault(upstream(status, body))
}

// ---- reflection: the table as core.lumen#Operation descriptors ---------------------------------

/// The BeadSchema wire form for "any value" — the table records no parameter types (typed schemas
/// would come from an OpenAPI→Lumen translation the oracle defers), so `{}` (the empty schema, which
/// every value satisfies) is the one arm that claims nothing false.
const ANY_SCHEMA: &str = r#"{"kind":"json-schema","text":"{}"}"#;
const ANY_ARRAY_SCHEMA: &str = r#"{"kind":"array","element":{"kind":"json-schema","text":"{}"}}"#;

/// Every operation this head offers, as an `Operation` member bead (gastownhall/bdp#653 shape,
/// #687 liberties), for the binding's `stdlib/reflect`. Built from the static table alone — no
/// request ever reaches GitHub.
///
/// All EIGHT rows are listed: the four `call` operations and the four CRUD operations that back the
/// primitives. They are members of the GitHub REST surface whether a caller reaches them through
/// `call` or through `get`/`list`/`create`/`patch`; listing only the callable four would hide the
/// rest of the package. `memberName` is the bare `operationId` (NO `github/` prefix — that prefix is
/// this scope's CALL address, left unchanged). `safe: true` for a GET; `async: "no"` — sync only.
/// `required: true` only for a path parameter; every other is unstated (the oracle's `title`
/// requiredness is GitHub-enforced, not carried in the table).
pub fn operation_decls() -> Vec<OperationDecl> {
    OPERATIONS
        .iter()
        .map(|o| OperationDecl {
            package_authority: Some(ResourceId {
                scope: Scope::Web,
                id: Id(GITHUB_AUTHORITY_URL.into()),
                rev: Some(bdp_primitives::Rev(GITHUB_AUTHORITY_REV.into())),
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
                })
                .collect(),
            pure: None,
            safe: (o.method == "GET").then_some(true),
            idempotent: None,
            atomic: None,
            async_mode: Some("no"),
        })
        .collect()
}
