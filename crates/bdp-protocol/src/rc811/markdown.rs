//! Protocol front matter. Validate structured identity and
//! bounds without reserializing the displayed bytes or interpreting links.
use super::{Answer, VERSION, Value, checked};

pub(super) async fn receive(response: reqwest::Response) -> Result<Answer, String> {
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

// Keep the source for delivery and put only structured data through the
// existing discovery validation. Only the root may extract a verbatim body.
pub(super) fn discovery_source(answer: &mut Answer, root: bool) -> Result<String, String> {
    use serde_json::value::RawValue;
    use std::collections::BTreeMap;
    let source = String::from_utf8(std::mem::take(&mut answer.bytes))
        .map_err(|_| "invalid discovery UTF-8")?;
    let (front, prose) = super::markdown_parts(&source)?;
    let mut fields: BTreeMap<String, &RawValue> =
        serde_json::from_str(&front).map_err(|_| "invalid discovery document")?;
    if let Some(marker) = fields.remove("$bdp") {
        let value: Value = serde_json::from_str(marker.get()).map_err(|_| "invalid marker")?;
        if !root
            || value != serde_json::json!({"bodyProperty":"about"})
            || fields.contains_key("about")
        {
            return Err("invalid discovery body marker".into());
        }
        let about = serde_json::value::to_raw_value(prose).map_err(|e| e.to_string())?;
        fields.insert("about".into(), &about);
        answer.bytes = serde_json::to_vec(&fields).map_err(|e| e.to_string())?;
    } else {
        if root && (!prose.is_empty() || fields.contains_key("about")) {
            return Err("expected verbatim about extraction".into());
        }
        answer.bytes = front.as_bytes().to_vec();
    }
    Ok(source)
}

// After validating a Page, carry the original row tokens across windows.
// Parsing through Value would round numbers wider than a machine word.
pub(super) fn page_rows(bytes: &[u8]) -> Result<Vec<Box<serde_json::value::RawValue>>, String> {
    #[derive(serde::Deserialize)]
    struct Page {
        items: Vec<Box<serde_json::value::RawValue>>,
    }
    let (front, _) =
        super::markdown_parts(std::str::from_utf8(bytes).map_err(|_| "invalid UTF-8")?)?;
    Ok(serde_json::from_str::<Page>(&front)
        .map_err(|_| "invalid Page rows")?
        .items)
}

pub(super) fn value(bytes: &[u8], show: bool) -> Result<Value, String> {
    let (front, prose) =
        super::markdown_parts(std::str::from_utf8(bytes).map_err(|_| "invalid UTF-8")?)?;
    let doc: Value = serde_json::from_str(&front).map_err(|_| "invalid decoded Markdown")?;
    if !show {
        return Ok(doc);
    }
    let mut fields = doc.as_object().ok_or("missing fields")?.clone();
    let mut metadata = fields
        .remove("$bdp")
        .and_then(|v| v.as_object().cloned())
        .ok_or("missing envelope")?;
    let property = metadata.remove("bodyProperty");
    // A visible type authority permits a generated summary. Never read it
    // back as body data. A hidden authority is not evidence of a designation.
    let typed = metadata.get("authority").is_some_and(Value::is_string);
    let retired = metadata.get("retired").is_some_and(|v| v == true);
    if metadata.contains_key("type")
        || metadata.contains_key("projection")
        || (property.is_none() && !prose.is_empty() && (!typed || retired))
        || (property.is_some() && metadata.get("authority").is_some_and(Value::is_null))
    {
        return Err("unexpected local Show projection".into());
    }
    metadata.insert("type".into(), fields.remove("type").ok_or("missing type")?);
    // Keep absence distinct from both an empty object and a null body.
    // The caller checks whether the requested selector permits absence.
    if let Some(omitted) = metadata.remove("bodyOmitted") {
        if omitted != true
            || property.is_some()
            || metadata.contains_key("body")
            || metadata.contains_key("fields")
            || !fields.is_empty()
        {
            return Err("conflicting omitted body".into());
        }
        return Ok(Value::Object(metadata));
    }
    if metadata.contains_key("body") {
        if property.is_some()
            || !fields.is_empty()
            || metadata.contains_key("fields")
            || metadata["body"].is_object()
        {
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
        if let Some(marker) = property {
            let key = marker
                .as_str()
                .filter(|k| crate::route::rc8::name_segment(k))
                .ok_or("invalid body property")?;
            if fields.contains_key(key) || retired {
                return Err("conflicting body property".into());
            }
            fields.insert(key.into(), Value::String(prose.into()));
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
        r#"{"type":"Note","$bdp":{"bodyOmitted":false}}"#,
        r#"{"type":"Note","$bdp":{"bodyOmitted":true,"fields":{}}}"#,
        r#"{"type":"Note","x":1,"$bdp":{"bodyOmitted":true}}"#,
        r#"{"type":"Note","x":1,"$bdp":{"bodyProperty":"x"}}"#,
        r#"{"type":"Note","$bdp":{"bodyProperty":null}}"#,
        r#"{"type":"Note","$bdp":{"bodyProperty":"@"}}"#,
        r#"{"type":"Note","$bdp":{"bodyProperty":"x","body":false}}"#,
        r#"{"type":"Note","$bdp":{"id":1,"id":2}}"#,
        r#"{"type":"Note","a":1,"$bdp":{"body":false}}"#,
    ] {
        assert!(value(format!("---\n{front}\n---\n").as_bytes(), true).is_err());
    }
}

#[test]
fn literal_projection() {
    let omitted = value(
        b"---\n{\"type\":\"Note\",\"$bdp\":{\"bodyOmitted\":true}}\n---\n",
        true,
    )
    .unwrap();
    assert!(omitted.get("body").is_none());
    for key in ["%40", "~1", "$bdp", "type"] {
        for text in ["", "   ", "  first\r\n---\nlast  "] {
            let doc = serde_json::json!({"type":"Note","$bdp":{"bodyProperty":key}});
            let row = value(format!("---\n{doc}\n---\n{text}").as_bytes(), true).unwrap();
            assert_eq!(row["body"], serde_json::json!({(key): text}));
        }
    }
}

#[test]
fn generated_summary_is_not_data() {
    let mut doc =
        serde_json::json!({"type":"Note","title":"actual","$bdp":{"authority":"urn:test"}});
    let read = |d: &Value| value(format!("---\n{d}\n---\n# Other\n").as_bytes(), true);
    assert_eq!(
        read(&doc).unwrap()["body"],
        serde_json::json!({"title":"actual"})
    );
    doc["$bdp"]["retired"] = Value::Bool(true);
    assert!(read(&doc).is_err());
    doc["$bdp"] = serde_json::json!({"authority":null});
    assert!(read(&doc).is_err());
    doc["$bdp"]["bodyProperty"] = Value::String("text".into());
    assert!(read(&doc).is_err());
}

#[test]
fn page_rows_keep_nested_tokens_and_ignore_prose() {
    let item = r#"{"body":[null,false,0,900719925474099312345]}"#;
    let page = format!("---\n{{\"items\":[{item}]}}\n---\nsummary");
    let rows = page_rows(page.as_bytes()).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get(), item);
}

#[cfg(test)]
mod yaml_reader {
    use super::*;
    #[test]
    fn block_and_flow_page_tokens() {
        for input in [
            "items:\n  - {id: {id: a}, n: 007, flag: no}",
            "{items: [{id: {id: a}, n: 007, flag: no}]}",
        ] {
            let bytes = format!("---\n{input}\n---\n");
            let rows = page_rows(bytes.as_bytes()).unwrap();
            assert_eq!(rows[0].get(), r#"{"id":{"id":"a"},"n":7,"flag":"no"}"#);
        }
    }
}
