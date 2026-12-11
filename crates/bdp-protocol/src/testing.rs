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
            p::PrimitiveCapabilities::Call(p::CallCaps { async_supported: false }),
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
            parameters: vec![p::ParameterDecl {
                name: "title".to_string(),
                ty: raw(serde_json::json!({ "kind": "scalar", "of": "string" })),
                required: Some(false),
            }],
            pure: None,
            safe: None,
            idempotent: None,
            atomic: None,
            async_mode: Some("no"),
        }]
    }
}
