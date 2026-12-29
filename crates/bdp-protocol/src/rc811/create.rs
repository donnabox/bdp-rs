//! Core Create validation boundaries. Protocol §§3.6 and 5.2, Core §Create.
//! The outer dispatcher owns framing, identity, authorization and replay.
use crate::{http::HttpResponse, wire::WireProblem};
use serde_json::{json, Value};
use std::sync::OnceLock;

// gastownhall/bdp d69a6d4e0e889c91dc8ab1833f101620b5d81f65,
// specs/generated/combined/set1.schema.json, unmodified. No peer schema.
const CONTRACT: &str = include_str!("contract.json");

pub(super) fn compile(key: &str) -> jsonschema::Validator {
    let mut schema: Value = serde_json::from_str(CONTRACT).expect("embedded RC8.1.2 contract");
    schema["$ref"] = Value::String(format!("#/$defs/core.{key}"));
    // Request includes CallerPrincipal.id. The AbsoluteUri scheme
    // pattern alone does not validate the remainder of the URI.
    jsonschema::options()
        .should_validate_formats(key == "Request")
        .build(&schema)
        .expect("embedded Core declaration")
}

/// Arguments that passed structural checks. Binding does not imply that
/// the proposed state is valid for the locally resolved BeadType.
#[derive(Debug)]
pub struct BoundCreate<'a>(&'a Value);

impl<'a> BoundCreate<'a> {
    /// Bind the arguments of an already decoded Request before dispatch.
    pub fn bind(arguments: &'a Value) -> Result<Self, HttpResponse> {
        static SCHEMA: OnceLock<jsonschema::Validator> = OnceLock::new();
        if !SCHEMA
            .get_or_init(|| compile("create.arguments"))
            .is_valid(arguments)
        {
            let problem =
                WireProblem::of(400, "invalid-parameter", "Invalid Create arguments", None);
            let mut response = HttpResponse::new(400)
                .header("Content-Type", "application/problem+json")
                .header("Cache-Control", "no-store");
            response.body = serde_json::to_vec(&problem).unwrap();
            return Err(response);
        }
        Ok(Self(arguments))
    }

    pub fn arguments(&self) -> &'a Value {
        self.0
    }

    /// Check the complete candidate after local type resolution and defaults,
    /// before staging any effect. Use the actual invocation IDs, including an
    /// inherited cause. Do not invent another pair for this failure.
    pub fn validate_state(
        self,
        call_id: &str,
        cause: &str,
        proposed: &Value,
        accepts: impl FnOnce(&Value) -> bool,
    ) -> Result<(), HttpResponse> {
        if accepts(proposed) {
            return Ok(());
        }
        let problem = WireProblem::of(400, "validation-failed", "Invalid proposed resource", None);
        let reply = json!({"callId":call_id,"cause":cause,
            "outcome":{"kind":"fault","problem":problem}});
        Err(HttpResponse::json(400, serde_json::to_vec(&reply).unwrap())
            .header("Cache-Control", "no-store"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn pinned_contract_and_error_phases() {
        assert_eq!(
            Sha256::digest(CONTRACT)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
            "ceab8b05f9196367d285ecc0ad9eb9166c671f825d3856671d7af2c12aa3be45"
        );
        let bare = compile("Problem");
        let reply = compile("Reply");
        for args in [
            json!({}),
            json!({"type":false}),
            json!({"type":"Document","unknown":true}),
        ] {
            let r = BoundCreate::bind(&args).unwrap_err();
            assert_eq!(r.status, 400);
            assert_eq!(
                r.header_value("Content-Type"),
                Some("application/problem+json")
            );
            assert_eq!(r.header_value("Cache-Control"), Some("no-store"));
            let v: Value = serde_json::from_slice(&r.body).unwrap();
            assert!(bare.is_valid(&v));
            assert_eq!(v["code"], "invalid-parameter");
            assert_eq!(v["retry"], "never");
            assert!(v.get("callId").is_none() && v.get("cause").is_none());
        }
        let schema=jsonschema::validator_for(&json!({"type":"object","required":["name"],
            "properties":{"name":{"type":"string"},"size":{"type":"integer"}},"additionalProperties":false})).unwrap();
        for body in [
            json!(null),
            json!({}),
            json!({"name":"x","size":null}),
            json!({"name":"x","size":true}),
            json!({"name":"x","size":1.5}),
            json!({"name":"x","extra":0}),
        ] {
            let args = json!({"type":"Document","body":body});
            let bound = BoundCreate::bind(&args).unwrap();
            let r = bound
                .validate_state("c7", "parent", &args["body"], |v| schema.is_valid(v))
                .unwrap_err();
            assert_eq!(r.status, 400);
            assert_eq!(r.header_value("Content-Type"), Some("application/json"));
            assert_eq!(r.header_value("Cache-Control"), Some("no-store"));
            let v: Value = serde_json::from_slice(&r.body).unwrap();
            assert!(reply.is_valid(&v));
            assert_eq!(v["callId"], "c7");
            assert_eq!(v["cause"], "parent");
            assert_eq!(v["outcome"]["kind"], "fault");
            let p = &v["outcome"]["problem"];
            assert!(bare.is_valid(p));
            assert_eq!(p["code"], "validation-failed");
            assert_eq!(p["retry"], "never");
        }
        for body in [json!({"name":"x"}), json!({"name":"x","size":0})] {
            let args = json!({"type":"Document","body":body});
            BoundCreate::bind(&args)
                .unwrap()
                .validate_state("c7", "c7", &body, |v| schema.is_valid(v))
                .unwrap();
        }
    }
}
