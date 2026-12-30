//! Protocol §3.5. Keep caller metadata off bootstrap requests.
use super::{Value, request};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::value::RawValue;
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write;

#[derive(Default, Clone)]
pub struct Metadata(BTreeMap<String, Box<RawValue>>);
impl std::str::FromStr for Metadata {
    type Err = String;
    fn from_str(raw: &str) -> Result<Self, String> {
        request::metadata(raw.as_bytes()).map_err(|_| "invalid or duplicate request metadata")?;
        serde_json::from_str(raw)
            .map(Self)
            .map_err(|_| "expected a metadata object".into())
    }
}

// Preserve number tokens, including those outside the binary64 exact range.
fn ascii(raw: &str) -> String {
    let mut result = String::new();
    let (mut quoted, mut escaped) = (false, false);
    for ch in raw.chars() {
        if !quoted && ch.is_ascii_whitespace() {
            continue;
        }
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            quoted = !quoted;
        }
        if ch.is_ascii() && ch != '\u{7f}' {
            result.push(ch);
        } else {
            for unit in ch.encode_utf16(&mut [0; 2]) {
                write!(&mut result, "\\u{unit:04x}").unwrap();
            }
        }
    }
    result
}

fn valid_type(t: &Value) -> bool {
    match t["kind"].as_str() {
        Some("scalar") => {
            matches!(
                t["of"].as_str(),
                Some("bool" | "integer" | "number" | "string")
            ) && t.get("constraints").is_none()
        }
        Some("union") => t["options"].as_array().is_some_and(|opts| {
            let mut strings = HashSet::new();
            let (mut null, mut scalar) = (false, false);
            for opt in opts {
                match opt["kind"].as_str() {
                    Some("literal") if opt["value"].is_null() && !null => null = true,
                    Some("literal")
                        if opt["value"].is_string() && strings.insert(&opt["value"]) => {}
                    Some("scalar") if !scalar && valid_type(opt) => scalar = true,
                    _ => return false,
                }
            }
            if scalar {
                null && strings.is_empty()
            } else {
                !strings.is_empty()
            }
        }),
        _ => false,
    }
}

// Integer is a mathematical property of the JSON number. Neither a
// machine-word range check nor a rounded floating-point value is sufficient.
fn accepts(t: &Value, raw: &RawValue) -> bool {
    let text = raw.get();
    let numeric = matches!(text.as_bytes().first(), Some(b'-' | b'0'..=b'9'));
    match t["kind"].as_str() {
        Some("literal") => serde_json::from_str::<Value>(text).is_ok_and(|v| t["value"] == v),
        Some("union") => t["options"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| accepts(t, raw)),
        _ => match t["of"].as_str() {
            Some("string") => serde_json::from_str::<String>(text).is_ok(),
            Some("bool") => matches!(text, "true" | "false"),
            Some("integer") => {
                numeric && bdp_primitives::decimal(text).is_some_and(|(_, _, power)| power >= 0)
            }
            Some("number") => numeric,
            _ => false,
        },
    }
}

#[derive(serde::Deserialize)]
struct Declarations<'a> {
    #[serde(default, borrow, rename = "requestMetadata")]
    request: Vec<BTreeMap<String, &'a RawValue>>,
}

// Value equality alone can miss a declaration change above binary64 precision.
pub(super) fn check_defaults(pair: &[u8], caps: &[u8]) -> Result<(), String> {
    #[derive(serde::Deserialize)]
    struct Pair<'a> {
        #[serde(borrow)]
        capabilities: Declarations<'a>,
    }
    let old: Pair = serde_json::from_slice(pair).map_err(|e| e.to_string())?;
    let new: Declarations = serde_json::from_slice(caps).map_err(|e| e.to_string())?;
    // Structural equality (including presence, order and nonnumeric defaults)
    // was checked by discovery_pair.
    for (a, b) in old.capabilities.request.iter().zip(&new.request) {
        if let (Some(x), Some(y)) = (a.get("default"), b.get("default")) {
            if x.get() != y.get() && matches!(x.get().as_bytes().first(), Some(b'-' | b'0'..=b'9'))
            {
                let n = bdp_primitives::decimal(x.get()).ok_or("unsupported metadata exponent")?;
                if Some(n) != bdp_primitives::decimal(y.get()) {
                    return Err("metadata default changed during discovery".into());
                }
            }
        }
    }
    Ok(())
}

pub(super) fn validate(doc: &Value, bytes: &[u8]) -> Result<(), String> {
    let raw: Declarations =
        serde_json::from_slice(bytes).map_err(|_| "invalid metadata declarations")?;
    for key in ["requestMetadata", "replyMetadata"] {
        let mut seen = HashSet::new();
        for (i, d) in doc[key].as_array().into_iter().flatten().enumerate() {
            let name = d["name"].as_str().ok_or("missing metadata name")?;
            if !name.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                || name.eq_ignore_ascii_case("outputMode")
                || !seen.insert(name.to_ascii_lowercase())
                || !valid_type(&d["type"])
                || (d.get("default").is_some()
                    && (key == "replyMetadata"
                        || !raw
                            .request
                            .get(i)
                            .and_then(|fields| fields.get("default"))
                            .is_some_and(|v| accepts(&d["type"], v))))
            {
                return Err("invalid or unsupported metadata declaration".into());
            }
        }
    }
    Ok(())
}

/// Prepared for one selected Call only. Undeclared keys are body-only.
#[derive(Default, Clone)]
pub(super) struct Post {
    pub headers: HeaderMap,
    pub suffix: String,
}

impl Metadata {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub(super) fn target(&self, caps: &Value) -> Result<HeaderMap, String> {
        let headers = self.fields(caps)?;
        for d in caps["requestMetadata"].as_array().into_iter().flatten() {
            let name = d["name"].as_str().ok_or("invalid metadata declaration")?;
            if d["required"] == true && d.get("default").is_none() && !self.0.contains_key(name) {
                return Err(format!("missing required request metadata {name}"));
            }
        }
        Ok(headers)
    }

    pub(super) fn post(&self, caps: &Value, principal: Option<&str>) -> Result<Post, String> {
        let mut headers = self.target(caps)?;
        headers.remove("bdp-request-metadata");
        let mut suffix = String::new();
        if !self.is_empty() {
            let values = serde_json::to_string(&self.0).map_err(|_| "invalid request metadata")?;
            write!(suffix, r#","metadata":{values}"#).unwrap();
        }
        if let Some(evidence) = principal {
            serde_json::from_str::<&RawValue>(evidence).map_err(|_| "invalid caller evidence")?;
            let envelope = format!(r#"{{"arguments":{{}},"provenance":{evidence}}}"#);
            request::decode(envelope.as_bytes()).map_err(|_| "invalid caller evidence")?;
            write!(suffix, r#","provenance":{evidence}"#).unwrap();
        }
        Ok(Post { headers, suffix })
    }

    pub(super) fn fields(&self, doc: &Value) -> Result<HeaderMap, String> {
        let mut headers = HeaderMap::new();
        let mut other: BTreeMap<_, _> = self.0.iter().map(|(k, v)| (k.as_str(), v)).collect();
        for d in doc["requestMetadata"].as_array().into_iter().flatten() {
            let name = d["name"].as_str().unwrap();
            // Bootstrap and directly requested indexes waive missing values.
            if let Some(raw) = other.remove(name) {
                if !accepts(&d["type"], raw) {
                    return Err(format!("invalid metadata value for {name}"));
                }
                let field = HeaderName::from_bytes(format!("bdp-meta-{name}").as_bytes())
                    .map_err(|_| "invalid metadata name")?;
                let mut value = HeaderValue::from_str(&ascii(raw.get()))
                    .map_err(|_| "invalid metadata scalar")?;
                value.set_sensitive(true);
                headers
                    .try_insert(field, value)
                    .map_err(|_| "too many metadata fields")?;
            }
        }
        if !other.is_empty() {
            let raw = serde_json::to_string(&other).map_err(|_| "invalid metadata")?;
            let mut value =
                HeaderValue::from_str(&ascii(&raw)).map_err(|_| "invalid metadata field")?;
            value.set_sensitive(true);
            headers
                .try_insert("bdp-request-metadata", value)
                .map_err(|_| "too many metadata fields")?;
        }
        Ok(headers)
    }
}

/// Whole and terminal Replies carry declared values in the body. The
/// caller has already checked unique names throughout the original JSON.
pub(super) fn reply_body(caps: &Value, bytes: &[u8]) -> bool {
    let Some(declarations) = caps["replyMetadata"].as_array() else {
        return true;
    };
    #[derive(serde::Deserialize)]
    struct Reply<'a> {
        #[serde(default, borrow)]
        metadata: BTreeMap<String, &'a RawValue>,
    }
    let Ok(reply) = serde_json::from_slice::<Reply<'_>>(bytes) else {
        return false;
    };
    declarations.iter().all(|d| {
        let Some(name) = d["name"].as_str() else {
            return false;
        };
        match reply.metadata.get(name) {
            Some(value) => accepts(&d["type"], value),
            None => d["required"] != true,
        }
    })
}

pub(super) fn reply(doc: &Value, headers: &HeaderMap) -> Result<(), String> {
    let mut seen = HashSet::new();
    let mut declared = BTreeMap::new();
    for d in doc["replyMetadata"].as_array().into_iter().flatten() {
        declared.insert(d["name"].as_str().unwrap().to_ascii_lowercase(), d);
    }
    for (field, value) in headers {
        let Some(key) = field.as_str().strip_prefix("bdp-meta-") else {
            continue;
        };
        let d = declared.get(key).ok_or("unknown reply metadata")?;
        let v: &RawValue = serde_json::from_str(value.to_str().map_err(|_| "non-ASCII metadata")?)
            .map_err(|_| "invalid metadata field")?;
        if !seen.insert(key) || !accepts(&d["type"], v) {
            return Err("invalid or repeated reply metadata".into());
        }
    }
    if declared
        .iter()
        .any(|(k, d)| d["required"] == true && !seen.contains(k.as_str()))
    {
        return Err("missing required reply metadata".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exact_keys_and_json_scalars() {
        let doc = json!({"requestMetadata":[
            {"name":"n","type":{"kind":"scalar","of":"integer"}},
            {"name":"choice","type":{"kind":"union","options":[{"kind":"literal","value":"a"},{"kind":"literal","value":null}]}},
            {"name":"flag","type":{"kind":"scalar","of":"bool"},"default":true}
        ]});
        validate(&doc, doc.to_string().as_bytes()).unwrap();
        let m: Metadata = r#"{"n":0,"N":[null, {"π":false}], "flag":false,"choice":null}"#
            .parse()
            .unwrap();
        let h = m.fields(&doc).unwrap();
        assert_eq!(h.len(), 4);
        assert_eq!(h["bdp-meta-n"], "0");
        assert_eq!(h["bdp-meta-flag"], "false");
        assert_eq!(h["bdp-meta-choice"], "null");
        assert_eq!(
            h["bdp-request-metadata"],
            r#"{"N":[null,{"\u03c0":false}]}"#
        );
        assert!(Metadata::default().fields(&doc).unwrap().is_empty());
        for input in [r#"{"choice":"b"}"#, r#"{"n":false}"#, r#"{"flag":null}"#] {
            assert!(input.parse::<Metadata>().unwrap().fields(&doc).is_err());
        }
        for name in ["N", "not_valid", "OutputMode", "1name", ""] {
            let mut invalid = doc.clone();
            invalid["requestMetadata"][1]["name"] = json!(name);
            assert!(validate(&invalid, invalid.to_string().as_bytes()).is_err());
        }
        let mut invalid = doc.clone();
        invalid["replyMetadata"] = invalid["requestMetadata"].take();
        assert!(validate(&invalid, invalid.to_string().as_bytes()).is_err());
    }
}
