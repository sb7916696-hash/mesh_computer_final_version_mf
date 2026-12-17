//! `mesh` — the Mesh-Compute command-line client.
//!
//! Every workload is handed to the local `mesh-agent` over its loopback control
//! API; the CLI never executes the program itself. That keeps admission,
//! placement and cancellation in one place.

mod agent;
mod cli;
mod commands;
mod error;
mod format;
mod ndjson;
mod table;

use std::process::ExitCode;

use clap::Parser;

use crate::cli::Cli;
use crate::error::CliError;

#[tokio::main]
async fn main() -> ExitCode {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("mesh_cli=warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();

    let cli = Cli::parse();
    match commands::dispatch(cli.global, cli.command).await {
        Ok(code) => ExitCode::from(code),
        Err(error) => report(error),
    }
}

/// Print one line and return the contract exit code. No backtraces.
fn report(error: CliError) -> ExitCode {
    if error.verbatim {
        eprintln!("{}", error.message);
    } else {
        eprintln!("error: {}", error.message);
    }
    ExitCode::from(error.code)
}
