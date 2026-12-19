use super::*;

pub fn validate(shape: &Value, body: &Value) -> Result<()> {
    for role in ["title", "body"] {
        if let Some(field) = shape[format!("{role}Property")].as_str() {
            let valid = match body.get(field) {
                None => shape[role]["optional"] == true,
                Some(Value::Null) => shape[role]["nullable"] == true,
                Some(v) => v.is_string(),
            };
            if !valid {
                return Err("invalid designated value".into());
            }
        }
    }
    Ok(())
}

// The harness supplies a fully readable body. Only remove values actually promoted.
pub fn markdown(doc: &Value, shape: &Value) -> Result<String> {
    let mut front = doc["body"]
        .as_object()
        .ok_or("object body required")?
        .clone();
    let mut text = String::new();
    if let Some(title) = doc["title"].as_str() {
        front.remove(string(shape, "titleProperty")?);
        text.push_str("# ");
        let mut newline = false;
        for ch in title.chars() {
            if matches!(ch, '\r' | '\n') {
                if !newline {
                    text.push(' ')
                }
                newline = true;
            } else {
                newline = false;
                if ch.is_ascii_punctuation() {
                    text.push('\\')
                }
                text.push(ch);
            }
        }
    }
    if let Some(body) = doc["bodyText"].as_str() {
        front.remove(string(shape, "bodyProperty")?);
        if !text.is_empty() && !body.is_empty() {
            text.push_str("\n\n")
        }
        text.push_str(body);
    }
    Ok(format!(
        "---\n{}\n---\n{text}",
        serde_json::to_string(&front)?
    ))
}
