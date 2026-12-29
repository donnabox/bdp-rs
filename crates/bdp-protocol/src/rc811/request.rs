//! JSON POST Call envelope, after method and input media checks and before
//! negotiation or binding an operation. Protocol §§3.5, 5.2 and 5.3.
use super::create::compile;
use crate::server::operation::unique_names;
use serde::Deserializer;
use serde::de::{self, MapAccess, Visitor};
use serde_json::{Value, value::RawValue};
use std::{collections::BTreeMap, sync::OnceLock};

#[derive(Debug, PartialEq, Eq)]
pub enum Invalid {
    MalformedRequest,
    InvalidParameter,
}

// Check the outer object without collapsing escaped duplicates. Keep
// metadata separate so a bad key or malformed argument wins in either order.
struct Fields;
impl<'de> Visitor<'de> for Fields {
    type Value = BTreeMap<String, &'de RawValue>;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a Request object")
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        let mut fields = BTreeMap::new();
        while let Some((name, value)) = map.next_entry()? {
            if fields.insert(name, value).is_some() {
                return Err(de::Error::custom("duplicate Request field"));
            }
        }
        Ok(fields)
    }
}

/// No declared metadata in this profile. Keep arbitrary nested values
/// intact. Never decode a large metadata number via binary floating point.
pub fn metadata(bytes: &[u8]) -> Result<(), Invalid> {
    let fields: BTreeMap<String, &RawValue> =
        serde_json::from_slice(bytes).map_err(|_| Invalid::InvalidParameter)?;
    if !unique_names(bytes) || fields.keys().any(|k| k.eq_ignore_ascii_case("outputMode")) {
        return Err(Invalid::InvalidParameter);
    }
    Ok(())
}

// Storage and serde_json can choose different shortest spellings at a
// decimal tie. Require both round trips before discarding raw tokens.
pub(super) fn exact_numbers(property: &str, bytes: &[u8]) -> Result<(), bdp_primitives::BdpError> {
    use bdp_primitives::decimal;
    bdp_primitives::reject_inexact_numbers_with(property, bytes, |raw| {
        serde_json::from_str::<serde_json::Number>(raw)
            .ok()
            .and_then(|n| decimal(&n.to_string()))
            .zip(decimal(raw))
            .is_some_and(|(written, original)| written == original)
    })
}

/// Decode one complete Request for the local JSON value profile. Refuse
/// numbers outside that profile before they could round during conversion.
pub fn decode(bytes: &[u8]) -> Result<Value, Invalid> {
    use Invalid::*;
    static REQUEST: OnceLock<jsonschema::Validator> = OnceLock::new();
    let mut reader = serde_json::Deserializer::from_slice(bytes);
    let mut fields = reader
        .deserialize_map(Fields)
        .map_err(|_| MalformedRequest)?;
    reader.end().map_err(|_| MalformedRequest)?;
    let metadata = fields.remove("metadata");
    if fields.values().any(|v| !unique_names(v.get().as_bytes())) {
        return Err(MalformedRequest);
    }
    let mut request = Value::Object(Default::default());
    for (name, raw) in fields {
        request[name] = serde_json::from_str(raw.get()).map_err(|_| MalformedRequest)?;
    }
    if !REQUEST
        .get_or_init(|| compile("Request"))
        .is_valid(&request)
    {
        return Err(MalformedRequest);
    }
    // Core CallerPrincipal has two optional fields, but a participant
    // must supply at least one identity. Do not invent an ID for a name.
    if let Some(participants) = request
        .pointer("/provenance/principals")
        .and_then(Value::as_array)
    {
        if participants
            .iter()
            .any(|p| p.get("id").is_none() && p["displayName"].as_str().is_none_or(str::is_empty))
        {
            return Err(MalformedRequest);
        }
    }
    if let Some(raw) = metadata {
        self::metadata(raw.get().as_bytes())?;
        let value: Value = serde_json::from_str(raw.get()).map_err(|_| InvalidParameter)?;
        if !value.is_object() {
            return Err(InvalidParameter);
        }
        request["metadata"] = value;
    }
    exact_numbers("request", bytes).map_err(|_| InvalidParameter)?;
    Ok(request)
}

#[cfg(test)]
mod tests {
    use super::{Invalid::*, decode, metadata};
    #[test]
    fn closed_caller_evidence() {
        let name = br#"{"arguments":{},"provenance":{"principals":[{"displayName":"A"}]}}"#;
        let participant = &decode(name).unwrap()["provenance"]["principals"][0];
        assert_eq!(participant, &serde_json::json!({"displayName":"A"}));
        for bad in [
            r#"null"#,
            r#"{"message":1}"#,
            r#"{"metadata":[]}"#,
            r#"{"committedAt":"now"}"#,
            r#"{"principals":[{}]}"#,
            r#"{"principals":[{"displayName":""}]}"#,
            r#"{"principals":[{"roles":["author"]}]}"#,
            r#"{"principals":[{"id":"relative"}]}"#,
            r#"{"principals":[{"id":"urn:bad space"}]}"#,
            r#"{"principals":[{"id":"urn:%xx"}]}"#,
            r#"{"principals":[{"id":"urn:a","basis":"channel-authenticated"}]}"#,
            r#"{"principals":[{"id":"urn:a","roles":[false]}]}"#,
            r#"{"principals":[{"id":"urn:a","displayName":null}]}"#,
            r#"{"principals":[{"id":"urn:a","i\u0064":"urn:b"}]}"#,
        ] {
            let raw = format!(r#"{{"arguments":{{}},"provenance":{bad}}}"#);
            assert!(decode(raw.as_bytes()).is_err(), "{bad}");
        }
    }
    #[test]
    fn undeclared_metadata() {
        assert!(metadata(br#"{"X":null,"x":[1,{"outputMode":true}]}"#).is_ok());
        for raw in [
            r#"{"OutputMODE":false}"#,
            r#"{"x":{"v":1,"\u0076":2}}"#,
            "null",
            "[]",
        ] {
            assert_eq!(metadata(raw.as_bytes()), Err(InvalidParameter));
            let wire = format!(r#"{{"arguments":{{}},"metadata":{raw}}}"#);
            assert_eq!(decode(wire.as_bytes()), Err(InvalidParameter));
        }
    }
    #[test]
    fn request_precedes_metadata_and_support() {
        for bad in [
            r#"{}"#,
            r#"{"arguments":null}"#,
            r#"{"arguments":[]}"#,
            r#"{"arguments":{},"argumen\u0074s":{}}"#,
            r#"{"metadata":{"m":0,"m":1},"arguments":{"n":0,"\u006e":1}}"#,
            r#"{"arguments":{},"idempotencyKey":"a.b","metadata":false}"#,
            r#"{"arguments":{},"calledBy":null}"#,
            r#"{"arguments":{},"causedBy":false}"#,
            r#"{"arguments":{},"extra":0}"#,
            r#"{"arguments":{}}{}"#,
        ] {
            assert_eq!(decode(bad.as_bytes()), Err(MalformedRequest), "{bad}");
        }
        for bad in [
            r#"{"arguments":{},"metadata":null}"#,
            r#"{"arguments":{},"metadata":{"m":0,"\u006d":1}}"#,
            r#"{"arguments":{"nested":[900719925474099312345]}}"#,
        ] {
            assert_eq!(decode(bad.as_bytes()), Err(InvalidParameter), "{bad}");
        }
        let ok = r#"{"arguments":{"n":null,"b":false},"metadata":{"x":[1,null]},"causedBy":"p","idempotencyKey":"x_y-1"}"#;
        assert_eq!(
            decode(ok.as_bytes()).unwrap(),
            serde_json::from_str::<serde_json::Value>(ok).unwrap()
        );
    }
}

#[test]
fn admission_checks_actual_decimal_spelling() {
    let parse = |n: &str| decode(format!(r#"{{"arguments":{{"nested":[{n}]}}}}"#).as_bytes());
    for raw in [
        "1000000000000000.3",
        "-1000000000000000.3",
        "1000000000000001.3",
        "10000000000000003e-1",
        "-10000000000000003e-1",
        "1000000000000000.2",
        "9007199254740993.1",
    ] {
        assert_eq!(parse(raw), Err(Invalid::InvalidParameter), "{raw}");
    }
    for raw in [
        "1000000000000000.4",
        "-1000000000000000.4",
        "1.0000000000000001e18",
        "0.1",
        "9007199254740993",
        r#""1000000000000000.3""#,
    ] {
        assert!(parse(raw).is_ok(), "{raw}");
    }
}
