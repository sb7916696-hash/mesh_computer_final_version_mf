//! Python execution adapter for Mesh-Compute.
//!
//! Provides [`PythonExecutor`], a wrapper around `tokio::process::Command`
//! that runs Python scripts (inline code or files), capturing stdout/stderr
//! and enforcing a timeout.

use std::time::{Duration, Instant};

use thiserror::Error;
use tokio::process::Command;
use tracing::{debug, warn};

/// Result of a Python execution.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PythonResult {
    /// Process exit code (or -1 if the process was terminated by a signal).
    pub exit_code: i32,
    /// Captured standard output.
    pub stdout: String,
    /// Captured standard error.
    pub stderr: String,
    /// Wall-clock duration of the execution in milliseconds.
    pub duration_ms: u64,
}

/// Errors that can occur while executing Python.
#[derive(Debug, Error)]
pub enum PythonExecutionError {
    /// Failed to spawn the underlying process.
    #[error("failed to spawn python process: {0}")]
    Spawn(#[from] std::io::Error),
    /// The execution did not finish within the configured timeout.
    #[error("python execution timed out after {timeout_ms} ms")]
    Timeout { timeout_ms: u64 },
}

/// Executor for Python scripts.
#[derive(Debug, Clone)]
pub struct PythonExecutor {
    python_bin: String,
    timeout_ms: u64,
    /// Directory the script runs in. A task's staged files live here, so a
    /// script can open `data.csv` without knowing any absolute path.
    cwd: Option<std::path::PathBuf>,
    env: Vec<(String, String)>,
}

impl PythonExecutor {
    /// Create a new executor with the given timeout (in milliseconds) using `python`.
    pub fn new(timeout_ms: u64) -> Self {
        Self {
            python_bin: "python".to_string(),
            timeout_ms,
            cwd: None,
            env: Vec::new(),
        }
    }

    /// Create an executor with a custom Python binary and timeout.
    pub fn with_python_bin(python_bin: impl Into<String>, timeout_ms: u64) -> Self {
        Self {
            python_bin: python_bin.into(),
            timeout_ms,
            cwd: None,
            env: Vec::new(),
        }
    }

    /// Run the script inside `dir`.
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
        cmd.kill_on_drop(true);
    }

    /// Create an executor with a default 30s timeout.
    pub fn default_timeout() -> Self {
        Self::new(30_000)
    }

    /// Timeout configured for this executor, in milliseconds.
    pub fn timeout_ms(&self) -> u64 {
        self.timeout_ms
    }

    /// Python binary used by this executor.
    pub fn python_bin(&self) -> &str {
        &self.python_bin
    }

    /// Run inline Python code via `python -c`.
    pub async fn run_code(&self, code: &str) -> Result<PythonResult, PythonExecutionError> {
        debug!(code = %code, timeout_ms = self.timeout_ms, "running inline python code");

        let start = Instant::now();
        let mut cmd = Command::new(&self.python_bin);
        cmd.arg("-c").arg(code);
        self.prepare(&mut cmd);

        let timeout = Duration::from_millis(self.timeout_ms);
        let output = tokio::time::timeout(timeout, cmd.output())
            .await
            .map_err(|_| {
                warn!(code = %code, "python execution timed out");
                PythonExecutionError::Timeout {
                    timeout_ms: self.timeout_ms,
                }
            })?
            .map_err(PythonExecutionError::Spawn)?;

        let duration_ms = start.elapsed().as_millis() as u64;
        Ok(PythonResult {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
            duration_ms,
        })
    }

    /// Run a Python script file.
    pub async fn run_file(&self, path: &str) -> Result<PythonResult, PythonExecutionError> {
        self.run_file_with_args(path, &[]).await
    }

    /// Run a Python script file with extra arguments.
    pub async fn run_file_with_args(
        &self,
        path: &str,
        args: &[&str],
    ) -> Result<PythonResult, PythonExecutionError> {
        debug!(path = %path, ?args, timeout_ms = self.timeout_ms, "running python script file");

        let start = Instant::now();
        let mut cmd = Command::new(&self.python_bin);
        cmd.arg(path);
        cmd.args(args);
        self.prepare(&mut cmd);

        let timeout = Duration::from_millis(self.timeout_ms);
        let output = tokio::time::timeout(timeout, cmd.output())
            .await
            .map_err(|_| {
                warn!(path = %path, "python execution timed out");
                PythonExecutionError::Timeout {
                    timeout_ms: self.timeout_ms,
                }
            })?
            .map_err(PythonExecutionError::Spawn)?;

        let duration_ms = start.elapsed().as_millis() as u64;
        Ok(PythonResult {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
            duration_ms,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::fs;

    #[tokio::test]
    async fn run_code_prints() {
        let executor = PythonExecutor::new(5_000);
        let result = executor
            .run_code("print('hello')")
            .await
            .expect("run_code failed");
        assert_eq!(result.exit_code, 0);
        assert_eq!(result.stdout.trim(), "hello");
    }

    #[tokio::test]
    async fn run_code_nonzero_exit() {
        let executor = PythonExecutor::new(5_000);
        let result = executor
            .run_code("import sys; sys.exit(7)")
            .await
            .expect("run_code failed");
        assert_eq!(result.exit_code, 7);
    }

    #[tokio::test]
    async fn run_code_captures_stderr() {
        let executor = PythonExecutor::new(5_000);
        let result = executor
            .run_code("import sys; sys.stderr.write('boom\\n')")
            .await
            .expect("run_code failed");
        assert!(result.stderr.contains("boom"));
    }

    #[tokio::test]
    async fn run_file_executes() {
        let dir = env::temp_dir();
        let path = dir.join("mesh_python_test.py");
        fs::write(&path, "print('from file')\n").expect("write failed");

        let executor = PythonExecutor::new(5_000);
        let result = executor
            .run_file(path.to_str().unwrap())
            .await
            .expect("run_file failed");
        assert_eq!(result.exit_code, 0);
        assert_eq!(result.stdout.trim(), "from file");

        let _ = fs::remove_file(&path);
    }

    #[tokio::test]
    async fn run_file_with_args() {
        let dir = env::temp_dir();
        let path = dir.join("mesh_python_args.py");
        fs::write(&path, "import sys; print(sys.argv[1])\n").expect("write failed");

        let executor = PythonExecutor::new(5_000);
        let result = executor
            .run_file_with_args(path.to_str().unwrap(), &["hello-arg"])
            .await
            .expect("run_file_with_args failed");
        assert_eq!(result.exit_code, 0);
        assert_eq!(result.stdout.trim(), "hello-arg");

        let _ = fs::remove_file(&path);
    }

    #[tokio::test]
    async fn times_out() {
        let executor = PythonExecutor::new(100);
        let result = executor.run_code("import time; time.sleep(10)").await;
        assert!(matches!(result, Err(PythonExecutionError::Timeout { .. })));
    }
}
