//! `mesh run` — stream a workload through the local agent.
//!
//! The CLI never executes the program itself. It posts the argv to
//! `POST /v1/run` and relays the NDJSON event stream as it arrives, so the
//! agent's admission decision is the only thing that decides where it runs.

use std::io::Write;

use clap::Args;
use futures_util::StreamExt;
use serde_json::json;

use crate::agent::AgentClient;
use crate::commands::GlobalArgs;
use crate::error::{CliError, EXIT_FAILURE, EXIT_INTERRUPTED};
use crate::ndjson::{self, NdjsonLines, RunEvent};

/// Exit code used when the stream closed without `finished` or `failed`.
pub const EXIT_STREAM_INCOMPLETE: u8 = 2;

#[derive(Args, Debug)]
pub struct RunArgs {
    /// Label shown in `mesh tasks` and on the coordinator
    #[arg(long, value_name = "LABEL")]
    pub name: Option<String>,

    /// Wall-clock budget in milliseconds
    #[arg(long, value_name = "MS")]
    pub timeout_ms: Option<u64>,

    /// Input glob the agent should stage for this run (repeatable)
    #[arg(long = "inputs", value_name = "GLOB")]
    pub inputs: Vec<String>,

    /// Output glob the agent should collect after this run (repeatable)
    #[arg(long = "outputs", value_name = "GLOB")]
    pub outputs: Vec<String>,

    /// Memory requirement in MiB
    #[arg(long = "memory-mb", value_name = "MB")]
    pub memory_mb: Option<u64>,

    /// CPU requirement in cores (fractions allowed)
    #[arg(long = "cpus", value_name = "N")]
    pub cpus: Option<f64>,

    /// Require a GPU
    #[arg(long)]
    pub gpu: bool,

    /// Program and arguments. Prefer `mesh run -- <program> [args...]`.
    #[arg(
        value_name = "PROGRAM",
        trailing_var_arg = true,
        allow_hyphen_values = true,
        num_args = 0..,
    )]
    pub workload: Vec<String>,
}

impl RunArgs {
    /// Split the workload into program and arguments.
    pub fn workload(&self) -> Result<(&str, &[String]), CliError> {
        match self.workload.split_first() {
            Some((program, rest)) => Ok((program.as_str(), rest)),
            None => Err(CliError::usage(
                "missing program: mesh run -- <program> [args...]",
            )),
        }
    }

    pub(crate) fn memory_bytes(&self) -> Result<Option<u64>, CliError> {
        match self.memory_mb {
            None => Ok(None),
            Some(mib) => mib
                .checked_mul(1024 * 1024)
                .map(Some)
                .ok_or_else(|| CliError::usage(format!("--memory-mb {mib} is too large"))),
        }
    }

    pub(crate) fn cpu_millis(&self) -> Result<Option<u64>, CliError> {
        match self.cpus {
            None => Ok(None),
            Some(cores) if !cores.is_finite() || cores <= 0.0 => Err(CliError::usage(
                "--cpus must be a positive number of cores",
            )),
            Some(cores) => {
                let millis = (cores * 1000.0).round();
                if millis > u64::MAX as f64 {
                    return Err(CliError::usage("--cpus is too large"));
                }
                Ok(Some(millis as u64))
            }
        }
    }
}

pub async fn execute(global: &GlobalArgs, args: RunArgs) -> Result<u8, CliError> {
    let (program, rest) = args.workload()?;
    let cwd = std::env::current_dir().map_err(|error| {
        CliError::new(
            EXIT_FAILURE,
            format!("cannot determine the current directory: {error}"),
        )
    })?;

    let memory_bytes = args.memory_bytes()?;
    let cpu_millis = args.cpu_millis()?;
    let body = json!({
        "program": program,
        "args": rest,
        "cwd": cwd.to_string_lossy(),
        "env": {},
        "timeout_ms": args.timeout_ms,
        "name": args.name,
        "inputs": args.inputs,
        "outputs": args.outputs,
        "memory_bytes": memory_bytes,
        "cpu_millis": cpu_millis,
        "gpu_required": if args.gpu { Some(true) } else { None },
    });

    let agent = AgentClient::connect(global)?;
    let response = agent
        .request(reqwest::Method::POST, "/v1/run")
        .header(reqwest::header::ACCEPT, "application/x-ndjson")
        .json(&body)
        .send()
        .await
        .map_err(|error| agent.transport_err(error))?;

    let status = response.status();
    if !status.is_success() {
        let detail = match response.text().await {
            Ok(text) => text,
            Err(error) => format!("(could not read the error body: {error})"),
        };
        return Err(CliError::new(
            EXIT_FAILURE,
            format!(
                "mesh-agent rejected the run with {status}: {}",
                first_line(&detail)
            ),
        ));
    }

    stream_events(&agent, response).await
}

async fn stream_events(
    agent: &AgentClient,
    response: reqwest::Response,
) -> Result<u8, CliError> {
    let mut stream = response.bytes_stream();
    let mut lines = NdjsonLines::new();
    let mut task_id: Option<String> = None;
    let mut terminal: Option<u8> = None;

    let interrupt = tokio::signal::ctrl_c();
    tokio::pin!(interrupt);

    'stream: loop {
        tokio::select! {
            _ = &mut interrupt => {
                cancel_after_interrupt(agent, task_id.as_deref()).await;
                return Ok(EXIT_INTERRUPTED);
            }
            next = stream.next() => {
                let chunk = match next {
                    None => break 'stream,
                    Some(Ok(chunk)) => chunk,
                    Some(Err(error)) => return Err(agent.transport_err(error)),
                };
                for line in lines.push(&chunk) {
                    match ndjson::parse_event(&line) {
                        Ok(event) => {
                            if let Some(code) = handle_event(event, &mut task_id)? {
                                terminal = Some(code);
                                break 'stream;
                            }
                        }
                        // Not JSON: keep the bytes visible rather than drop them.
                        Err(_) => eprintln!("{line}"),
                    }
                }
            }
        }
    }

    if terminal.is_none() {
        if let Some(tail) = lines.finish() {
            match ndjson::parse_event(&tail) {
                Ok(event) => terminal = handle_event(event, &mut task_id)?,
                Err(_) => eprintln!("{tail}"),
            }
        }
    }

    match terminal {
        Some(code) => Ok(code),
        None => {
            eprintln!("mesh: the agent stream ended without a terminal event");
            Ok(EXIT_STREAM_INCOMPLETE)
        }
    }
}

async fn cancel_after_interrupt(agent: &AgentClient, task_id: Option<&str>) {
    let Some(task_id) = task_id else {
        eprintln!("mesh: interrupted before the agent announced a task id");
        return;
    };
    let path = format!("/v1/tasks/{task_id}/cancel");
    match agent.post_json(&path, &json!({})).await {
        Ok(_) => eprintln!("mesh: cancelled task {task_id}"),
        Err(error) => eprintln!("mesh: could not cancel task {task_id}: {error:#}"),
    }
}

/// Relay one event. Returns the exit code when the event is terminal.
fn handle_event(event: RunEvent, task_id: &mut Option<String>) -> Result<Option<u8>, CliError> {
    match event {
        RunEvent::Admission {
            task_id: announced,
            decision,
        } => {
            if let Some(announced) = announced {
                *task_id = Some(announced);
            }
            if let Some(decision) = decision {
                if !ndjson::is_local_decision(&decision) {
                    eprintln!("offload decision: {decision}");
                }
            }
            Ok(None)
        }
        RunEvent::Stdout(text) => {
            write_stdout(&text)?;
            Ok(None)
        }
        RunEvent::Stderr(text) => {
            write_stderr(&text)?;
            Ok(None)
        }
        RunEvent::Finished { exit_code } => Ok(Some(normalize_exit_code(exit_code))),
        RunEvent::Failed { message } => {
            eprintln!("error: {message}");
            Ok(Some(EXIT_FAILURE))
        }
        RunEvent::Unknown => Ok(None),
    }
}

fn normalize_exit_code(exit_code: i64) -> u8 {
    match u8::try_from(exit_code) {
        Ok(code) => code,
        Err(_) => {
            eprintln!("mesh: workload reported an unusable exit code {exit_code}");
            EXIT_FAILURE
        }
    }
}

fn write_stdout(text: &str) -> Result<(), CliError> {
    let stdout = std::io::stdout();
    let mut handle = stdout.lock();
    write_line(&mut handle, text)
        .map_err(|error| CliError::new(EXIT_FAILURE, format!("cannot write stdout: {error}")))
}

fn write_stderr(text: &str) -> Result<(), CliError> {
    let stderr = std::io::stderr();
    let mut handle = stderr.lock();
    write_line(&mut handle, text)
        .map_err(|error| CliError::new(EXIT_FAILURE, format!("cannot write stderr: {error}")))
}

fn write_line(handle: &mut impl Write, text: &str) -> std::io::Result<()> {
    handle.write_all(text.as_bytes())?;
    if !text.ends_with('\n') {
        handle.write_all(b"\n")?;
    }
    handle.flush()
}

fn first_line(text: &str) -> String {
    text.trim()
        .lines()
        .next()
        .map(|line| line.trim().to_string())
        .filter(|line| !line.is_empty())
        .unwrap_or_else(|| "(no detail)".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::EXIT_USAGE;

    fn args(workload: &[&str]) -> RunArgs {
        RunArgs {
            name: None,
            timeout_ms: None,
            inputs: Vec::new(),
            outputs: Vec::new(),
            memory_mb: None,
            cpus: None,
            gpu: false,
            workload: workload.iter().map(|value| value.to_string()).collect(),
        }
    }

    #[test]
    fn workload_split_keeps_program_and_arguments_separate() {
        let parsed = args(&["echo", "-n", "hi"]);
        let (program, rest) = parsed.workload().expect("program");
        assert_eq!(program, "echo");
        assert_eq!(rest, ["-n", "hi"]);
    }

    #[test]
    fn empty_workload_is_a_usage_error() {
        let error = args(&[]).workload().expect_err("no program");
        assert_eq!(error.code, EXIT_USAGE);
        assert_eq!(error.message, "missing program: mesh run -- <program> [args...]");
    }

    #[test]
    fn resource_flags_convert_to_agent_units() {
        let mut parsed = args(&["true"]);
        parsed.memory_mb = Some(256);
        parsed.cpus = Some(2.5);
        assert_eq!(parsed.memory_bytes().expect("memory"), Some(268_435_456));
        assert_eq!(parsed.cpu_millis().expect("cpus"), Some(2500));

        parsed.cpus = Some(0.0);
        assert!(parsed.cpu_millis().is_err());

        parsed.memory_mb = Some(u64::MAX);
        assert!(parsed.memory_bytes().is_err());
    }

    #[test]
    fn terminal_events_map_to_exit_codes() {
        let mut task_id = None;
        let finished = handle_event(RunEvent::Finished { exit_code: 7 }, &mut task_id)
            .expect("finished");
        assert_eq!(finished, Some(7));

        let failed = handle_event(
            RunEvent::Failed {
                message: "boom".to_string(),
            },
            &mut task_id,
        )
        .expect("failed");
        assert_eq!(failed, Some(EXIT_FAILURE));

        let admission = handle_event(
            RunEvent::Admission {
                task_id: Some("task-9".to_string()),
                decision: Some("run_local".to_string()),
            },
            &mut task_id,
        )
        .expect("admission");
        assert_eq!(admission, None);
        assert_eq!(task_id.as_deref(), Some("task-9"));
    }

    #[test]
    fn out_of_range_exit_codes_fall_back_to_failure() {
        assert_eq!(normalize_exit_code(0), 0);
        assert_eq!(normalize_exit_code(255), 255);
        assert_eq!(normalize_exit_code(256), EXIT_FAILURE);
        assert_eq!(normalize_exit_code(-1), EXIT_FAILURE);
    }

    #[test]
    fn error_body_detail_is_reduced_to_one_line() {
        assert_eq!(first_line("  bad request\nstack trace\n"), "bad request");
        assert_eq!(first_line("   \n"), "(no detail)");
    }

    /// End-to-end framing tests against an in-process HTTP server. These need
    /// no agent, but they exercise the real request, streaming and exit code
    /// path.
    mod fake_agent {
        use super::*;
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::time::Duration;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        static COUNTER: AtomicU32 = AtomicU32::new(0);

        fn data_dir_with_identity() -> PathBuf {
            let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
            let dir = std::env::temp_dir().join(format!(
                "mesh-cli-test-{}-{unique}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).expect("create temp dir");
            std::fs::write(
                dir.join("identity.json"),
                r#"{"node_id":"node-test","control_token":"test-token"}"#,
            )
            .expect("write identity");
            dir
        }

        fn headers_end(buffer: &[u8]) -> Option<usize> {
            buffer.windows(4).position(|window| window == b"\r\n\r\n")
        }

        fn content_length(headers: &str) -> Option<usize> {
            headers.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                if name.trim().eq_ignore_ascii_case("content-length") {
                    value.trim().parse().ok()
                } else {
                    None
                }
            })
        }

        /// Serve exactly one request, then write `body` in two pieces so the
        /// client sees a line split across reads.
        async fn serve_once(body: &'static str) -> (u16, tokio::task::JoinHandle<String>) {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
            let port = listener.local_addr().expect("local addr").port();
            let handle = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.expect("accept");
                let mut buffer = Vec::new();
                let mut chunk = [0u8; 2048];
                loop {
                    let read = socket.read(&mut chunk).await.expect("read request");
                    if read == 0 {
                        break;
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                    if let Some(end) = headers_end(&buffer) {
                        let headers = String::from_utf8_lossy(&buffer[..end]).to_string();
                        let length = content_length(&headers).unwrap_or(0);
                        if buffer.len() >= end + 4 + length {
                            break;
                        }
                    }
                }
                let request = String::from_utf8_lossy(&buffer).to_string();

                socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nConnection: close\r\n\r\n",
                    )
                    .await
                    .expect("write head");
                let split = body.len().saturating_sub(12);
                socket
                    .write_all(body[..split].as_bytes())
                    .await
                    .expect("write first half");
                tokio::time::sleep(Duration::from_millis(30)).await;
                socket
                    .write_all(body[split..].as_bytes())
                    .await
                    .expect("write second half");
                let _ = socket.shutdown().await;
                request
            });
            (port, handle)
        }

        fn global(dir: PathBuf, port: u16) -> GlobalArgs {
            GlobalArgs {
                data_dir: Some(dir),
                port: Some(port),
            }
        }

        fn run_args(program: &str, rest: &[&str]) -> RunArgs {
            let mut workload = vec![program.to_string()];
            workload.extend(rest.iter().map(|value| value.to_string()));
            RunArgs {
                name: Some("job".to_string()),
                timeout_ms: Some(500),
                inputs: Vec::new(),
                outputs: Vec::new(),
                memory_mb: Some(64),
                cpus: Some(1.0),
                gpu: false,
                workload,
            }
        }

        #[tokio::test]
        async fn streams_events_without_buffering_and_returns_the_workload_code() {
            let body = concat!(
                "{\"event\":\"admission\",\"task_id\":\"task-1\",\"outcome\":\"run_remote\"}\n",
                "{\"event\":\"started\",\"task_id\":\"task-1\"}\n",
                "{\"event\":\"stdout\",\"line\":\"hello from the workload\"}\n",
                "{\"event\":\"stderr\",\"line\":\"a warning\"}\n",
                "{\"event\":\"finished\",\"exit_code\":7}\n"
            );
            let (port, server) = serve_once(body).await;
            let dir = data_dir_with_identity();
            let exit = tokio::time::timeout(
                Duration::from_secs(10),
                execute(&global(dir.clone(), port), run_args("echo", &["-n", "hi"])),
            )
            .await
            .expect("run did not finish")
            .expect("run succeeds");
            assert_eq!(exit, 7);

            let request = server.await.expect("server task");
            assert!(request.starts_with("POST /v1/run "), "got: {request}");
            assert!(request
                .to_ascii_lowercase()
                .contains("authorization: bearer test-token"));
            assert!(request.contains("application/x-ndjson"));
            assert!(request.contains("\"program\":\"echo\""));
            assert!(request.contains("\"args\":[\"-n\",\"hi\"]"));
            assert!(request.contains("\"memory_bytes\":67108864"));
            assert!(request.contains("\"cpu_millis\":1000"));
            assert!(request.contains("\"name\":\"job\""));
            let _ = std::fs::remove_dir_all(dir);
        }

        #[tokio::test]
        async fn a_stream_without_a_terminal_event_exits_two() {
            let body = "{\"event\":\"admission\",\"task_id\":\"task-1\",\"outcome\":\"run_local\"}\n";
            let (port, server) = serve_once(body).await;
            let dir = data_dir_with_identity();
            let exit = tokio::time::timeout(
                Duration::from_secs(10),
                execute(&global(dir.clone(), port), run_args("true", &[])),
            )
            .await
            .expect("run did not finish")
            .expect("run returns the incomplete-stream code, not an error");
            assert_eq!(exit, EXIT_STREAM_INCOMPLETE);
            let _ = server.await;
            let _ = std::fs::remove_dir_all(dir);
        }

        #[tokio::test]
        async fn an_unreachable_agent_maps_to_exit_three() {
            // Reserve a port, then close it so nothing is listening.
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
            let port = listener.local_addr().expect("addr").port();
            drop(listener);

            let dir = data_dir_with_identity();
            let error = execute(&global(dir.clone(), port), run_args("true", &[]))
                .await
                .expect_err("agent is down");
            assert_eq!(error.code, crate::error::EXIT_AGENT_DOWN);
            assert!(error.verbatim);
            assert!(error.message.contains(&format!("127.0.0.1:{port}")));
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}
