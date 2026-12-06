//! `mesh status`, `mesh tasks` and `mesh cancel` — read the agent's own view.

use clap::Args;
use serde_json::Value;

use crate::agent::AgentClient;
use crate::commands::GlobalArgs;
use crate::error::{CliError, EXIT_FAILURE, EXIT_OK};
use crate::format::{first, first_text, format_age, format_duration, human_bytes, now_ms, text};
use crate::table;

#[derive(Args, Debug)]
pub struct StatusArgs {
    /// Print the agent's raw JSON instead of a table
    #[arg(long)]
    pub json: bool,
}

pub async fn status(global: &GlobalArgs, args: StatusArgs) -> Result<u8, CliError> {
    let agent = AgentClient::connect(global)?;
    let value = agent
        .get_json("/v1/status")
        .await
        .map_err(|error| agent.http_err(error))?;

    if args.json {
        let pretty = serde_json::to_string_pretty(&value).map_err(|error| {
            CliError::new(
                EXIT_FAILURE,
                format!("cannot format the agent status: {error}"),
            )
        })?;
        println!("{pretty}");
        return Ok(EXIT_OK);
    }

    print!("{}", render_status(&value));
    Ok(EXIT_OK)
}

/// Build the human status table. Missing fields are omitted, never faked.
pub fn render_status(value: &Value) -> String {
    let mut pairs: Vec<(String, String)> = Vec::new();

    let node_id = first_text(value, &[&["node_id"]]).unwrap_or_else(|| "unknown".to_string());
    let display_name = first_text(value, &[&["display_name"], &["name"]]);
    let node = match display_name {
        Some(name) if !name.is_empty() => format!("{node_id} ({name})"),
        _ => node_id,
    };
    pairs.push(("node".to_string(), node));

    let coordinator = first_text(value, &[&["coordinator"], &["coordinator_url"]])
        .filter(|url| !url.is_empty() && url != "null")
        .unwrap_or_else(|| "standalone".to_string());
    pairs.push(("coordinator".to_string(), coordinator));

    if let Some(registered) = first(value, &[&["registered"]]) {
        let label = match registered {
            Value::Bool(flag) => {
                if *flag {
                    "yes".to_string()
                } else {
                    "no".to_string()
                }
            }
            other => text(other),
        };
        pairs.push(("registered".to_string(), label));
    }

    if let Some(port) = first_text(value, &[&["control_port"]]) {
        pairs.push(("control port".to_string(), port));
    }

    let cores = first_text(
        value,
        &[
            &["capabilities", "cpu", "logical_cores"],
            &["capabilities", "cpu_cores"],
            &["cpu_cores"],
            &["cpu", "cores"],
        ],
    );
    let utilization = first_text(
        value,
        &[
            &["capabilities", "cpu", "utilization_percent"],
            &["capabilities", "cpu_utilization"],
            &["cpu_utilization"],
        ],
    );
    let cpu = match (cores, utilization) {
        (Some(cores), Some(utilization)) => Some(format!(
            "{cores} cores, {}% util",
            trim_float(&utilization)
        )),
        (Some(cores), None) => Some(format!("{cores} cores")),
        (None, Some(utilization)) => Some(format!("{}% util", trim_float(&utilization))),
        (None, None) => None,
    };
    if let Some(cpu) = cpu {
        pairs.push(("cpu".to_string(), cpu));
    }

    let available = first(value, &[
        &["capabilities", "memory", "available_bytes"],
        &["capabilities", "memory_available_bytes"],
        &["memory_available_bytes"],
    ])
    .and_then(value_as_u64);
    let total = first(value, &[
        &["capabilities", "memory", "total_bytes"],
        &["capabilities", "memory_total_bytes"],
        &["memory_total_bytes"],
    ])
    .and_then(value_as_u64);
    if let Some(memory) = match (available, total) {
        (Some(available), Some(total)) => Some(format!(
            "{} free of {}",
            human_bytes(available),
            human_bytes(total)
        )),
        (Some(available), None) => Some(format!("{} free", human_bytes(available))),
        (None, Some(total)) => Some(format!("{} total", human_bytes(total))),
        (None, None) => None,
    } {
        pairs.push(("memory".to_string(), memory));
    }

    if let Some(power) = first_text(
        value,
        &[
            &["capabilities", "power", "watts"],
            &["capabilities", "power_watts"],
            &["power_watts"],
            &["power"],
        ],
    ) {
        pairs.push(("power".to_string(), with_unit(&power, "W")));
    }

    if let Some(thermal) = first_text(
        value,
        &[
            &["capabilities", "thermal", "cpu_c"],
            &["capabilities", "thermal_c"],
            &["thermal_c"],
            &["temperature_c"],
            &["thermal"],
        ],
    ) {
        pairs.push(("thermal".to_string(), with_unit(&thermal, "C")));
    }

    if let Some(policy) = first(value, &[&["policy"]]) {
        pairs.push(("policy".to_string(), text(policy)));
    }

    if let Some(active) = first(value, &[&["active_tasks"]]) {
        let label = match active {
            Value::Array(tasks) => format!("{} active", tasks.len()),
            Value::Number(number) => format!("{number} active"),
            other => text(other),
        };
        pairs.push(("tasks".to_string(), label));
    }

    table::render_pairs(&pairs)
}

fn trim_float(raw: &str) -> String {
    match raw.parse::<f64>() {
        Ok(number) if number.fract() == 0.0 => format!("{number:.0}"),
        Ok(number) => format!("{number:.1}"),
        Err(_) => raw.to_string(),
    }
}

fn with_unit(raw: &str, unit: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.ends_with(unit) {
        trimmed.to_string()
    } else {
        format!("{trimmed} {unit}")
    }
}

fn value_as_u64(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_f64().map(|number| number.max(0.0) as u64))
        .or_else(|| value.as_str().and_then(|raw| raw.trim().parse().ok()))
}

pub async fn tasks(global: &GlobalArgs) -> Result<u8, CliError> {
    let agent = AgentClient::connect(global)?;
    let value = agent
        .get_json("/v1/tasks")
        .await
        .map_err(|error| agent.http_err(error))?;

    let entries = task_entries(&value);
    if entries.is_empty() {
        println!("no runs yet");
        return Ok(EXIT_OK);
    }

    let rows: Vec<Vec<String>> = entries.iter().map(task_row).collect();
    print!(
        "{}",
        table::render(
            &["TASK", "NAME", "STATE", "EXIT", "STARTED", "DURATION"],
            &rows
        )
    );
    Ok(EXIT_OK)
}

fn task_entries(value: &Value) -> Vec<Value> {
    if let Some(array) = value.as_array() {
        return array.clone();
    }
    for key in ["tasks", "items", "runs"] {
        if let Some(array) = value.get(key).and_then(Value::as_array) {
            return array.clone();
        }
    }
    Vec::new()
}

fn task_row(task: &Value) -> Vec<String> {
    let task_id = first_text(task, &[&["task_id"], &["id"]]).unwrap_or_else(|| "-".to_string());
    let name = first_text(task, &[&["name"]]).unwrap_or_else(|| "-".to_string());
    let state = first_text(task, &[&["state"], &["status"]]).unwrap_or_else(|| "-".to_string());
    let exit = first_text(task, &[&["exit_code"]]).unwrap_or_else(|| "-".to_string());
    let started = first(task, &[&["started_ms"]])
        .and_then(Value::as_i64)
        .map(format_age)
        .unwrap_or_else(|| {
            // A running task may only have `started_at_ms`.
            first(task, &[&["started_at_ms"]])
                .and_then(Value::as_i64)
                .map(format_age)
                .unwrap_or_else(|| "-".to_string())
        });
    let duration = first(task, &[&["duration_ms"]])
        .and_then(Value::as_i64)
        .map(format_duration)
        .unwrap_or_else(|| {
            let running = first(task, &[&["started_at_ms"]])
                .and_then(Value::as_i64)
                .filter(|started| *started > 0);
            match (running, state.as_str()) {
                (Some(started), "running" | "RUNNING" | "assigned" | "ASSIGNED") => {
                    format_duration(now_ms().saturating_sub(started))
                }
                _ => "-".to_string(),
            }
        });
    vec![task_id, name, state, exit, started, duration]
}

pub async fn cancel(global: &GlobalArgs, task_id: &str) -> Result<u8, CliError> {
    if task_id.trim().is_empty() {
        return Err(CliError::usage("missing task id: mesh cancel <task_id>"));
    }
    let agent = AgentClient::connect(global)?;
    let path = format!("/v1/tasks/{task_id}/cancel");
    let value = agent
        .post_json(&path, &serde_json::json!({}))
        .await
        .map_err(|error| agent.http_err(error))?;

    if value.get("ok").and_then(Value::as_bool) == Some(false) {
        let reason = first_text(&value, &[&["error"], &["reason"]])
            .unwrap_or_else(|| "the agent did not accept the cancellation".to_string());
        return Err(CliError::new(
            EXIT_FAILURE,
            format!("could not cancel {task_id}: {reason}"),
        ));
    }

    println!("task {task_id}: cancelled");
    Ok(EXIT_OK)
}

#[derive(Args, Debug, Default)]
pub struct PanicArgs {
    /// Optional reason recorded in the agent's safety audit log
    #[arg(long, value_name = "TEXT")]
    pub reason: Option<String>,

    /// Print the agent's raw JSON response instead of a summary line
    #[arg(long)]
    pub json: bool,
}

pub async fn panic(global: &GlobalArgs, args: PanicArgs) -> Result<u8, CliError> {
    let agent = AgentClient::connect(global)?;
    let payload = match args
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(reason) => serde_json::json!({ "reason": reason }),
        None => serde_json::json!({}),
    };
    let value = agent
        .post_json("/v1/panic", &payload)
        .await
        .map_err(|error| agent.http_err(error))?;

    if args.json {
        let pretty = serde_json::to_string_pretty(&value).map_err(|error| {
            CliError::new(
                EXIT_FAILURE,
                format!("cannot format the panic response: {error}"),
            )
        })?;
        println!("{pretty}");
        return Ok(EXIT_OK);
    }

    let mode = first_text(&value, &[&["mode"]]).unwrap_or_else(|| "panic".to_string());
    let cancelled = value
        .get("cancelled_tasks")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    println!("panic engaged: mode={mode}, observe_only=true, cancelled_tasks={cancelled}");
    Ok(EXIT_OK)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn status_renders_standalone_and_missing_fields() {
        let rendered = render_status(&json!({
            "node_id": "node-abc",
            "display_name": "desk",
            "coordinator": null,
            "registered": false,
            "capabilities": {"cpu": {"logical_cores": 8, "utilization_percent": 12.5}},
            "active_tasks": [],
            "control_port": 9797
        }));
        assert!(rendered.contains("node-abc (desk)"));
        assert!(rendered.contains("standalone"));
        assert!(rendered
            .lines()
            .any(|line| line.starts_with("registered") && line.trim_end().ends_with("no")));
        assert!(rendered.contains("8 cores, 12.5% util"));
        assert!(rendered.contains("0 active"));
        assert!(!rendered.contains("power"));
        assert!(!rendered.contains("memory"));
    }

    #[test]
    fn status_renders_memory_power_and_thermal_when_present() {
        let rendered = render_status(&json!({
            "node_id": "node-1",
            "coordinator": "http://127.0.0.1:8080",
            "capabilities": {
                "memory": {"available_bytes": 5_368_709_120u64, "total_bytes": 17_179_869_184u64},
                "power_watts": 12.4,
                "thermal_c": 48
            }
        }));
        assert!(rendered.contains("http://127.0.0.1:8080"));
        assert!(rendered.contains("5.0 GiB free of 16.0 GiB"));
        assert!(rendered.contains("12.4 W"));
        assert!(rendered.contains("48 C"));
    }

    #[test]
    fn task_rows_show_exit_code_and_timings() {
        let row = task_row(&json!({
            "task_id": "task-1",
            "name": "echo",
            "state": "finished",
            "exit_code": 0,
            "started_ms": 0,
            "duration_ms": 1500
        }));
        assert_eq!(row[0], "task-1");
        assert_eq!(row[2], "finished");
        assert_eq!(row[3], "0");
        assert_eq!(row[4], "-");
        assert_eq!(row[5], "1.5s");
    }

    #[test]
    fn task_payloads_accept_both_array_and_wrapper_shapes() {
        assert_eq!(task_entries(&json!([{"task_id": "a"}])).len(), 1);
        assert_eq!(task_entries(&json!({"tasks": [{"task_id": "a"}, {}]})).len(), 2);
        assert!(task_entries(&json!({"unexpected": true})).is_empty());
    }

    #[tokio::test]
    async fn panic_posts_to_v1_panic_with_bearer_token() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let dir = std::env::temp_dir().join(format!(
            "mesh-cli-panic-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("identity.json"),
            r#"{"node_id":"node-test","control_token":"panic-token"}"#,
        )
        .unwrap();

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let body = r#"{"ok":true,"mode":"panic","paused":true,"panic":true,"observe_only":true,"cancelled_tasks":1}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(resp.as_bytes()).await.unwrap();
            let _ = socket.shutdown().await;
            req
        });

        let global = GlobalArgs {
            data_dir: Some(dir.clone()),
            port: Some(port),
        };
        let code = panic(
            &global,
            PanicArgs {
                reason: Some("cli test".into()),
                json: true,
            },
        )
        .await
        .unwrap();
        assert_eq!(code, EXIT_OK);

        let req = server.await.unwrap();
        assert!(req.starts_with("POST /v1/panic "), "got: {req}");
        assert!(req
            .to_ascii_lowercase()
            .contains("authorization: bearer panic-token"));
        assert!(req.contains("\"reason\":\"cli test\""));

        let _ = std::fs::remove_dir_all(dir);
    }
}
