//! Native task execution adapter for Mesh-Compute.
//!
//! Provides [`NativeTaskExecutor`], a small wrapper around `tokio::process::Command`
//! that runs a (shell) command, captures its stdout/stderr and enforces a timeout.

use std::time::{Duration, Instant};

use thiserror::Error;
use tokio::process::Command;
use tracing::{debug, warn};

/// Result of a native task execution.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TaskResult {
    /// Process exit code (or -1 if the process was terminated by a signal).
    pub exit_code: i32,
    /// Captured standard output.
    pub stdout: String,
    /// Captured standard error.
    pub stderr: String,
    /// Wall-clock duration of the execution in milliseconds.
    pub duration_ms: u64,
}

/// Errors that can occur while executing a native task.
#[derive(Debug, Error)]
pub enum TaskExecutionError {
    /// Failed to spawn the underlying process.
    #[error("failed to spawn command: {0}")]
    Spawn(#[from] std::io::Error),
    /// The command did not finish within the configured timeout.
    #[error("command timed out after {timeout_ms} ms")]
    Timeout { timeout_ms: u64 },
}

/// Executor for native (shell) tasks.
#[derive(Debug, Clone)]
pub struct NativeTaskExecutor {
    timeout_ms: u64,
    /// Directory the command runs in. A task's staged files live here.
    cwd: Option<std::path::PathBuf>,
    env: Vec<(String, String)>,
}

impl NativeTaskExecutor {
    /// Create a new executor with the given timeout (in milliseconds).
    pub fn new(timeout_ms: u64) -> Self {
        Self {
            timeout_ms,
            cwd: None,
            env: Vec::new(),
        }
    }

    /// Run the command inside `dir`.
    pub fn with_current_dir(mut self, dir: impl Into<std::path::PathBuf>) -> Self {
        self.cwd = Some(dir.into());
        self
    }

    /// Add one environment variable for the child process.
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    fn prepare(&self, cmd: &mut Command) {
        if let Some(dir) = &self.cwd {
            cmd.current_dir(dir);
        }
        for (key, value) in &self.env {
            cmd.env(key, value);
        }
    }

    /// Create an executor with a default 30s timeout.
    pub fn default_timeout() -> Self {
        Self::new(30_000)
    }

    /// Timeout configured for this executor, in milliseconds.
    pub fn timeout_ms(&self) -> u64 {
        self.timeout_ms
    }

    /// Run a shell command string, capturing stdout/stderr and enforcing the timeout.
    pub async fn execute(&self, command: &str) -> Result<TaskResult, TaskExecutionError> {
        debug!(command = %command, timeout_ms = self.timeout_ms, "executing native task");

        let start = Instant::now();
        let mut cmd = if cfg!(target_os = "windows") {
            let mut c = Command::new("cmd");
            c.args(["/C", command]);
            c
        } else {
            let mut c = Command::new("sh");
            c.args(["-c", command]);
            c
        };
        self.prepare(&mut cmd);
        cmd.kill_on_drop(true);

        let timeout = Duration::from_millis(self.timeout_ms);
        let output = tokio::time::timeout(timeout, cmd.output())
            .await
            .map_err(|_| {
                warn!(command = %command, "native task timed out");
                TaskExecutionError::Timeout {
                    timeout_ms: self.timeout_ms,
                }
            })?
            .map_err(TaskExecutionError::Spawn)?;

        let duration_ms = start.elapsed().as_millis() as u64;
        Ok(TaskResult {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
            duration_ms,
        })
    }

    /// Run a program directly with the given arguments (no shell).
    pub async fn execute_program(
        &self,
        program: &str,
        args: &[&str],
    ) -> Result<TaskResult, TaskExecutionError> {
        debug!(program = %program, ?args, timeout_ms = self.timeout_ms, "executing native program");

        let start = Instant::now();
        // Windows cannot CreateProcess a batch file. `hadoop` and
        // `spark-submit` are `.cmd` wrappers there, so a program whose name
        // ends in `.cmd`/`.bat` is launched through `cmd /C`, which is what a
        // user typing it in a terminal gets.
        let mut cmd = if cfg!(target_os = "windows") && is_batch_file(program) {
            let mut c = Command::new("cmd");
            c.arg("/C").arg(program);
            c
        } else {
            Command::new(program)
        };
        cmd.args(args);
        self.prepare(&mut cmd);
        cmd.kill_on_drop(true);

        let timeout = Duration::from_millis(self.timeout_ms);
        let output = tokio::time::timeout(timeout, cmd.output())
            .await
            .map_err(|_| TaskExecutionError::Timeout {
                timeout_ms: self.timeout_ms,
            })?
            .map_err(TaskExecutionError::Spawn)?;

        let duration_ms = start.elapsed().as_millis() as u64;
        Ok(TaskResult {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
            duration_ms,
        })
    }
}

/// A program that is a Windows shell script rather than an executable.
fn is_batch_file(program: &str) -> bool {
    let lower = program.to_ascii_lowercase();
    lower.ends_with(".cmd") || lower.ends_with(".bat")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_files_are_recognised_case_insensitively() {
        assert!(is_batch_file(r"C:\hadoop\bin\hadoop.cmd"));
        assert!(is_batch_file("SPARK-SUBMIT.CMD"));
        assert!(is_batch_file("run.bat"));
        assert!(!is_batch_file("python.exe"));
        assert!(!is_batch_file("hadoop"));
    }

    #[tokio::test]
    async fn echo_command() {
        let executor = NativeTaskExecutor::new(5_000);
        let result = executor.execute("echo hello").await.expect("execute failed");
        assert_eq!(result.exit_code, 0);
        assert_eq!(result.stdout.trim(), "hello");
    }

    #[tokio::test]
    async fn execute_program_echo() {
        let executor = NativeTaskExecutor::new(5_000);
        let result = executor
            .execute_program("cmd", &["/C", "echo", "world"])
            .await
            .expect("execute_program failed");
        assert_eq!(result.exit_code, 0);
        assert!(result.stdout.contains("world"));
    }

    #[tokio::test]
    async fn nonzero_exit_code() {
        let executor = NativeTaskExecutor::new(5_000);
        let result = executor.execute("exit 7").await.expect("execute failed");
        // cmd /C exit 7 -> exit code 7
        assert_eq!(result.exit_code, 7);
    }

    #[tokio::test]
    async fn times_out() {
        let executor = NativeTaskExecutor::new(100);
        let result = executor.execute("ping -n 5 127.0.0.1").await;
        assert!(matches!(result, Err(TaskExecutionError::Timeout { .. })));
    }
}