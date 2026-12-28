//! Installed, unsized List delivers an array in Markdown front matter.
//! The wire client has already checked the selected success or early settlement.
use super::{Answer, IsTerminal, Result, emit, stdout, write_bytes};
use anyhow::Context;
use serde_json::value::RawValue;
use std::collections::BTreeMap;

pub(crate) fn emit_list(answer: Answer, markdown: bool) -> Result<()> {
    if markdown
        && stdout().is_terminal()
        && answer.status == 200
        && answer.bytes.starts_with(b"---\n")
    {
        let front = std::str::from_utf8(&answer.bytes[4..])?
            .split_once("\n---\n")
            .context("invalid List front matter")?
            .0;
        write_bytes(table(front)?.as_bytes())
    } else {
        // Includes early JSON cancellation and fault envelopes.
        emit(answer, markdown)
    }
}

pub(super) fn table(front: &str) -> Result<String> {
    let rows: Vec<BTreeMap<String, &RawValue>> = serde_json::from_str(front)?;
    if rows.is_empty() {
        return Ok(crate::terminal::wrap("No results.\n".into()));
    }
    let mut out = String::from("ID\tType\tRevision\tValues\n");
    for mut row in rows {
        let id: serde_json::Value =
            serde_json::from_str(row.remove("id").context("missing ID")?.get())?;
        let name = id["id"].as_str().context("missing ID")?;
        let kind: String = serde_json::from_str(row.remove("type").context("missing type")?.get())?;
        let pin = id["rev"].as_str().unwrap_or_default();
        out.push_str(&format!(
            "{}\t{}\t{}",
            name.escape_debug(),
            kind.escape_debug(),
            pin.escape_debug()
        ));
        // Without a verified role assignment keep the wire names. Preserve
        // nested selections and exact number tokens, including large integers.
        for (key, value) in row {
            out.push('\t');
            out.extend(key.escape_debug());
            out.push('=');
            for ch in value.get().chars() {
                if matches!(ch, '"' | '\\' | '\'') {
                    out.push(ch);
                } else {
                    out.extend(ch.escape_debug());
                }
            }
        }
        out.push('\n');
    }
    Ok(crate::terminal::wrap(out))
}

#[cfg(test)]
mod tests {
    use super::table;

    #[test]
    fn selected_fields_are_literal_and_missing_fields_stay_absent() {
        let result = table(r#"[{"id":{"id":"z","rev":"one"},"type":"Note","body":{"x":[null,false,0,"",{},[],900719925474099312345]}},{"id":{"id":"a"},"type":"Note"}]"#).unwrap();
        assert!(result.contains(r#"body={"x":[null,false,0,"",{},[],900719925474099312345]}"#));
        assert_eq!(result.lines().last(), Some("a\tNote\t"));
        assert!(!result.contains("metadata"));
        assert_eq!(table("[]").unwrap(), "No results.\n");
    }
}
