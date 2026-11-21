//! The v0.2.3 `rep<T>` HTTP server for one `InMemScope`. Serves the Issue wire:
//! get/create/put/patch/delete/list + `call` (the pack operations). Reuses the pin-agnostic raw
//! HTTP layer from `bdp_protocol::http`.
//!
//! Routing (single-segment ids; ids with `/` are out of scope for the spike — flagged):
//!   POST   /                 → create
//!   GET    /                 → list        (?type= ?where.<path>= ?has= ?missing= ?limit=)
//!   POST   /<op>:call        → call        (op may be multi-segment: issue/dep/add)
//!   GET    /<id> ?revision=  → get
//!   PUT    /<id>             → put         (If-Match → ifRevision)
//!   PATCH  /<id>             → patch       (root-addressed JSON Patch; /body→/properties)
//!   DELETE /<id>             → delete      (If-Match)

use std::sync::Arc;

use bdp_inmem::InMemScope;
use bdp_primitives as p;
use bdp_primitives::BdpScope;
use bdp_protocol::http::{read_request, write_response, HttpRequest, HttpResponse};
use bdp_protocol::wire::{WireProblem, WireResourceId};
use serde_json::json;

use crate::pack;
use crate::wire::{WireCreate, WirePut, WireRep, WireRequest};

pub struct IssueServer {
    scope: InMemScope,
    base: String,
    scope_name: String,
    /// Scope-level deployment default create type (decision B) — advertised in discovery as
    /// `defaultType`, read by the CLI for a bare `create`. A per-scope RUNTIME fact, not a pack hint.
    default_type: Option<String>,
}

impl IssueServer {
    pub fn new(scope: InMemScope, base: impl Into<String>) -> Self {
        Self::named(scope, base, "inmem")
    }

    pub fn named(scope: InMemScope, base: impl Into<String>, scope_name: impl Into<String>) -> Self {
        Self { scope, base: base.into(), scope_name: scope_name.into(), default_type: None }
    }

    /// Set the scope-level deployment default create type (the DEV deployment advertises issue/task).
    pub fn with_default_type(mut self, t: impl Into<String>) -> Self {
        self.default_type = Some(t.into());
        self
    }

    pub async fn serve(&self, listener: tokio::net::TcpListener) -> std::io::Result<()> {
        loop {
            let (mut stream, _peer) = listener.accept().await?;
            if let Ok(req) = read_request(&mut stream).await {
                let resp = self.handle(req).await;
                let _ = write_response(&mut stream, &resp).await;
            }
        }
    }

    pub async fn handle(&self, req: HttpRequest) -> HttpResponse {
        let seg = req.path.trim_start_matches('/').to_string();
        match (req.method.as_str(), seg.as_str()) {
            ("GET", "sys/capabilities") | ("GET", ":capabilities") | ("GET", "bdp/capabilities") => self.discovery(),
            ("POST", "") => self.create(&req).await,
            ("GET", "") => self.list(&req).await,
            ("POST", s) if s.ends_with(":call") => {
                let op = s.trim_end_matches(":call").to_string();
                self.call(&req, &op).await
            }
            ("GET", id) => self.get(&req, id).await,
            ("PUT", id) => self.put(&req, id).await,
            ("PATCH", id) => self.patch(&req, id).await,
            ("DELETE", id) => self.delete(&req, id).await,
            _ => problem(400, "bad-request", "unroutable request"),
        }
    }

    // ---- discovery --------------------------------------------------------------

    /// `GET /sys/capabilities` (aliases `/:capabilities`, `/bdp/capabilities`) — the discovery
    /// document: the scope's data-primitive capabilities + the connected packs' overlay (type
    /// definitions with CLI hints + operation signatures with domain-error sets), so a generic CLI
    /// renders typed subcommands from discovery ALONE (Lydia-pinned discovery-signatures contract).
    fn discovery(&self) -> HttpResponse {
        let mut caps = bdp_protocol::wire::caps_to_wire(&self.scope.capabilities());
        // the HTTP server also serves `call` (sync) over the pack ops — advertise it.
        caps.push(bdp_protocol::wire::WireCapability::Call { async_supported: false });
        let mut doc = json!({
            "scope": self.scope_name,
            "base": self.base,
            "repModel": "rep<T>",              // v0.2.3 shape (body/type/authority), not the old spike
            "capabilities": caps,
            "operations": pack::OPERATIONS,    // bare op-path catalog (back-compat); `packs` has signatures
            "packs": crate::catalog::catalog().packs,
        });
        // scope-level deployment default create type (decision B) — a runtime fact, not in `packs`.
        if let Some(dt) = &self.default_type {
            doc["defaultType"] = json!(dt);
        }
        json_resp(200, &doc)
    }

    // ---- data primitives --------------------------------------------------------

    async fn create(&self, req: &HttpRequest) -> HttpResponse {
        let mut wreq: WireCreate = match serde_json::from_slice(&req.body) {
            Ok(w) => w,
            Err(e) => return problem(400, "bad-request", &format!("bad create request: {e}")),
        };
        strip_body(&mut wreq.body); // F5: ignore read-only members on write
        let (proposed, body) = wreq.into_body();
        match self.scope.create(proposed, body).await {
            Ok(res) => {
                let rid = res.value.expect("create yields a ref");
                let loc = format!("{}/{}", self.base, rid.id.0);
                attach_etag(json_resp(201, &pinned(&rid)).header("location", &loc), &rid)
            }
            Err(e) => problem_from(&e),
        }
    }

    async fn get(&self, req: &HttpRequest, id: &str) -> HttpResponse {
        let rid = resource_id(id, req.query.get("revision").map(String::as_str));
        match self.scope.get(&rid, None).await {
            Ok(res) => match res.value {
                Some(rep) => {
                    let wire = pack::materialize(&self.scope, &rep);
                    json_resp(200, &wire)
                }
                None => problem(404, "not-found", "not found"),
            },
            Err(e) => problem_from(&e),
        }
    }

    async fn list(&self, req: &HttpRequest) -> HttpResponse {
        let filter = match build_filter(&req.query) {
            Ok(f) => f,
            Err(m) => return problem(400, "bad-request", &m),
        };
        let page = p::Page {
            limit: req.query.get("limit").and_then(|s| s.parse().ok()),
            ..Default::default()
        };
        match self.scope.list(&filter, page).await {
            Ok(res) => {
                let ids = res.value.unwrap_or_default();
                let mut reps: Vec<WireRep> = Vec::new();
                for rid in &ids {
                    if let Ok(r) = self.scope.get(rid, None).await {
                        if let Some(rep) = r.value {
                            reps.push(pack::materialize(&self.scope, &rep));
                        }
                    }
                }
                json_resp(200, &reps)
            }
            Err(e) => problem_from(&e),
        }
    }

    async fn put(&self, req: &HttpRequest, id: &str) -> HttpResponse {
        let mut wreq: WirePut = match serde_json::from_slice(&req.body) {
            Ok(w) => w,
            Err(e) => return problem(400, "bad-request", &format!("bad put request: {e}")),
        };
        strip_body(&mut wreq.body); // F5: ignore read-only members on write
        let target = resource_id(id, None);
        match self.scope.put(target, wreq.create_body()).await {
            Ok(res) => {
                let rid = res.value.expect("put yields a ref");
                attach_etag(json_resp(200, &pinned(&rid)), &rid)
            }
            Err(e) => problem_from(&e),
        }
    }

    async fn patch(&self, req: &HttpRequest, id: &str) -> HttpResponse {
        let patch_doc: serde_json::Value = match serde_json::from_slice(&req.body) {
            Ok(v) => v,
            Err(e) => return problem(400, "bad-request", &format!("bad patch document: {e}")),
        };
        // F5: drop ops targeting a read-only /body member (ignore, don't fault). Keep the envelope
        // guards: /id, /provenance, /createdAt are immutable (fault); /type, /authority are not
        // wired in this reference backend (fault, flagged).
        let filtered: Vec<serde_json::Value> = match patch_doc.as_array() {
            Some(arr) => {
                let mut kept = Vec::new();
                for op in arr {
                    let path = op.get("path").and_then(|p| p.as_str()).unwrap_or("");
                    if pack::is_readonly_body_path(path) {
                        continue; // ignored (read-only body member)
                    }
                    if path.starts_with("/id") || path.starts_with("/provenance") || path.starts_with("/createdAt") {
                        return problem(422, "unprocessable", &format!("'{path}' is immutable"));
                    }
                    if path.starts_with("/type") || path.starts_with("/authority") {
                        return problem(422, "unprocessable",
                            &format!("patching '{path}' is not wired in the reference backend (⚑ flagged)"));
                    }
                    kept.push(op.clone());
                }
                kept
            }
            None => return problem(400, "bad-request", "patch document must be a JSON Patch array"),
        };
        let lowered = pack::lower_root_patch(&serde_json::Value::Array(filtered));
        let target = resource_id(id, None);
        let jp = p::JsonPatch(p::RawJson(bytes::Bytes::from(lowered.to_string().into_bytes())));
        let if_rev = req.header("if-match").map(|s| p::Rev(Arc::from(s.trim_matches('"'))));
        match self.scope.patch(target, jp, if_rev).await {
            Ok(res) => {
                let rid = res.value.expect("patch yields a ref");
                attach_etag(json_resp(200, &pinned(&rid)), &rid)
            }
            Err(e) => problem_from(&e),
        }
    }

    async fn delete(&self, req: &HttpRequest, id: &str) -> HttpResponse {
        let target = resource_id(id, None);
        let if_rev = req.header("if-match").map(|s| p::Rev(Arc::from(s.trim_matches('"'))));
        match self.scope.delete(target, if_rev).await {
            Ok(res) => {
                let rid = res.value.expect("delete yields a tombstone ref");
                let rev = rid.rev.as_ref().map(|r| r.0.to_string()).unwrap_or_default();
                attach_etag(json_resp(200, &json!({ "rev": rev })), &rid)
            }
            Err(e) => problem_from(&e),
        }
    }

    // ---- call -------------------------------------------------------------------

    async fn call(&self, req: &HttpRequest, op: &str) -> HttpResponse {
        let wreq: WireRequest = if req.body.is_empty() {
            WireRequest { arguments: vec![], idempotency_key: None, caused_by: None, provenance: None }
        } else {
            match serde_json::from_slice(&req.body) {
                Ok(w) => w,
                Err(e) => return problem(400, "bad-request", &format!("bad call request: {e}")),
            }
        };
        match pack::dispatch(&self.scope, op, &wreq).await {
            Ok(d) => json_resp(d.status, &d.reply),
            Err(pre) => HttpResponse::json(pre.status, pre.problem_json()),
        }
    }
}

// ---- helpers --------------------------------------------------------------------

/// Strip read-only members from an incoming body RawValue in place (F5).
fn strip_body(body: &mut Box<serde_json::value::RawValue>) {
    let mut v: serde_json::Value = serde_json::from_str(body.get()).unwrap_or_else(|_| json!({}));
    pack::strip_readonly_body(&mut v);
    *body = serde_json::value::RawValue::from_string(v.to_string()).unwrap();
}

fn resource_id(id: &str, revision: Option<&str>) -> p::ResourceId {
    p::ResourceId {
        scope: p::Scope::This,
        id: p::Id(Arc::from(id)),
        rev: revision.map(|r| p::Rev(Arc::from(r))),
    }
}

/// The pinned-ref body write ops return (`{id, rev}`).
fn pinned(rid: &p::ResourceId) -> WireResourceId {
    WireResourceId::from_trait(rid)
}

fn json_resp<T: serde::Serialize>(status: u16, body: &T) -> HttpResponse {
    HttpResponse::json(status, serde_json::to_vec(body).unwrap())
}

fn attach_etag(resp: HttpResponse, rid: &p::ResourceId) -> HttpResponse {
    match &rid.rev {
        Some(rev) => resp.header("ETag", &format!("\"{}\"", rev.0)),
        None => resp,
    }
}

fn problem(status: u16, code: &str, detail: &str) -> HttpResponse {
    let body = json!({
        "type": format!("https://bdp.dev/problems/{}", code),
        "title": detail, "status": status, "code": code, "retry": "never", "detail": detail,
    });
    HttpResponse::json(status, serde_json::to_vec(&body).unwrap())
}

fn problem_from(e: &p::BdpError) -> HttpResponse {
    let (status, prob) = WireProblem::from_error(e);
    HttpResponse::json(status, serde_json::to_vec(&prob).unwrap())
}

/// Build the low-bar `ListFilter` from the query string. Recognized keys:
///   `type=issue/bug`            → IsType (prefix)
///   `where.<field.path>=value`  → Compare Eq over that field path
///   `has=<field.path>` / `missing=<field.path>`
fn build_filter(query: &std::collections::HashMap<String, String>) -> Result<p::ListFilter, String> {
    let mut conds = Vec::new();
    for (k, v) in query {
        if k == "limit" || k == "revision" {
            continue;
        } else if k == "type" {
            conds.push(p::ListCondition::IsType { r#type: p::RelativeId(v.clone()), exact: false });
        } else if let Some(path) = k.strip_prefix("where.") {
            conds.push(p::ListCondition::Compare {
                field: field_path(path),
                op: p::CompareOp::Eq,
                value: p::RawJson(bytes::Bytes::from(serde_json::to_vec(v).unwrap())),
            });
        } else if k == "has" {
            conds.push(p::ListCondition::Has { field: field_path(v) });
        } else if k == "missing" {
            conds.push(p::ListCondition::Missing { field: field_path(v) });
        } else {
            return Err(format!("unrecognized list filter key '{k}'"));
        }
    }
    Ok(p::ListFilter(conds))
}

/// Split a wire field path (`body.status`) into backend segments. The wire root `body` maps to the
/// backend's `properties` doc; `metadata` passes through.
fn field_path(path: &str) -> p::FieldPath {
    let segs: Vec<String> = path.split('.').map(str::to_string).collect();
    let mapped = match segs.first().map(String::as_str) {
        Some("body") => std::iter::once("properties".to_string()).chain(segs[1..].iter().cloned()).collect(),
        _ => segs,
    };
    p::FieldPath(mapped)
}
