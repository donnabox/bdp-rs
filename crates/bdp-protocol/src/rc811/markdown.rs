//! Local JSON-compatible front matter. Validate structured identity and
//! bounds without reserializing the displayed bytes or interpreting links.
use super::{checked, Answer, Url, Value, VERSION};
use crate::server::operation::unique_names;

pub(super) async fn get(http: &reqwest::Client, url: Url) -> Result<Answer, String> {
    let response = http
        .get(url)
        .header("Accept", "text/markdown")
        .header("BDP-Version", VERSION)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if response.status() != 200 {
        return checked(response, false).await;
    }
    let h = response.headers();
    if h.get_all("bdp-version").iter().count() != 1
        || h["bdp-version"] != VERSION
        || h.get_all("content-type").iter().count() != 1
        || !h["content-type"].to_str().is_ok_and(|t| {
            t.split(';')
                .next()
                .unwrap()
                .trim()
                .eq_ignore_ascii_case("text/markdown")
        })
    {
        return Err("wrong Markdown response headers".into());
    }
    let bytes = response.bytes().await.map_err(|e| e.to_string())?.to_vec();
    Ok(Answer {
        status: 200,
        bytes,
        terminal_fault: None,
        links: vec![],
    })
}

pub(super) fn value(bytes: &[u8], show: bool) -> Result<Value, String> {
    let (front, prose) = std::str::from_utf8(bytes)
        .ok()
        .and_then(|s| s.strip_prefix("---\n"))
        .and_then(|s| s.split_once("\n---\n"))
        .ok_or("invalid Markdown framing")?;
    if !unique_names(front.as_bytes()) {
        return Err("duplicate Markdown field".into());
    }
    let doc: Value = serde_json::from_str(front).map_err(|_| "expected local JSON front matter")?;
    if !show {
        return Ok(doc);
    }
    let mut fields = doc.as_object().ok_or("missing fields")?.clone();
    let mut metadata = fields
        .remove("$bdp")
        .and_then(|v| v.as_object().cloned())
        .ok_or("missing envelope")?;
    if metadata.contains_key("type")
        || metadata.contains_key("bodyOmitted")
        || metadata.contains_key("bodyProperty")
        || !prose.is_empty()
    {
        return Err("unexpected local Show projection".into());
    }
    metadata.insert("type".into(), fields.remove("type").ok_or("missing type")?);
    if metadata.contains_key("body") {
        if !fields.is_empty() || metadata.contains_key("fields") || metadata["body"].is_object() {
            return Err("conflicting Show fields".into());
        }
    } else {
        if let Some(escaped) = metadata.remove("fields") {
            for (k, v) in escaped.as_object().ok_or("invalid escaped fields")? {
                if !matches!(k.as_str(), "type" | "$bdp") {
                    return Err("invalid escaped name".into());
                }
                fields.insert(k.clone(), v.clone());
            }
        }
        metadata.insert("body".into(), Value::Object(fields));
    }
    Ok(Value::Object(metadata))
}

#[test]
fn projection() {
    let valid = br#"---
{"type":"Note","a":1,"$bdp":{"id":{"id":"a"},"fields":{"type":false,"$bdp":null}}}
---
"#;
    assert_eq!(
        value(valid, true).unwrap()["body"],
        serde_json::json!({"a":1,"type":false,"$bdp":null})
    );
    for front in [
        r#"{"type":"Note","$bdp":{"bodyOmitted":true}}"#,
        r#"{"type":"Note","$bdp":{"id":1,"id":2}}"#,
        r#"{"type":"Note","a":1,"$bdp":{"body":false}}"#,
    ] {
        assert!(value(format!("---\n{front}\n---\n").as_bytes(), true).is_err());
    }
}
