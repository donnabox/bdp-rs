//! Explicit first-argument opt-in. Never consult or mutate the saved connection.
use super::{Faulted, Result};
use bdp_protocol::rc8::{self, Read};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "bdp --rc8-read",
    about = "Experimental RC8 anonymous JSON reads"
)]
struct Options {
    #[arg(long, global = true)]
    scope: Option<String>,
    #[command(subcommand)]
    action: Action,
}
#[derive(Subcommand)]
enum Action {
    Scope,
    Show {
        id: String,
    },
    List {
        #[arg(long)]
        limit: Option<u64>,
        #[arg(long)]
        page_size: Option<std::num::NonZeroU32>,
    },
    Page {
        next: String,
    },
    /// Serve an ephemeral snapshot on loopback only.
    Serve {
        file: std::path::PathBuf,
        #[arg(long, default_value = "/")]
        mount: String,
        #[arg(long, default_value_t = 0)]
        port: u16,
    },
}

pub async fn run() -> Result<()> {
    let args = Options::parse_from(std::env::args_os().skip(1));
    let read = match args.action {
        Action::Scope => Read::Scope,
        Action::Show { id } => Read::Show(id),
        Action::List { limit, page_size } => Read::List { limit, page_size },
        Action::Page { next } => Read::Page(next),
        Action::Serve { file, mount, port } => {
            anyhow::ensure!(args.scope.is_none(), "serve does not accept a scope");
            let input = std::fs::read(file)?;
            let listener =
                tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
            return rc8::snapshot::serve(listener, mount, &input)
                .await
                .map_err(anyhow::Error::msg);
        }
    };
    let scope = args
        .scope
        .ok_or_else(|| anyhow::anyhow!("--scope required"))?;
    let answer = rc8::read(&scope, read).await.map_err(anyhow::Error::msg)?;
    let text = String::from_utf8(answer.bytes)?;
    println!("{text}");
    if answer.status != 200 {
        return Err(Faulted {
            status: answer.status,
            message: format!("HTTP {}", answer.status),
        }
        .into());
    }
    Ok(())
}
