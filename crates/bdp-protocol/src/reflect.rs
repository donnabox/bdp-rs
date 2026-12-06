//! `call sys/stdlib/reflect` — a PROVISIONAL operation catalogue, answered by the binding for every
//! scope it serves.
//!
//! Added for the v0 bridge (2026-12-06). RC3.1 removed Core's `/sys/operations` reflection roots
//! and typed discovery waits on an RC4 stdlib profile that is not written yet, so a client had no
//! way to learn which operations `call` would answer. This fills that gap with the smallest shape
//! Core already defines, and is recorded as a liberty on gastownhall/bdp#687 (label `bdpbridge`).
//!
//! THE SHAPE (on the wire, through the ordinary `call` route `POST /sys/stdlib/reflect/-/call`):
//!
//! * Request: core.lumen#Request with ONE argument, `member-type`, whose only accepted value is
//!   `"operation"`. A missing argument, another argument name, or another value (`"type"`,
//!   `"channel"`, anything) is a PRE-dispatch `400 invalid-parameter` — the operation's own
//!   signature declares `member-type` as the literal `"operation"`, so another value is outside the
//!   declared input rather than a refusal the operation chose.
//! * Reply: `outcome.kind = "success"`, `outcome.value` = a JSON ARRAY of `rep<Operation>`-shaped
//!   items `{ "id": {"id": <op path>}, "type": "core/operation", "body": <core.lumen#Operation> }`,
//!   reflect's own descriptor FIRST, then the scope's operations in the scope's order. The `id`
//!   object is core.lumen#ResourceId with `scope` absent (the operating scope) — the same form
//!   `GET /sys/capabilities` uses. Not a `Page`: the catalogue is small and finite, and a cursor
//!   would promise a resumption no scope here can keep.
//! * The Operation body: `signature.parameters` (core.lumen#ParameterDeclaration, `type` in the
//!   BeadSchema wire form), `signature.async`, and the effect markers a scope states; an absent
//!   marker is the spec's "unknown". `success`/`failure` are omitted until typed schemas exist.

use bdp_primitives as p;
use bytes::Bytes;

/// The operation path. `sys` is a reserved first segment; nothing in the router refuses it on the
/// `call` action, and `call` mints nothing, so no reserved-root guard applies.
pub const REFLECT_OP: &str = "sys/stdlib/reflect";

/// The one argument.
pub const MEMBER_TYPE: &str = "member-type";

/// The `type` every item carries — the lower-case `core/<name>` form of `core/capabilities`.
pub const OPERATION_TYPE: &str = "core/operation";

/// Reflect's own descriptor, listed first in every answer.
pub fn reflect_decl() -> p::OperationDecl {
    p::OperationDecl {
        id: REFLECT_OP.to_string(),
        parameters: vec![p::ParameterDecl {
            name: MEMBER_TYPE.to_string(),
            ty: p::RawJson(Bytes::from_static(br#"{"kind":"literal","value":"operation"}"#)),
            required: Some(true),
        }],
        pure: None,
        // It reads the scope's catalogue and writes nothing; asking twice gives the same answer.
        safe: Some(true),
        idempotent: Some(true),
        async_mode: Some("no"),
    }
}

/// One catalogue item: `{id, type, body: Operation}`.
pub fn decl_to_wire(d: &p::OperationDecl) -> serde_json::Value {
    let params: Vec<serde_json::Value> = d
        .parameters
        .iter()
        .map(|pd| {
            let ty: serde_json::Value = serde_json::from_slice(&pd.ty.0).unwrap_or(serde_json::Value::Null);
            let mut o = serde_json::json!({ "name": pd.name, "type": ty });
            if let Some(r) = pd.required {
                o["required"] = r.into();
            }
            o
        })
        .collect();
    let mut signature = serde_json::json!({ "parameters": params });
    if let Some(a) = d.async_mode {
        signature["async"] = a.into();
    }
    let mut body = serde_json::json!({ "signature": signature });
    for (name, v) in [("pure", d.pure), ("safe", d.safe), ("idempotent", d.idempotent)] {
        if let Some(b) = v {
            body[name] = b.into();
        }
    }
    serde_json::json!({ "id": { "id": d.id }, "type": OPERATION_TYPE, "body": body })
}

fn bad(detail: impl Into<String>) -> p::BdpError {
    p::BdpError::InvalidParameter { param: MEMBER_TYPE.to_string(), detail: detail.into() }
}

/// Answer one reflect call over `scope_ops` (the scope's [`p::BdpScope::operations`]). `request`
/// is the raw `Request` body; the caller has already checked it is an object with an `arguments`
/// array. `Err` is pre-dispatch (a bare Problem); `Ok` always settles `success`.
pub fn answer(
    scope_ops: &[p::OperationDecl],
    request: &[u8],
) -> Result<p::Outcome<p::CallValue, p::Refusal>, p::BdpError> {
    let body: serde_json::Value =
        serde_json::from_slice(request).map_err(|e| bad(format!("call body is not JSON: {e}")))?;
    let args = body.get("arguments").and_then(serde_json::Value::as_array).cloned().unwrap_or_default();
    let mut member_type: Option<serde_json::Value> = None;
    for a in &args {
        let name = a.get("name").and_then(serde_json::Value::as_str).unwrap_or_default();
        if name != MEMBER_TYPE {
            return Err(p::BdpError::InvalidParameter {
                param: name.to_string(),
                detail: format!("`{REFLECT_OP}` declares one argument, `{MEMBER_TYPE}`"),
            });
        }
        if member_type.is_some() {
            return Err(bad("given more than once"));
        }
        member_type = Some(a.get("value").cloned().unwrap_or(serde_json::Value::Null));
    }
    match member_type {
        None => Err(bad(format!("`{MEMBER_TYPE}` is required; the one supported value is \"operation\""))),
        Some(serde_json::Value::String(s)) if s == "operation" => {
            let mut items = vec![decl_to_wire(&reflect_decl())];
            items.extend(scope_ops.iter().filter(|d| d.id != REFLECT_OP).map(decl_to_wire));
            let value = serde_json::Value::Array(items);
            Ok(p::Outcome::Ok(p::CallValue::Reply(p::Reply(p::RawJson(Bytes::from(
                serde_json::to_vec(&value).expect("json"),
            ))))))
        }
        Some(other) => Err(bad(format!(
            "this binding reflects only `\"operation\"` members, not {other}: type and channel \
             reflection wait on the RC4 stdlib profile (gastownhall/bdp#687)"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(args: serde_json::Value) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({ "arguments": args, "idempotencyKey": "k" })).unwrap()
    }

    fn items(o: p::Outcome<p::CallValue, p::Refusal>) -> Vec<serde_json::Value> {
        match o {
            p::Outcome::Ok(p::CallValue::Reply(p::Reply(v))) => serde_json::from_slice(&v.0).unwrap(),
            other => panic!("expected success, got {other:?}"),
        }
    }

    #[test]
    fn empty_scope_lists_reflect_alone_with_its_own_signature() {
        let got = items(answer(&[], &req(serde_json::json!([{"name": "member-type", "value": "operation"}]))).unwrap());
        assert_eq!(
            got,
            vec![serde_json::json!({
                "id": {"id": "sys/stdlib/reflect"},
                "type": "core/operation",
                "body": {
                    "signature": {
                        "parameters": [{
                            "name": "member-type",
                            "type": {"kind": "literal", "value": "operation"},
                            "required": true
                        }],
                        "async": "no"
                    },
                    "safe": true,
                    "idempotent": true
                }
            })]
        );
    }

    #[test]
    fn stub_scope_operations_follow_reflect_in_order_and_unknown_markers_are_absent() {
        let stub = vec![
            p::OperationDecl {
                id: "echo/a".into(),
                parameters: vec![],
                pure: None,
                safe: None,
                idempotent: None,
                async_mode: None,
            },
            p::OperationDecl {
                id: "echo/b".into(),
                parameters: vec![p::ParameterDecl {
                    name: "x".into(),
                    ty: p::RawJson(Bytes::from_static(br#"{"kind":"scalar","of":"string"}"#)),
                    required: None,
                }],
                pure: None,
                safe: Some(false),
                idempotent: None,
                async_mode: Some("optional"),
            },
        ];
        let got = items(answer(&stub, &req(serde_json::json!([{"name": "member-type", "value": "operation"}]))).unwrap());
        let ids: Vec<&str> = got.iter().map(|i| i["id"]["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["sys/stdlib/reflect", "echo/a", "echo/b"]);
        // Unknown is ABSENT, never false — the spec's three-valued markers.
        assert_eq!(got[1]["body"], serde_json::json!({ "signature": { "parameters": [] } }));
        assert_eq!(
            got[2]["body"],
            serde_json::json!({
                "signature": {
                    "parameters": [{"name": "x", "type": {"kind": "scalar", "of": "string"}}],
                    "async": "optional"
                },
                "safe": false
            })
        );
    }

    #[test]
    fn a_scope_cannot_list_reflect_twice() {
        let got = items(answer(&[reflect_decl()], &req(serde_json::json!([{"name": "member-type", "value": "operation"}]))).unwrap());
        assert_eq!(got.len(), 1);
    }

    #[test]
    fn every_other_input_is_a_pre_dispatch_invalid_parameter() {
        for (args, param) in [
            (serde_json::json!([]), "member-type"),
            (serde_json::json!([{"name": "member-type", "value": "type"}]), "member-type"),
            (serde_json::json!([{"name": "member-type", "value": "channel"}]), "member-type"),
            (serde_json::json!([{"name": "member-type", "value": 1}]), "member-type"),
            (
                serde_json::json!([
                    {"name": "member-type", "value": "operation"},
                    {"name": "member-type", "value": "operation"}
                ]),
                "member-type",
            ),
            (serde_json::json!([{"name": "kind", "value": "operation"}]), "kind"),
        ] {
            match answer(&[], &req(args.clone())) {
                Err(p::BdpError::InvalidParameter { param: got, .. }) => assert_eq!(got, param, "{args}"),
                other => panic!("{args}: expected invalid-parameter, got {other:?}"),
            }
        }
    }
}
