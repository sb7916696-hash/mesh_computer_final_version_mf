//! `mesh llm` — run a prompt on the cluster's LLM tier.
//!
//! The agent already knows how to plan an LLM request (`mesh-llm` layer-split
//! planning, worker scoring) and how to hand it to the coordinator as an `llm`
//! task. Until now nothing user-facing called it, so the feature existed but
//! could not be reached. This subcommand is that door.
//!
//! It posts to `POST /v1/llm/generate` on the local agent and prints whatever
//! the mesh actually produced, including which node answered.

use clap::Args;
use serde_json::{json, Value};

use crate::agent::AgentClient;
use crate::commands::GlobalArgs;
use crate::error::{CliError, EXIT_FAILURE};

#[derive(Args, Debug)]
pub struct LlmArgs {
    /// The prompt to send
    #[arg(value_name = "PROMPT")]
    pub prompt: String,

    /// Model name or `.gguf` stem (default: whichever model the cluster serves)
    #[arg(long, value_name = "MODEL")]
    pub model: Option<String>,

    /// Maximum tokens to generate
    #[arg(long, value_name = "N", default_value_t = 256)]
    pub max_tokens: u32,

    /// Print the raw JSON response instead of just the text
    #[arg(long)]
    pub json: bool,
}

pub async fn execute(global: &GlobalArgs, args: LlmArgs) -> Result<u8, CliError> {
    if args.prompt.trim().is_empty() {
        return Err(CliError::usage("the prompt is empty"));
    }

    let body = json!({
        "prompt": args.prompt,
        "model": args.model,
        "max_tokens": args.max_tokens,
        // Wait for the generation instead of returning the task id. A user who
        // typed a prompt wants the answer, not a handle to poll.
        "wait": true,
    });

    let agent = AgentClient::connect(global)?;
    let response = match agent.post_json("/v1/llm/generate", &body).await {
        Ok(value) => value,
        Err(error) => {
            return Err(CliError::new(
                EXIT_FAILURE,
                format!("the mesh could not run this prompt: {error:#}"),
            ))
        }
    };

    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&response).unwrap_or_else(|_| response.to_string())
        );
        return Ok(0);
    }

    // The answer is nested in the coordinator's task record; walk the shapes the
    // worker can produce rather than assuming one.
    let text = extract_text(&response);
    match text {
        Some(text) => {
            println!("{text}");
            Ok(0)
        }
        None => {
            // A submission that was accepted but produced no text is a failure
            // the user must see, not an empty line.
            let reason = response
                .get("error")
                .and_then(Value::as_str)
                .or_else(|| {
                    response
                        .pointer("/coordinator_response/error")
                        .and_then(Value::as_str)
                })
                .unwrap_or("the task finished without producing any text");
            Err(CliError::new(EXIT_FAILURE, reason.to_string()))
        }
    }
}

/// Pull the generated text out of whichever envelope it arrived in.
///
/// A local run returns `response`; a coordinator run returns a task record whose
/// result holds the worker's `result.response`. Both are real, so both are read.
fn extract_text(value: &Value) -> Option<String> {
    const PATHS: [&str; 6] = [
        "/response",
        "/coordinator_response/result/response",
        "/coordinator_response/output/response",
        "/result/response",
        "/output/response",
        "/text",
    ];
    for path in PATHS {
        if let Some(text) = value.pointer(path).and_then(Value::as_str) {
            if !text.trim().is_empty() {
                return Some(text.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_local_answer() {
        let v = json!({ "ok": true, "response": "hello there" });
        assert_eq!(extract_text(&v).as_deref(), Some("hello there"));
    }

    #[test]
    fn reads_a_coordinator_task_result() {
        // The shape `GET /api/v1/tasks/{id}` returns after a worker completed.
        let v = json!({
            "task_id": "task-1",
            "state": "COMPLETED",
            "coordinator_response": {
                "state": "COMPLETED",
                "result": { "response": "the model's answer" }
            }
        });
        assert_eq!(extract_text(&v).as_deref(), Some("the model's answer"));
    }

    #[test]
    fn empty_text_is_not_an_answer() {
        let v = json!({ "response": "   ", "text": "" });
        assert_eq!(extract_text(&v), None);
    }

    #[test]
    fn a_missing_answer_is_reported_not_printed() {
        let v = json!({ "ok": true, "task_id": "t" });
        assert_eq!(extract_text(&v), None);
    }
}
