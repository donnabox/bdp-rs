//! Compatibility harness for the historical protocol scripts. Never installed as bdp.
#[path = "../../src/arguments.rs"]
mod arguments;
mod evidence;
#[path = "../../src/exit.rs"]
mod exit;
mod options;
#[path = "../../src/rc811/mod.rs"]
mod service;
mod startup;

use anyhow::Result;
use exit::Faulted;

#[tokio::main]
async fn main() -> std::process::ExitCode {
    if std::env::args_os().nth(1).as_deref() != Some(std::ffi::OsStr::new("--rc811")) {
        return std::process::ExitCode::from(1);
    }
    match options::run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("Error: {err:#}");
            std::process::ExitCode::from(exit::exit_status_for(&err))
        }
    }
}
