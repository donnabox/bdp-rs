//! Render validated Show front matter without guessing roles from field names.
use super::{Answer, IsTerminal, Result, emit, stdout, write_bytes};
use anyhow::Context;
use serde_json::value::RawValue;
use std::{collections::BTreeMap, fmt::Write};

pub(crate) fn emit_show(answer: Answer, markdown: bool) -> Result<()> {
    if markdown
        && stdout().is_terminal()
        && answer.status == 200
        && answer.bytes.starts_with(b"---\n")
    {
        write_bytes(sheet(std::str::from_utf8(&answer.bytes)?)?.as_bytes())
    } else {
        emit(answer, markdown)
    }
}

type Fields<'a> = BTreeMap<String, &'a RawValue>;

fn field(out: &mut String, group: &str, key: &str, raw: &RawValue) -> Result<()> {
    write!(out, "{group}{}: ", key.escape_debug())?;
    for ch in raw.get().chars() {
        if matches!(ch, '"' | '\\' | '\'') {
            out.push(ch);
        } else {
            out.extend(ch.escape_debug());
        }
    }
    out.push('\n');
    Ok(())
}

fn sheet(source: &str) -> Result<String> {
    let (front, prose) = source
        .strip_prefix("---\n")
        .and_then(|s| s.split_once("\n---\n"))
        .context("missing front matter")?;
    let mut body: Fields = serde_json::from_str(front)?;
    let mut envelope: Fields =
        serde_json::from_str(body.remove("$bdp").context("missing envelope")?.get())?;
    let id: Fields = serde_json::from_str(envelope.remove("id").context("missing ID")?.get())?;
    let name: String = serde_json::from_str(id.get("id").context("missing ID")?.get())?;
    let kind: String = serde_json::from_str(body.remove("type").context("missing type")?.get())?;
    const RULE: &str = "========================\n";
    let mut out = format!(
        "{RULE}ID: {}\nType: {}\n",
        name.escape_debug(),
        kind.escape_debug()
    );
    for (key, value) in id {
        if key != "id" {
            field(&mut out, "id.", &key, value)?;
        }
    }
    if let Some(escaped) = envelope.remove("fields") {
        body.extend(serde_json::from_str::<Fields>(escaped.get())?);
    }
    let property = envelope.remove("bodyProperty");
    let omitted = envelope.remove("bodyOmitted").is_some();
    let inline = envelope.contains_key("body");
    for (key, value) in envelope {
        field(&mut out, "", &key, value)?;
    }
    if !omitted && !inline && property.is_none() && body.is_empty() {
        out.push_str("body: {}\n");
    }
    for (key, value) in body {
        field(&mut out, "body.", &key, value)?;
    }
    if let Some(marker) = property {
        let key: String = serde_json::from_str(marker.get())?;
        field(
            &mut out,
            "body.",
            &key,
            &serde_json::value::to_raw_value(prose)?,
        )?;
    }
    out.push_str(RULE);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::sheet;

    #[test]
    fn only_returned_properties_and_literal_text() {
        let render = |meta: &str, fields: &str, prose: &str| {
            sheet(&format!(
                r#"---
{{"$bdp":{{"id":{{"id":"a\u001b"}},"authority":"urn:a"{meta}}},"type":"Note"{fields}}}
---
{prose}"#
            ))
            .unwrap()
        };
        assert!(!render(r#","bodyOmitted":true"#, "", "generated").contains("body"));
        assert!(render("", "", "generated").contains("body: {}"));
        assert!(!render("", "", "generated").contains("generated"));
        let view = render(
            r#","fields":{"type":false,"$bdp":null},"bodyProperty":"text""#,
            r#","x":[0,"",{},[],900719925474099312345]"#,
            "hi\n---\n\x1b",
        );
        assert!(!view.contains('\x1b'));
        assert!(view.contains("body.type: false\n"));
        assert!(view.contains("body.$bdp: null\n"));
        assert!(view.contains(r#"body.x: [0,"",{},[],900719925474099312345]"#));
        assert!(view.contains(r#"body.text: "hi\n---\n\u001b""#));
    }
}
