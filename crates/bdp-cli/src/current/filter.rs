//! Core CLI predicates. Parse a JSON value before looking for the next
//! separator, and keep conditions in the order supplied by the caller.
use super::{Refusal, Result, edits};
use serde_json::{Value, json, value::RawValue};

fn invalid() -> Refusal {
    Refusal("expected --where '[not] PATH OP JSON [and ...]'".into())
}

fn value<'a>(s: &mut &'a str) -> Result<Value> {
    let mut parser = serde_json::Deserializer::from_str(s).into_iter::<&RawValue>();
    let raw = parser.next().ok_or_else(invalid)?.map_err(|_| invalid())?;
    *s = &s[parser.byte_offset()..];
    edits::parse(raw.get())
}

fn space(s: &mut &str) -> Result<()> {
    if !s.starts_with(char::is_whitespace) {
        return Err(invalid().into());
    }
    *s = s.trim_start();
    Ok(())
}

fn path(s: &mut &str) -> Result<Vec<String>> {
    let mut fields = Vec::new();
    let literal = s.starts_with('[');
    loop {
        let key = if let Some(rest) = s.strip_prefix('[') {
            *s = rest;
            let Value::String(k) = value(s)? else {
                return Err(invalid().into());
            };
            *s = s.strip_prefix(']').ok_or_else(invalid)?;
            k
        } else {
            let n = s
                .find(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
                .unwrap_or(s.len());
            let k = s[..n].to_owned();
            *s = &s[n..];
            k
        };
        if key.is_empty() || matches!(key.as_str(), "." | "..") {
            return Err(invalid().into());
        }
        fields.push(key);
        if let Some(rest) = s.strip_prefix('.') {
            if rest.starts_with('[') {
                return Err(invalid().into());
            }
            *s = rest;
        } else if !s.starts_with('[') {
            break;
        }
    }
    if literal
        || !matches!(
            fields[0].as_str(),
            "id" | "type"
                | "body"
                | "metadata"
                | "authority"
                | "provenance"
                | "createdAt"
                | "current"
                | "retired"
                | "storageClass"
                | "transaction"
        )
    {
        fields.insert(0, "body".into());
    }
    Ok(fields)
}

pub(super) fn parse(flags: &[String]) -> Result<Vec<Value>> {
    let mut conditions = Vec::new();
    for flag in flags {
        let mut s = flag.trim();
        loop {
            let negated = s
                .strip_prefix("not")
                .is_some_and(|rest| rest.starts_with(char::is_whitespace));
            if negated {
                s = s[3..].trim_start();
            }
            let field = path(&mut s)?;
            space(&mut s)?;
            let (token, rest) = s.split_once(char::is_whitespace).ok_or_else(invalid)?;
            let op = match token {
                "=" => "eq",
                "!=" => "ne",
                "<" => "lt",
                "<=" => "le",
                ">" => "gt",
                ">=" => "ge",
                "in" => "in",
                _ => return Err(invalid().into()),
            };
            s = rest.trim_start();
            let operand = value(&mut s)?;
            if op == "in" && !operand.is_array() {
                return Err(invalid().into());
            }
            let test = json!({"kind":"compare","field":field,"op":op,"value":operand});
            conditions.push(if negated {
                json!({"kind":"not","condition":test})
            } else {
                test
            });
            if s.is_empty() {
                break;
            }
            space(&mut s)?;
            s = s.strip_prefix("and").ok_or_else(invalid)?;
            space(&mut s)?;
        }
    }
    Ok(conditions)
}

#[test]
fn ordered_comparisons() {
    let args = parse(&[
        r#"title = "A and B" and metadata["Case.Key"] != null"#.into(),
        r#"not count in [42, 43]"#.into(),
        r#"["type"] = true"#.into(),
    ])
    .unwrap();
    assert_eq!(
        json!(args),
        json!([
            {"kind":"compare","field":["body","title"],"op":"eq","value":"A and B"},
            {"kind":"compare","field":["metadata","Case.Key"],"op":"ne","value":null},
            {"kind":"not","condition":{"kind":"compare","field":["body","count"],"op":"in","value":[42,43]}},
            {"kind":"compare","field":["body","type"],"op":"eq","value":true}
        ])
    );
    for flag in [
        "",
        "count =",
        "not (count = 43)",
        "count in 43",
        "count = 43 OR count = 42",
        "count = 43 and",
        "count = 43 and and active = true",
        "count = unquoted",
        "count = NaN",
        "count = 43 trailing",
        "a..b = 3",
        "a/../b = 4",
        "a = 9007199254740993.1",
        r#"a = {"x":1,"x":2}"#,
    ] {
        assert!(parse(&[flag.into()]).is_err(), "{flag}");
    }
}
