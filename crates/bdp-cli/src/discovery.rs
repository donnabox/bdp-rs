//! Ordinary scope inspection and verified connection persistence.
use super::{Connection, Faulted, Result, now_utc};
use anyhow::Context;
use bdp_protocol::rc811::{Discovery, Index, IndexMedia, discover_with_metadata};
use std::{fs, io::Write, path::Path};

pub(super) fn remote_url(store: &str) -> Option<String> {
    let host = store.strip_prefix("rust:").unwrap_or(store).strip_prefix("remote:")?;
    Some(if host.contains("://") {
        host.to_owned()
    } else {
        format!("http://{host}")
    })
}

type Renderer = fn(&str, &str) -> Vec<u8>;

/// Select one source only after the same checks as scope. Never split
/// the concatenated Markdown output or round JSON numbers through Value.
pub(super) async fn inspect(
    store: &str,
    command: &super::Cmd,
    metadata: &bdp_protocol::rc811::Metadata,
    markdown: bool,
) -> Result<Option<Vec<u8>>> {
    let (key, render): (_, Renderer) = match command {
        super::Cmd::Service => (Some("service"), |root, _| render_sections(&[("Service", root)])),
        super::Cmd::Capabilities => (Some("capabilities"), |_, caps| render_sections(&[("Capabilities", caps)])),
        super::Cmd::Scope => (None, |root, caps| render_sections(&[("Service", root), ("Capabilities", caps)])),
        _ => unreachable!(),
    };
    let Some(mut bytes) = current(store, None, metadata, markdown.then_some(render)).await? else {
        return Ok(None);
    };
    if !markdown {
        if let Some(key) = key {
            let pair: std::collections::BTreeMap<String, &serde_json::value::RawValue> =
                serde_json::from_slice(&bytes)?;
            bytes = pair.get(key).context("missing discovery document")?.get().as_bytes().to_vec();
        }
        bytes.push(b'\n');
    }
    Ok(Some(bytes))
}

/// Local targets and positively identified legacy services continue through
/// open_store. Neither a refusal nor an invalid response can reach that path.
pub(super) async fn current(
    store: &str,
    index: Option<(Index, IndexMedia, bool)>,
    metadata: &bdp_protocol::rc811::Metadata,
    render: Option<Renderer>,
) -> Result<Option<Vec<u8>>> {
    let Some(base) = remote_url(store) else {
        if !metadata.is_empty() {
            return Err(bdp_cli::project::Refusal("local store cannot carry request metadata".into()).into());
        }
        return Ok(None);
    };
    let response = match (index, render) {
        (None, Some(f)) => bdp_protocol::rc811::discover_markdown(&base, metadata, f).await,
        (Some((kind, media, true)), _) => bdp_protocol::rc811::package_index(&base, (kind, media), metadata).await,
        _ => discover_with_metadata(&base, index.map(|(kind, media, _)| (kind, media)), metadata).await,
    };
    match response.map_err(anyhow::Error::msg)? {
        Discovery::InvalidMetadata(e) => Err(bdp_cli::project::Refusal(e).into()),
        Discovery::Legacy => Ok(None),
        Discovery::Answer(answer) if answer.status == 200 => Ok(Some(answer.bytes)),
        Discovery::Answer(mut answer) => {
            // CLI §8. Preserve the validated wire body, including extension
            // keys and number tokens, independently of the exit diagnostic.
            let fault: serde_json::Value = serde_json::from_slice(&answer.bytes)?;
            if !answer.bytes.ends_with(b"\n") {
                answer.bytes.push(b'\n');
            }
            super::write_bytes(&answer.bytes)?;
            Err(Faulted {
                status: answer.status,
                message: format!("discovery HTTP {} {}", answer.status, fault["code"]),
            }
            .into())
        }
    }
}

/// Use a private sibling so a failed replacement leaves the last working
/// target intact. No capabilities, credentials or operator maps are cached.
pub(super) fn remember(path: &Path, store: &str) -> Result<()> {
    let data = serde_json::to_vec_pretty(&Connection {
        store: store.to_owned(),
        connected_at: now_utc(),
    })?;
    let dir = path.parent().context("missing connection directory")?;
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".connection-{}", uuid::Uuid::new_v4()));
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp)?;
    let result = (|| -> std::io::Result<()> {
        f.write_all(&data)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.with_context(|| format!("saving {}", path.display()))
}

/// Do not guess display roles from descriptor bodies or render server prose.
pub(super) fn identity_table(bytes: &[u8]) -> Result<String> {
    let rows: Vec<serde_json::Value> = serde_json::from_slice(bytes)?;
    if rows.is_empty() {
        return Ok("No results.\n".into());
    }
    let mut text = String::from("ID\tType\tRevision\n");
    for row in rows {
        let id = row["id"]["id"].as_str().context("missing resource ID")?;
        let kind = row["type"].as_str().context("missing resource type")?;
        let rev = row["id"]["rev"].as_str().unwrap_or_default();
        text.push_str(&format!("{}\t{}\t{}\n", id.escape_debug(), kind.escape_debug(), rev.escape_debug()));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    #[test]
    fn terminal_inventory_uses_only_returned_identity_and_escapes_controls() {
        let data = br#"[{"id":{"id":"a/b","rev":"p\u001b[2J"},"type":"Operation","body":{"title":"secret"}},
            {"id":{"id":"z"},"type":"Operation"}]"#;
        let rendered = super::identity_table(data).unwrap();
        assert_eq!(rendered, "ID\tType\tRevision\na/b\tOperation\tp\\u{1b}[2J\nz\tOperation\t\n");
        assert_eq!(super::identity_table(b"[]").unwrap(), "No results.\n");
    }
}

fn render_sections(sections: &[(&str, &str)]) -> Vec<u8> {
    use std::io::IsTerminal;
    if !std::io::stdout().is_terminal() {
        return sections.iter().flat_map(|(_, s)| s.bytes()).collect();
    }
    scope_sections(sections).into_bytes()
}

fn scope_sections(sections: &[(&str, &str)]) -> String {
    let mut text = String::new();
    for (heading, source) in sections {
        text.push_str(&format!("== {heading} ==\n"));
        for ch in source.chars() {
            if matches!(ch, '\n' | '"' | '\\' | '\'') {
                text.push(ch);
            } else {
                text.extend(ch.escape_debug());
            }
        }
        if !text.ends_with('\n') {
            text.push('\n');
        }
    }
    text
}

#[test]
fn scope_terminal_separates_documents_and_escapes_controls() {
    let out = scope_sections(&[("Service", "a\u{1b}[2J"), ("Capabilities", "b\r\u{202e}")]);
    assert_eq!(out, "== Service ==\na\\u{1b}[2J\n== Capabilities ==\nb\\r\\u{202e}\n");
}
