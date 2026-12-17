//! LLM harness (`thevel`) bridge.
//!
//! The harness lives in the `mesh-harness` workspace of this repository. This
//! module only reports what is really installed on the machine and executes the
//! headless CLI; it never fabricates a "ready" state. If the harness has not
//! been built (`packages/harness/dist/cli.js` missing) or Node.js is not on
//! `PATH`, the status says so and task execution fails with that reason.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Path of the compiled CLI relative to the `mesh-harness` workspace root.
const CLI_REL: &str = "packages/harness/dist/cli.js";
const MAX_OUTPUT_BYTES: usize = 32 * 1024;
const DEFAULT_SERVER: &str = "http://127.0.0.1:4747";

/// Real installation state of the LLM harness on this machine.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessStatus {
    /// `dist/cli.js` exists on disk.
    pub built: bool,
    /// `node` answered `--version`.
    pub node_available: bool,
    pub node_version: Option<String>,
    /// Harness workspace root, when the build was found.
    pub root: Option<String>,
    /// Absolute path of the compiled CLI, when found.
    pub cli: Option<String>,
    /// Loopback API base of the harness server.
    pub server_url: String,
    /// The server answered `GET /api/health`.
    pub server_online: bool,
    pub server_version: Option<String>,
    /// Built and Node available: tasks of type `harness` can run.
    pub ready: bool,
    /// Human readable explanation of the current state.
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessExecution {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
    pub timed_out: bool,
    pub command: String,
}

fn truncate(s: &str) -> String {
    if s.len() <= MAX_OUTPUT_BYTES {
        return s.to_string();
    }
    let mut end = MAX_OUTPUT_BYTES;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}.[truncated {} bytes]", &s[..end], s.len() - end)
}

fn ancestors(path: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    path.ancestors().take(10).map(Path::to_path_buf)
}

/// Find the `mesh-harness` workspace root that contains a built CLI.
///
/// Search order: `MESH_HARNESS_DIR`, the executable directory, the process
/// working directory (each walked upwards), and finally a nested
/// `mesh-harness` directory below any of those.
pub fn locate_root() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Ok(dir) = std::env::var("MESH_HARNESS_DIR") {
        let base = PathBuf::from(dir);
        candidates.push(base.clone());
        candidates.push(base.join("mesh-harness"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.extend(ancestors(dir));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.extend(ancestors(&cwd));
    }

    for candidate in candidates {
        if candidate.join(CLI_REL).is_file() {
            return Some(candidate);
        }
        let nested = candidate.join("mesh-harness");
        if nested.join(CLI_REL).is_file() {
            return Some(nested);
        }
    }
    None
}

/// Version of the Node.js runtime that would run the CLI.
pub async fn node_version() -> Option<String> {
    let mut cmd = tokio::process::Command::new("node");
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let output = tokio::time::timeout(Duration::from_secs(5), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if version.is_empty() {
        None
    } else {
        Some(version)
    }
}

fn server_url() -> String {
    std::env::var("MESH_HARNESS_SERVER").unwrap_or_else(|_| DEFAULT_SERVER.to_string())
}

/// Probe the harness HTTP server; a closed port is a normal, honest result.
async fn probe_server(url: &str) -> (bool, Option<String>) {
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_millis(700))
        .build()
    {
        Ok(c) => c,
        Err(_) => return (false, None),
    };
    let endpoint = format!("{}/api/health", url.trim_end_matches('/'));
    match client.get(&endpoint).send().await {
        Ok(resp) if resp.status().is_success() => {
            let body: Value = resp.json().await.unwrap_or(Value::Null);
            let version = body
                .get("version")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            (true, version)
        }
        _ => (false, None),
    }
}

fn describe(built: bool, node: Option<&str>, cli: Option<&Path>) -> (bool, String) {
    match (built, node) {
        (true, Some(v)) => (
            true,
            format!(
                "Harness CLI found at {} (Node {v}).",
                cli.map(|p| p.display().to_string())
                    .unwrap_or_else(|| CLI_REL.to_string())
            ),
        ),
        (true, None) => (
            false,
            "The harness is built but Node.js is not on PATH, so it cannot start.".to_string(),
        ),
        (false, _) => (
            false,
            "The harness is not built: packages/harness/dist/cli.js does not exist. \
             Run `npm install && npm run build` in mesh-harness."
                .to_string(),
        ),
    }
}

/// Read the real installation state. Never mutates or installs anything.
pub async fn status() -> HarnessStatus {
    let root = locate_root();
    let cli_path = root.as_ref().map(|r| r.join(CLI_REL));
    let built = cli_path.as_ref().is_some_and(|p| p.is_file());
    let node = node_version().await;
    let url = server_url();
    let (server_online, server_version) = probe_server(&url).await;
    let (ready, detail) = describe(built, node.as_deref(), cli_path.as_deref());

    HarnessStatus {
        built,
        node_available: node.is_some(),
        node_version: node,
        root: root.as_ref().map(|p| p.display().to_string()),
        cli: cli_path.as_ref().map(|p| p.display().to_string()),
        server_url: url,
        server_online,
        server_version,
        ready,
        detail,
    }
}

/// Run one headless harness turn for a task payload.
///
/// Payload fields: `prompt` (required), `cwd` (optional, must exist),
/// `model`, `provider`, `max_turns`, `permission_mode`.
pub async fn run(payload: &Value, timeout_ms: u64) -> Result<HarnessExecution, String> {
    let prompt = payload
        .get("prompt")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    if prompt.is_empty() {
        return Err("payload.prompt is required for harness tasks".into());
    }

    let root = locate_root().ok_or_else(|| {
        "the LLM harness is not built on this machine: packages/harness/dist/cli.js is missing"
            .to_string()
    })?;
    let cli = root.join(CLI_REL);
    if !cli.is_file() {
        return Err(format!("harness CLI missing at {}", cli.display()));
    }
    if node_version().await.is_none() {
        return Err("node was not found on PATH; the harness cannot run".into());
    }

    let cwd = match payload.get("cwd").and_then(|v| v.as_str()) {
        Some(dir) if !dir.trim().is_empty() => {
            let path = PathBuf::from(dir);
            if !path.is_dir() {
                return Err(format!("payload.cwd is not a directory: {}", path.display()));
            }
            path
        }
        _ => root.clone(),
    };

    let mut cmd = tokio::process::Command::new("node");
    cmd.arg(&cli).arg("-p").arg(&prompt);
    match payload.get("output_format").and_then(|v| v.as_str()) {
        Some(fmt @ ("text" | "json" | "stream-json")) => {
            cmd.arg("--output-format").arg(fmt);
        }
        _ => {
            cmd.arg("--output-format").arg("text");
        }
    }
    if let Some(model) = payload.get("model").and_then(|v| v.as_str()) {
        if !model.trim().is_empty() {
            cmd.arg("--model").arg(model);
        }
    }
    if let Some(provider) = payload.get("provider").and_then(|v| v.as_str()) {
        if !provider.trim().is_empty() {
            cmd.arg("--provider").arg(provider);
        }
    }
    if let Some(turns) = payload.get("max_turns").and_then(|v| v.as_u64()) {
        cmd.arg("--max-turns").arg(turns.to_string());
    }
    if let Some(mode) = payload.get("permission_mode").and_then(|v| v.as_str()) {
        match mode {
            "default" | "auto" | "acceptEdits" | "plan" | "bypass" => {
                cmd.arg("--permission-mode").arg(mode);
            }
            _ => {}
        }
    }

    cmd.current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let started = Instant::now();
    let child = cmd
        .spawn()
        .map_err(|e| format!("failed to start node: {e}"))?;

    let timeout = Duration::from_millis(timeout_ms.clamp(1_000, 30 * 60 * 1_000));
    let waited = tokio::time::timeout(timeout, child.wait_with_output()).await;
    let duration_ms = started.elapsed().as_millis() as u64;

    let command = format!("node {}", cli.display());
    match waited {
        Ok(Ok(output)) => Ok(HarnessExecution {
            exit_code: output.status.code(),
            stdout: truncate(&String::from_utf8_lossy(&output.stdout)),
            stderr: truncate(&String::from_utf8_lossy(&output.stderr)),
            duration_ms,
            timed_out: false,
            command,
        }),
        Ok(Err(e)) => Err(format!("harness process failed: {e}")),
        Err(_) => Ok(HarnessExecution {
            exit_code: None,
            stdout: String::new(),
            stderr: format!("harness timed out after {} ms", timeout.as_millis()),
            duration_ms,
            timed_out: true,
            command,
        }),
    }
}

/// Convert an execution into the generic worker result shape.
pub fn outcome(exec: HarnessExecution) -> Value {
    json!({
        "exit_code": exec.exit_code,
        "stdout": exec.stdout,
        "stderr": exec.stderr,
        "duration_ms": exec.duration_ms,
        "timed_out": exec.timed_out,
        "command": exec.command,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn description_is_honest_when_not_built() {
        let (ready, detail) = describe(false, Some("v22.0.0"), None);
        assert!(!ready);
        assert!(detail.contains("not built"));
    }

    #[test]
    fn description_requires_node() {
        let cli = PathBuf::from("/tmp/cli.js");
        let (ready, detail) = describe(true, None, Some(&cli));
        assert!(!ready);
        assert!(detail.contains("Node.js"));
    }

    #[test]
    fn description_ready_when_built_and_node_present() {
        let cli = PathBuf::from("/tmp/cli.js");
        let (ready, detail) = describe(true, Some("v22.0.0"), Some(&cli));
        assert!(ready);
        assert!(detail.contains("v22.0.0"));
    }

    #[test]
    fn truncation_keeps_utf8_boundaries() {
        let input = "é".repeat(MAX_OUTPUT_BYTES);
        let out = truncate(&input);
        assert!(out.len() > MAX_OUTPUT_BYTES);
        assert!(out.contains("[truncated"));
    }
}
