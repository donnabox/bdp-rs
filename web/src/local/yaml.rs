// Emit the JSON value as YAML 1.2 block collections. Retain numeric tokens
// verbatim, including when the source is an already encoded RawValue.
use serde_json::value::RawValue;
use std::collections::BTreeMap;

fn scalar(s: &str) -> String {
    let ambiguous = matches!(
        s.to_ascii_lowercase().as_str(),
        "true" | "false" | "null" | "yes" | "no" | "on" | "off" | "y" | "n"
    );
    if !ambiguous
        && s.starts_with(|c: char| c.is_ascii_alphabetic() || c == '$' || c == '_')
        && !s.ends_with(' ')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" _.$/-".contains(&b))
    {
        return s.to_owned();
    }
    // JSON double-quoted strings are YAML scalars. Also escape YAML line breaks
    // and control characters that JSON permits literally.
    let mut out = String::new();
    for c in serde_json::to_string(s).unwrap().chars() {
        if matches!(
            c,
            '\u{7f}'..='\u{9f}' | '\u{2028}' | '\u{2029}' | '\u{feff}' | '\u{fffe}' | '\u{ffff}'
        ) {
            out.push_str(&format!("\\u{:04x}", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

fn emit(raw: &RawValue, out: &mut String, indent: usize, first: &str) {
    let text = raw.get();
    let next = format!("\n{}", " ".repeat(indent));
    let mut sep = first;
    match text.as_bytes()[0] {
        b'{' => {
            let fields: BTreeMap<String, &RawValue> = serde_json::from_str(text).unwrap();
            if !fields.is_empty() {
                for (k, v) in fields {
                    out.push_str(sep);
                    let key = scalar(&k);
                    if key.len() > 1000 {
                        out.push_str("? ");
                    }
                    out.push_str(&key);
                    if key.len() > 1000 {
                        out.push_str(&next);
                    }
                    out.push(':');
                    emit(v, out, indent + 2, &format!("{}  ", next));
                    sep = &next;
                }
                return;
            }
        }
        b'[' => {
            let items: Vec<&RawValue> = serde_json::from_str(text).unwrap();
            if !items.is_empty() {
                for item in items {
                    out.push_str(sep);
                    out.push('-');
                    emit(item, out, indent + 2, " ");
                    sep = &next;
                }
                return;
            }
        }
        _ => {}
    }
    if indent > 0 {
        out.push(' ');
    }
    match text.as_bytes()[0] {
        b'"' => out.push_str(&scalar(&serde_json::from_str::<String>(text).unwrap())),
        b'{' => out.push_str("{}"),
        b'[' => out.push_str("[]"),
        _ => out.push_str(text),
    }
}
pub(super) fn block(value: &impl serde::Serialize) -> String {
    let raw = serde_json::value::to_raw_value(value).unwrap();
    let mut out = String::new();
    emit(&raw, &mut out, 0, "");
    out
}
