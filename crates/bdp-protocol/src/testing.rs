//! Test-only scopes for exercising `call` over the binding — behind the `testing` feature, so no
//! production build carries them.
//!
//! Added for the v0 bridge's call plumbing (2026-12-06). No backend in this workspace implements
//! `call`, so without a scope that does, the server's `do_call` and `RemoteScope::call` would be
//! tested only against each other — the "both ends mine agree" shape. [`EchoScope`] is a scope
//! whose answer is a pure function of what arrived, so a test can assert the server delivered the
//! exact `Request` and the client decoded the exact `Outcome`.

use bdp_primitives as p;
use bytes::Bytes;

/// A scope that advertises `get` (the floor) and sync-only `call`, and settles every `call` by the
/// FIRST SEGMENT of the operation path:
///
/// | op path        | settles as                                                                |
/// |----------------|---------------------------------------------------------------------------|
/// | `echo/…`       | `success`, value `{"operation": <op path>, "request": <Request as sent>}` |
/// | `fail/…`       | `failure`, error `{"code": "echo-refused", "operation": <op path>}`       |
/// | `fault/…`      | `fault`, a verbatim 404 `resource-not-found` Problem with a `v0` member    |
/// | `cancel/…`     | `canceled`                                                                |
/// | anything else  | PRE-dispatch `Err(NotFound)` — a bare Problem, no `Outcome`               |
///
/// `get` answers `NotFound` for everything: the scope holds no resources.
#[derive(Clone, Debug, Default)]
pub struct EchoScope;

fn raw(v: serde_json::Value) -> p::RawJson {
    p::RawJson(Bytes::from(serde_json::to_vec(&v).expect("json")))
}

impl p::BdpScope for EchoScope {
    fn capabilities(&self) -> Vec<p::PrimitiveCapabilities> {
        vec![
            p::PrimitiveCapabilities::Get(p::GetCaps::default()),
            p::PrimitiveCapabilities::Call(p::CallCaps {}),
        ]
    }

    fn scope_capabilities(&self) -> p::ScopeCapabilities {
        p::ScopeCapabilities {
            storage_classes: vec![p::StorageClass::Durable],
            revision_model: p::RevisionModel::Unversioned,
            id_model: p::IdModel::Reusable,
            aliases: None,
            body_form_spill: false,
        }
    }

    async fn get(
        &self,
        r: &p::ResourceId,
        _selector: Option<&p::Selector>,
    ) -> Result<p::BdpResult<p::Resource>, p::BdpError> {
        Err(p::BdpError::NotFound(r.clone()))
    }

    async fn call(
        &self,
        operation: &p::ResourceId,
        request: p::Request,
    ) -> Result<p::BdpResult<p::CallReply>, p::BdpError> {
        let op = operation.id.0.to_string();
        let sent: serde_json::Value =
            serde_json::from_slice(&request.0 .0).unwrap_or(serde_json::Value::Null);
        let outcome = match op.split('/').next().unwrap_or_default() {
            "echo" => p::Outcome::Ok(p::CallValue::Reply(p::Reply(raw(
                serde_json::json!({ "operation": op, "request": sent }),
            )))),
            "fail" => p::Outcome::Refused(p::Refusal(raw(
                serde_json::json!({ "code": "echo-refused", "operation": op }),
            ))),
            "fault" => p::Outcome::Fault(p::BdpError::Upstream {
                status: 404,
                code: "resource-not-found",
                title: "Resource not found".into(),
                detail: Some(format!("{op}: the operation ran and faulted")),
                extensions: raw(serde_json::json!({ "v0": { "code": "not_found", "status": 404 } })),
            }),
            "cancel" => p::Outcome::Canceled,
            _ => return Err(p::BdpError::NotFound(operation.clone())),
        };
        // A test scope tracks no correlation of its own; the binding mints `callId`/`cause`.
        Ok(p::BdpResult::ok(p::CallReply::bare(outcome)))
    }

    /// Declares one reflectable operation, `echo/x`, with a `string`-typed `title`, so a test can
    /// prove `bdp call --arg title=…` respects the declared type (gastownhall/bdp#677): `title`
    /// stays a string, while an argument the declaration does not name (e.g. `a`) still falls back
    /// to the JSON-or-string guess.
    fn operations(&self) -> Vec<p::OperationDecl> {
        vec![p::OperationDecl {
            package_authority: None,
            member_name: "echo/x".to_string(),
            address: Some("echo/x".to_string()),
            parameters: vec![p::ParameterDecl {
                name: "title".to_string(),
                ty: raw(serde_json::json!({ "kind": "scalar", "of": "string" })),
                required: Some(false),
                ..Default::default()
            }],
            ..Default::default()
        }]
    }
}

/// A scope that hosts a package it was handed as REFLECTION MEMBER BEADS — the JSON `reflect`
/// answers — and echoes every call to one of its operations, like [`EchoScope`]'s `echo/…` arm:
/// `success`, value `{"operation": <call address>, "request": <Request as sent>}`.
///
/// Added for donnabox/bdp-rs#51: the asdesired package (gastownhall/bdp#871) has no scope that
/// serves it, so its generated catalog is lowered to member beads
/// (`scripts/asdesired-fixture/gen.py`) and served from here. A client then projects its commands
/// from `reflect` alone, and the echo shows the exact call it made.
///
/// The beads round-trip through [`p::OperationDecl`] / [`p::TypeDecl`], so `reflect` re-serializes
/// them with the binding's own code rather than replaying the fixture's bytes.
#[derive(Clone, Debug, Default)]
pub struct MembersScope {
    ops: Vec<p::OperationDecl>,
    types: Vec<p::TypeDecl>,
}

fn raw_opt(v: Option<&serde_json::Value>) -> Option<p::RawJson> {
    v.filter(|v| !v.is_null()).map(|v| raw(v.clone()))
}

fn str_opt(v: Option<&serde_json::Value>) -> Option<String> {
    v.and_then(serde_json::Value::as_str).map(str::to_string)
}

impl MembersScope {
    /// From an array of member beads (`type` `operation` or `beadtype`). Anything else panics:
    /// this is test scaffolding, and a fixture it cannot read is a broken fixture.
    pub fn from_members(members: &serde_json::Value) -> Self {
        let mut s = Self::default();
        for m in members.as_array().expect("an array of member beads") {
            let body = &m["body"];
            let address = str_opt(m["id"].get("id"));
            let member_name = str_opt(body.get("memberName")).expect("memberName");
            match m["type"].as_str() {
                Some("operation") => s.ops.push(p::OperationDecl {
                    success: raw_opt(body["signature"].get("success")),
                    response_format: body.get("responseFormat").map(|f| serde_json::from_value(f.clone()).unwrap()),
                    limits_for: str_opt(body.get("limitsFor")),
                    limits: raw_opt(body.get("limits")),
                    package_authority: None,
                    member_name,
                    about: str_opt(body.get("about")),
                    parameters: body["signature"]["parameters"]
                        .as_array()
                        .map(|ps| {
                            ps.iter()
                                .map(|pd| p::ParameterDecl {
                                    name: str_opt(pd.get("name")).expect("parameter name"),
                                    ty: raw(pd["type"].clone()),
                                    required: pd.get("required").and_then(serde_json::Value::as_bool),
                                    about: str_opt(pd.get("about")),
                                    metadata: raw_opt(pd.get("metadata")),
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                    pure: body.get("pure").and_then(serde_json::Value::as_bool),
                    safe: body.get("safe").and_then(serde_json::Value::as_bool),
                    idempotent: body.get("idempotent").and_then(serde_json::Value::as_bool),
                    atomic: body.get("atomic").and_then(serde_json::Value::as_bool),
                    metadata: raw_opt(m.get("metadata")),
                    address,
                }),
                Some("beadtype") => s.types.push(p::TypeDecl {
                    package_authority: None,
                    member_name,
                    about: str_opt(body.get("about")),
                    refines: raw_opt(body.get("refines")),
                    is_abstract: body.get("abstract").and_then(serde_json::Value::as_bool),
                    body_schema: raw(body["bodySchema"].clone()),
                    metadata: raw_opt(m.get("metadata")),
                    address,
                }),
                other => panic!("not a member bead this scope hosts: {other:?}"),
            }
        }
        s
    }
}

impl p::BdpScope for MembersScope {
    fn capabilities(&self) -> Vec<p::PrimitiveCapabilities> {
        EchoScope.capabilities()
    }

    fn scope_capabilities(&self) -> p::ScopeCapabilities {
        EchoScope.scope_capabilities()
    }

    async fn get(
        &self,
        r: &p::ResourceId,
        _selector: Option<&p::Selector>,
    ) -> Result<p::BdpResult<p::Resource>, p::BdpError> {
        Err(p::BdpError::NotFound(r.clone()))
    }

    async fn call(
        &self,
        operation: &p::ResourceId,
        request: p::Request,
    ) -> Result<p::BdpResult<p::CallReply>, p::BdpError> {
        let op = operation.id.0.trim_matches('/').to_string();
        if !self.ops.iter().any(|d| d.call_address() == op) {
            return Err(p::BdpError::NotFound(operation.clone()));
        }
        let sent: serde_json::Value = serde_json::from_slice(&request.0 .0).unwrap_or(serde_json::Value::Null);
        Ok(p::BdpResult::ok(p::CallReply::bare(p::Outcome::Ok(p::CallValue::Reply(p::Reply(raw(
            serde_json::json!({ "operation": op, "request": sent }),
        )))))))
    }

    fn operations(&self) -> Vec<p::OperationDecl> {
        self.ops.clone()
    }

    fn types(&self) -> Vec<p::TypeDecl> {
        self.types.clone()
    }
}
