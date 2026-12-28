//! Ordinary commands after verifying the selected HTTP service.
use super::{Faulted, Result, write_bytes};
use bdp_cli::project::Refusal;
use bdp_protocol::{
    rc811::{Answer, operator::Route},
    route::rc8::name_segment,
};
use clap::Parser;
use std::io::{IsTerminal, stdout};

#[derive(Parser)]
#[command(name = "bdp")]
enum Command {
    /// Read one or more local IDs, optionally pinned as id@revision.
    Show {
        #[arg(required_unless_present = "target", conflicts_with = "target")]
        ids: Vec<String>,
        #[arg(long)]
        target: Option<String>,
    },
    /// Read the ordinary population, using installed Core List when visible.
    List {
        #[arg(long)]
        include_system: bool,
        #[arg(long)]
        limit: Option<u64>,
    },
}

fn reference(s: String) -> Result<(String, Option<String>)> {
    let (id, rev) = s
        .split_once('@')
        .map_or((s.as_str(), None), |(id, rev)| (id, Some(rev)));
    if !id.split('/').all(name_segment) || rev == Some("") {
        return Err(Refusal("expected a local ID or ID@revision".into()).into());
    }
    Ok((id.into(), rev.map(str::to_owned)))
}

fn emit(answer: Answer, markdown: bool) -> Result<()> {
    let status = answer.terminal_fault.unwrap_or(answer.status);
    if markdown && status == 200 && stdout().is_terminal() {
        super::print_text_read(bdp_protocol::client::TextRead::Markdown(String::from_utf8(
            answer.bytes,
        )?))?;
    } else {
        write_bytes(&answer.bytes)?;
        if (!markdown || status != 200) && !answer.bytes.ends_with(b"\n") {
            write_bytes(b"\n")?;
        }
    }
    if status != 200 {
        return Err(Faulted {
            status,
            message: format!("read failed with status {status}"),
        }
        .into());
    }
    Ok(())
}

/// Only a positively identified legacy root returns false.
pub(super) async fn run(
    base: &str,
    words: &[String],
    format: Option<&str>,
    principal: bool,
) -> Result<bool> {
    let selected = match Route::resolve(base, &words[0])
        .await
        .map_err(anyhow::Error::msg)?
    {
        Route::Legacy => return Ok(false),
        Route::Refused(a) => {
            emit(a, false)?;
            return Ok(true);
        }
        Route::Current(c) => c,
    };
    if principal {
        return Err(Refusal("this connection is anonymous".into()).into());
    }
    let cmd = match Command::try_parse_from(
        std::iter::once("bdp").chain(words.iter().map(String::as_str)),
    ) {
        Ok(c) => c,
        Err(e) if e.use_stderr() => return Err(Refusal(e.to_string()).into()),
        Err(e) => {
            e.print()?;
            return Ok(true);
        }
    };
    let format = format.unwrap_or(
        if stdout().is_terminal() && matches!(&cmd, Command::Show { .. }) {
            "markdown"
        } else {
            "json"
        },
    );
    if !matches!(format, "json" | "markdown") {
        return Err(Refusal("expected json or markdown".into()).into());
    }
    let markdown = format == "markdown";
    match cmd {
        Command::Show { ids, target } => {
            let refs = ids
                .into_iter()
                .chain(target)
                .map(reference)
                .collect::<Result<Vec<_>>>()?;
            if !selected.supports_pins() && refs.iter().any(|(_, pin)| pin.is_some()) {
                anyhow::bail!("scope does not offer versioned reads");
            }
            let mut missing = None;
            for (id, pin) in refs {
                let a = selected
                    .show(id, pin, markdown)
                    .await
                    .map_err(anyhow::Error::msg)?;
                let miss = matches!(a.status, 404 | 410);
                if let Err(e) = emit(a, markdown) {
                    if !miss || !e.is::<Faulted>() {
                        return Err(e);
                    }
                    missing = Some(e);
                }
            }
            if let Some(e) = missing {
                return Err(e);
            }
        }
        Command::List {
            include_system,
            limit,
        } => {
            let a = selected
                .list(include_system, limit, format)
                .await
                .map_err(anyhow::Error::msg)?;
            emit(a, markdown)?;
        }
    }
    Ok(true)
}
