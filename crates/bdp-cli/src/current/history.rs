//! Intrinsic journal reads use the saved scope, independent of Core installation.
use super::{Refusal, Result, emit, reference};
use bdp_protocol::rc811::{Journal, changes::Checkpoint};
use clap::Parser;
use std::{io::Write, num::NonZeroU64};

#[derive(Parser)]
#[command(name = "bdp")]
enum Command {
    /// Read all remaining revisions, following the service's snapshot links.
    Revisions {
        id: String,
        /// Window size for each request.
        #[arg(long, short = 'n')]
        limit: Option<NonZeroU64>,
        /// Opaque position from the same resource and scope.
        #[arg(long, alias = "cursor")]
        after: Option<String>,
    },
    /// Read finite JSON Lines or explicitly follow the SSE stream.
    Changes {
        #[arg(long)]
        epoch: Option<String>,
        #[arg(long)]
        after: Option<u64>,
        #[arg(long, short = 'n')]
        limit: Option<NonZeroU64>,
        #[arg(long)]
        follow: bool,
    },
}

pub(crate) async fn run(
    base: &str,
    words: &[String],
    format: Option<&str>,
    principal: bool,
    metadata: &bdp_protocol::rc811::Metadata,
    package: bool,
) -> Result<bool> {
    let mut scope = match Journal::open(base).await.map_err(anyhow::Error::msg)? {
        Journal::Legacy => return Ok(false),
        Journal::Refused(a) => {
            emit(a, false)?;
            return Ok(true);
        }
        Journal::Current(scope) => scope,
    };
    if principal {
        return Err(Refusal("--principal requires POST Call".into()).into());
    }
    let command = match Command::try_parse_from(
        std::iter::once("bdp").chain(words.iter().map(String::as_str)),
    ) {
        Ok(c) => c,
        Err(e) if e.use_stderr() => return Err(Refusal(e.to_string()).into()),
        Err(e) => {
            e.print()?;
            return Ok(true);
        }
    };
    scope.caller(metadata).map_err(Refusal)?;
    if package {
        let name = match &command {
            Command::Revisions { .. } => "revisions",
            Command::Changes { .. } => "changes",
        };
        if let Some(refusal) = scope
            .require_package(name)
            .await
            .map_err(anyhow::Error::msg)?
        {
            emit(refusal, false)?;
            return Ok(true);
        }
    }
    let answer = match command {
        Command::Revisions { id, limit, after } => {
            let (id, pin) = reference(id)?;
            if pin.is_some()
                || after.as_deref() == Some("")
                || !matches!(format, None | Some("json" | "jsonl"))
            {
                return Err(Refusal(
                    "expected an unpinned ID, nonempty position and JSON or JSONL output".into(),
                )
                .into());
            }
            scope
                .revisions_with_lines(id, limit, after, format == Some("jsonl"))
                .await
        }
        Command::Changes {
            epoch,
            after,
            limit,
            follow,
        } => {
            let q = Checkpoint {
                epoch,
                after,
                limit,
            };
            if !q.valid() {
                return Err(
                    Refusal("invalid epoch or positive position without epoch".into()).into(),
                );
            }
            let stream = follow || format == Some("sse");
            if format.is_some_and(|v| v != if stream { "sse" } else { "jsonl" }) {
                return Err(
                    Refusal("expected JSONL for finite Changes or SSE to follow".into()).into(),
                );
            }
            let sink: bdp_protocol::rc811::changes::Sink = |frame| {
                let mut out = std::io::stdout().lock();
                out.write_all(frame)?;
                out.flush()
            };
            scope.changes(q, stream.then_some(sink)).await
        }
    }
    .map_err(anyhow::Error::msg)?;
    if answer.status != 200 || !answer.bytes.is_empty() {
        emit(answer, false)?;
    }
    Ok(true)
}

pub(crate) fn syntax() -> clap::Command {
    <Command as clap::CommandFactory>::command()
}
