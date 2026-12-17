//! `mesh logs <task_id>` — view standard output and error of a task.

use clap::Args;

use crate::agent::AgentClient;
use crate::commands::GlobalArgs;
use crate::error::{CliError, EXIT_OK};
use crate::format::first_text;

#[derive(Args, Debug)]
pub struct LogsArgs {
    /// Task id printed by `mesh run` or `mesh tasks`
    pub task_id: String,
}

pub async fn logs(global: &GlobalArgs, args: LogsArgs) -> Result<u8, CliError> {
    let agent = AgentClient::connect(global)?;
    let value = agent
        .get_json(&format!("/v1/tasks/{}/logs", args.task_id))
        .await
        .map_err(|error| agent.http_err(error))?;

    let stdout = first_text(&value, &[&["stdout"]]).unwrap_or_default();
    let stderr = first_text(&value, &[&["stderr"]]).unwrap_or_default();

    if stdout.is_empty() && stderr.is_empty() {
        println!("(no log output recorded for task {})", args.task_id);
    } else {
        if !stdout.is_empty() {
            print!("{stdout}");
            if !stdout.ends_with('\n') {
                println!();
            }
        }
        if !stderr.is_empty() {
            eprint!("{stderr}");
            if !stderr.ends_with('\n') {
                eprintln!();
            }
        }
    }
    Ok(EXIT_OK)
}
