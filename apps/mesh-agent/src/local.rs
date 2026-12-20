//! Local workload execution with streamed output, timeout and cancellation.
//!
//! Owned by the agent-core workstream. `mesh run` sees these events in order;
//! the dashboard shows them live. No shell is involved: the program is spawned
//! with an explicit argv, so a crafted argument cannot become a second command.
//! The one exception is a batch launcher (`.cmd`/`.bat`), which Windows cannot
//! `CreateProcess` directly — those go through `cmd /C <program> <args>` exactly
//! like `mesh-runtime-native` does, and the program path is still passed as a
//! single argv element, never spliced into a command string.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, watch};

/// Environment a child inherits from this process. Anything else — proxies,
/// tokens, cloud credentials, the daemon's own `MESH_*` settings — stays out of
/// the workload.
pub const ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "PATHEXT",
    "SystemRoot",
    "SYSTEMROOT",
    "LOCALAPPDATA",
    // Real tools (Blender, Python's launcher, Qt apps, installers' helpers)
    // resolve their config and user directories through these. None of them
    // is a secret; leaving them out makes tools fail or warn on a peer.
    "APPDATA",
    "ProgramData",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramW6432",
    "CommonProgramFiles",
    "CommonProgramFiles(x86)",
    "ALLUSERSPROFILE",
    "PUBLIC",
    "SystemDrive",
    "HOMEDRIVE",
    "HOMEPATH",
    "windir",
    "ComSpec",
    "OS",
    "COMPUTERNAME",
    "USERNAME",
    "USERDOMAIN",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "TEMP",
    "TMP",
    "HOME",
    "USERPROFILE",
    "LANG",
    "LC_ALL",
];

/// A single emitted line longer than this is flushed early so a child that
/// never writes a newline cannot grow the agent's memory without bound.
const MAX_LINE_BYTES: usize = 64 * 1024;

/// How long the agent waits for the pipes to drain after the child is gone.
/// A killed batch launcher can leave a grandchild holding the pipe open; the
/// agent must still return promptly.
const DRAIN_GRACE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
pub struct LocalSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    /// Only variables an operator explicitly allowed reach the child.
    pub env: BTreeMap<String, String>,
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalEvent {
    Started { pid: Option<u32> },
    Stdout(String),
    Stderr(String),
    Cancelled,
    Exited { exit_code: i32, duration_ms: u64 },
    Failed { error: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalOutcome {
    pub exit_code: i32,
    pub duration_ms: u64,
    pub cancelled: bool,
    pub stdout_bytes: u64,
    pub stderr_bytes: u64,
    /// Populated for `Failed` only, so the caller can report the real reason
    /// instead of a generic exit code.
    pub error: Option<String>,
}

impl LocalOutcome {
    pub fn failed(reason: impl Into<String>) -> Self {
        Self {
            exit_code: -1,
            duration_ms: 0,
            cancelled: false,
            stdout_bytes: 0,
            stderr_bytes: 0,
            error: Some(reason.into()),
        }
    }
}

/// True for a Windows batch launcher, which `CreateProcess` cannot start.
pub fn is_batch_file(program: &str) -> bool {
    let lower = program.to_ascii_lowercase();
    lower.ends_with(".cmd") || lower.ends_with(".bat")
}

/// Split a spec into the actual executable and argv.
///
/// This is the only place that decides to involve a command interpreter, which
/// makes the "arguments never become a command" property testable.
pub fn command_argv(spec: &LocalSpec) -> (String, Vec<String>) {
    if cfg!(windows) && is_batch_file(&spec.program) {
        let mut argv = Vec::with_capacity(spec.args.len() + 2);
        argv.push("/C".to_string());
        argv.push(spec.program.clone());
        argv.extend(spec.args.iter().cloned());
        ("cmd".to_string(), argv)
    } else {
        (spec.program.clone(), spec.args.clone())
    }
}

/// Reject keys that would smuggle a second assignment or preload a library.
pub fn env_key_is_allowed(key: &str) -> bool {
    !key.is_empty()
        && !key.contains('=')
        && !key.contains('\0')
        && !key.to_ascii_uppercase().starts_with("LD_")
        && !key.to_ascii_uppercase().starts_with("DYLD_")
}

/// The child environment: allowlisted parent values, then the caller's own
/// variables. Rejected keys are dropped, never passed through.
pub fn build_env(requested: &BTreeMap<String, String>) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = Vec::new();
    for key in ENV_ALLOWLIST {
        if let Some(value) = std::env::var_os(key) {
            env.push(((*key).to_string(), value.to_string_lossy().to_string()));
        }
    }
    for (key, value) in requested {
        if !env_key_is_allowed(key) {
            tracing::warn!(key = %sanitize(key), "dropping disallowed workload environment key");
            continue;
        }
        env.retain(|(existing, _)| !existing.eq_ignore_ascii_case(key));
        env.push((key.clone(), value.clone()));
    }
    env
}

/// Key previews in logs must not carry a value or a newline.
fn sanitize(key: &str) -> String {
    key.chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect::<String>()
}

/// Tools whose installers do not put them on `PATH`. A job arriving from a peer
/// names them by file name, so look in their standard install folders.
fn resolve_installed_tool<P: AsRef<std::ffi::OsStr>>(program: P) -> std::ffi::OsString {
    let program = program.as_ref().to_os_string();
    let name = program.to_string_lossy().to_ascii_lowercase();
    if name != "blender" && name != "blender.exe" {
        return program;
    }
    let Some(files) = std::env::var_os("ProgramFiles") else {
        return program;
    };
    let mut found: Vec<PathBuf> =
        std::fs::read_dir(PathBuf::from(files).join("Blender Foundation"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path().join("blender.exe"))
            .filter(|path| path.is_file())
            .collect();
    found.sort();
    found.pop().map(PathBuf::into_os_string).unwrap_or(program)
}

/// Run one workload, forwarding output to `events` and honouring `cancel`.
///
/// Event contract: `Started` first, then zero or more `Stdout`/`Stderr`, then
/// exactly one terminal event — `Exited`, `Cancelled`, or `Failed`.
pub async fn run(
    spec: LocalSpec,
    events: mpsc::Sender<LocalEvent>,
    mut cancel: watch::Receiver<bool>,
) -> LocalOutcome {
    let started_at = Instant::now();

    if let Err(error) = check_working_directory(&spec.cwd) {
        let _ = events.send(LocalEvent::Failed {
            error: error.clone(),
        }).await;
        return LocalOutcome::failed(error);
    }

    let (program, argv) = command_argv(&spec);
    let mut program = resolve_installed_tool(program);
    // A program that travelled with the job sits in the working directory, and
    // a relative name is not looked up there by the OS.
    if let Some(rest) = program.to_str().and_then(|p| p.strip_prefix("./")) {
        program = std::path::Path::new(&spec.cwd).join(rest).into_os_string();
    }
    let mut cmd = Command::new(&program);
    cmd.args(&argv)
        .current_dir(&spec.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env_clear();
    for (key, value) in build_env(&spec.env) {
        cmd.env(key, value);
    }
    #[cfg(windows)]
    {
        // No console window for a workload started by a resident background
        // agent; a render should not flash a terminal on the owner's desktop.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child: Child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            let error = format!("cannot start `{}`: {e}", sanitize(&spec.program));
            let _ = events.send(LocalEvent::Failed { error: error.clone() }).await;
            return LocalOutcome::failed(error);
        }
    };

    let pid = child.id();
    if events.send(LocalEvent::Started { pid }).await.is_err() {
        // Nobody is listening any more; do not leave the child running.
        let _ = child.kill().await;
        return LocalOutcome::failed("output stream closed before the task started");
    }

    let stdout_pump = child
        .stdout
        .take()
        .map(|stdout| tokio::spawn(pump(stdout, events.clone(), StreamKind::Stdout)));
    let stderr_pump = child
        .stderr
        .take()
        .map(|stderr| tokio::spawn(pump(stderr, events.clone(), StreamKind::Stderr)));

    let timeout = spec
        .timeout_ms
        .map(|ms| Duration::from_millis(ms.max(1)));
    let deadline = async {
        match timeout {
            Some(duration) => tokio::time::sleep(duration).await,
            None => std::future::pending::<()>().await,
        }
    };
    tokio::pin!(deadline);

    // A cancellation that arrived before we even spawned still kills the child.
    let mut kill_reason = if *cancel.borrow() {
        let _ = child.kill().await;
        Some(KillReason::Cancelled)
    } else {
        None
    };

    let status = if kill_reason.is_some() {
        None
    } else {
        // A dropped cancel sender means "nobody can cancel any more", not
        // "cancel now": the arm is disabled once `changed()` reports Err.
        let mut cancel_live = true;
        loop {
            tokio::select! {
                waited = child.wait() => break Some(waited),
                changed = cancel.changed(), if cancel_live => {
                    match changed {
                        Ok(()) => {
                            if *cancel.borrow() {
                                let _ = child.kill().await;
                                kill_reason = Some(KillReason::Cancelled);
                                break None;
                            }
                        }
                        Err(_) => cancel_live = false,
                    }
                }
                _ = &mut deadline => {
                    let _ = child.kill().await;
                    kill_reason = Some(KillReason::Timeout);
                    break None;
                }
            }
        }
    };

    // Both pipes close when the child is gone. Bound the wait anyway: a killed
    // `cmd /C` can leave a grandchild alive, and the caller needs its event.
    let stdout_bytes = match stdout_pump {
        Some(handle) => join_pump(handle).await,
        None => 0,
    };
    let stderr_bytes = match stderr_pump {
        Some(handle) => join_pump(handle).await,
        None => 0,
    };

    let duration_ms = started_at.elapsed().as_millis() as u64;

    let (exit_code, cancelled, error) = match (kill_reason, status) {
        (Some(KillReason::Cancelled), _) => {
            let _ = events.send(LocalEvent::Cancelled).await;
            (-1, true, None)
        }
        (Some(KillReason::Timeout), _) => {
            let ms = timeout.map(|d| d.as_millis()).unwrap_or(0);
            let error = format!("timed out after {ms} ms");
            let _ = events
                .send(LocalEvent::Failed {
                    error: error.clone(),
                })
                .await;
            (-1, false, Some(error))
        }
        (None, Some(Ok(status))) => {
            let code = status.code().unwrap_or(-1);
            let _ = events
                .send(LocalEvent::Exited {
                    exit_code: code,
                    duration_ms,
                })
                .await;
            (code, false, None)
        }
        (None, Some(Err(e))) => {
            let error = format!("waiting for `{}` failed: {e}", sanitize(&spec.program));
            let _ = events
                .send(LocalEvent::Failed {
                    error: error.clone(),
                })
                .await;
            (-1, false, Some(error))
        }
        (None, None) => {
            let error = "process state was lost".to_string();
            let _ = events
                .send(LocalEvent::Failed {
                    error: error.clone(),
                })
                .await;
            (-1, false, Some(error))
        }
    };

    LocalOutcome {
        exit_code,
        duration_ms,
        cancelled,
        stdout_bytes,
        stderr_bytes,
        error,
    }
}

fn check_working_directory(cwd: &Path) -> Result<(), String> {    if cwd.as_os_str().is_empty() {
        return Err("working directory was not provided".to_string());
    }
    match std::fs::metadata(cwd) {
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(format!("working directory {} is not a directory", cwd.display())),
        Err(e) => Err(format!("working directory {} does not exist: {e}", cwd.display())),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KillReason {
    Cancelled,
    Timeout,
}

/// Await one output pump, giving up (and stopping it) after the grace period so
/// a surviving grandchild cannot hold the agent open.
async fn join_pump(mut handle: tokio::task::JoinHandle<u64>) -> u64 {
    match tokio::time::timeout(DRAIN_GRACE, &mut handle).await {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) => 0,
        Err(_) => {
            handle.abort();
            tracing::warn!("output pipe did not drain before the grace period");
            0
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum StreamKind {
    Stdout,
    Stderr,
}

fn event_for(kind: StreamKind, line: String) -> LocalEvent {
    match kind {
        StreamKind::Stdout => LocalEvent::Stdout(line),
        StreamKind::Stderr => LocalEvent::Stderr(line),
    }
}

/// Forward one pipe as whole lines, lossily decoding non-UTF8 bytes, and return
/// the number of bytes read.
async fn pump<R>(reader: R, events: mpsc::Sender<LocalEvent>, kind: StreamKind) -> u64
where
    R: AsyncRead + Unpin,
{
    let mut reader = BufReader::new(reader);
    let mut line: Vec<u8> = Vec::new();
    let mut total = 0u64;

    loop {
        let newline_at;
        let taken;
        {
            let available = match reader.fill_buf().await {
                Ok(bytes) if !bytes.is_empty() => bytes,
                // EOF, or a read error: either way this pipe is finished.
                Ok(_) => break,
                Err(_) => break,
            };
            taken = available.len();
            match available.iter().position(|&b| b == b'\n') {
                Some(position) => {
                    line.extend_from_slice(&available[..position]);
                    newline_at = Some(position);
                }
                None => {
                    line.extend_from_slice(available);
                    newline_at = None;
                }
            }
        }

        match newline_at {
            Some(position) => {
                total += (position + 1) as u64;
                reader.consume(position + 1);
                emit(&events, kind, &mut line).await;
            }
            None => {
                total += taken as u64;
                reader.consume(taken);
                if line.len() >= MAX_LINE_BYTES {
                    emit(&events, kind, &mut line).await;
                }
            }
        }
    }

    if !line.is_empty() {
        emit(&events, kind, &mut line).await;
    }
    total
}

async fn emit(events: &mpsc::Sender<LocalEvent>, kind: StreamKind, line: &mut Vec<u8>) {
    let text = String::from_utf8_lossy(line);
    let text = text.trim_end_matches(['\r', '\n']).to_string();
    line.clear();
    // A closed receiver means the caller gave up; keep draining the pipe so the
    // child is never blocked on a full buffer, but stop trying to deliver.
    let _ = events.send(event_for(kind, text)).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc;

    /// A program + argv that prints `text` and exits, per platform.
    fn echo_spec(text: &str) -> LocalSpec {
        #[cfg(windows)]
        let spec = LocalSpec {
            program: "cmd".into(),
            args: vec!["/C".into(), "echo".into(), text.into()],
            cwd: std::env::temp_dir(),
            env: BTreeMap::new(),
            timeout_ms: Some(15_000),
        };
        #[cfg(not(windows))]
        let spec = LocalSpec {
            program: "sh".into(),
            args: vec!["-c".into(), format!("echo {text}")],
            cwd: std::env::temp_dir(),
            env: BTreeMap::new(),
            timeout_ms: Some(15_000),
        };
        spec
    }

    /// A command that keeps running until it is killed.
    fn sleeper_spec(timeout_ms: Option<u64>) -> LocalSpec {
        #[cfg(windows)]
        let spec = LocalSpec {
            // `ping -n 60` on loopback waits ~60s without a shell builtin.
            program: "cmd".into(),
            args: vec!["/C".into(), "ping -n 60 127.0.0.1 > NUL".into()],
            cwd: std::env::temp_dir(),
            env: BTreeMap::new(),
            timeout_ms,
        };
        #[cfg(not(windows))]
        let spec = LocalSpec {
            program: "sh".into(),
            args: vec!["-c".into(), "sleep 60".into()],
            cwd: std::env::temp_dir(),
            env: BTreeMap::new(),
            timeout_ms,
        };
        spec
    }

    #[test]
    fn safe_environment_keys_only() {
        assert!(env_key_is_allowed("MESH_TAG"));
        assert!(!env_key_is_allowed("BAD=KEY"));
        assert!(!env_key_is_allowed("LD_PRELOAD"));
        assert!(!env_key_is_allowed("DYLD_INSERT_LIBRARIES"));
        assert!(!env_key_is_allowed(""));
        assert!(!env_key_is_allowed("x\0y"));
    }

    #[test]
    fn allowlisted_parent_environment_is_copied_and_nothing_else() {
        // A key that exists in the parent but is not allowlisted must not leak.
        std::env::set_var("MESH_AGENT_TEST_SECRET", "leak-me");
        let requested = BTreeMap::new();
        let env = build_env(&requested);
        assert!(env.iter().all(|(k, _)| k != "MESH_AGENT_TEST_SECRET"));
        assert!(env.iter().all(|(k, _)| ENV_ALLOWLIST.contains(&k.as_str())));
        std::env::remove_var("MESH_AGENT_TEST_SECRET");
    }

    #[test]
    fn requested_variables_override_and_unsafe_ones_are_dropped() {
        let mut requested = BTreeMap::new();
        requested.insert("MESH_TAG".to_string(), "applied".to_string());
        requested.insert("LD_PRELOAD".to_string(), "/tmp/evil.so".to_string());
        let env = build_env(&requested);
        assert_eq!(
            env.iter()
                .find(|(k, _)| k == "MESH_TAG")
                .map(|(_, v)| v.as_str()),
            Some("applied")
        );
        assert!(env.iter().all(|(k, _)| k != "LD_PRELOAD"));
    }

    #[test]
    fn arguments_never_become_a_shell_command() {
        let spec = LocalSpec {
            program: "echo".into(),
            args: vec!["hi; rm -rf /".into(), "$(whoami)".into()],
            cwd: PathBuf::from("."),
            env: BTreeMap::new(),
            timeout_ms: None,
        };
        let (program, argv) = command_argv(&spec);
        assert_eq!(program, "echo");
        assert_eq!(argv, vec!["hi; rm -rf /", "$(whoami)"]);

        #[cfg(windows)]
        {
            let batch = LocalSpec {
                program: r"C:\tools\build.cmd".into(),
                args: vec!["--flag".into(), "a b".into()],
                ..spec.clone()
            };
            let (program, argv) = command_argv(&batch);
            assert_eq!(program, "cmd");
            assert_eq!(
                argv,
                vec!["/C", r"C:\tools\build.cmd", "--flag", "a b"]
            );
        }
    }

    #[test]
    fn batch_detection_matches_runtime_native() {
        assert!(is_batch_file("spark-submit.cmd"));
        assert!(is_batch_file("RUN.BAT"));
        assert!(!is_batch_file("python.exe"));
    }

    #[tokio::test]
    async fn streams_ndjson_events_in_order() {
        let (tx, mut rx) = mpsc::channel(64);
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let outcome = run(echo_spec("mesh-real"), tx, cancel_rx).await;
        assert_eq!(outcome.exit_code, 0, "{outcome:?}");

        let mut events = Vec::new();
        while let Some(event) = rx.recv().await {
            events.push(event);
        }

        assert!(matches!(events.first(), Some(LocalEvent::Started { .. })));
        assert!(matches!(events.last(), Some(LocalEvent::Exited { .. })));
        let stdout: String = events
            .iter()
            .filter_map(|e| match e {
                LocalEvent::Stdout(line) => Some(line.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(stdout.contains("mesh-real"), "{stdout:?}");
        assert!(outcome.stdout_bytes > 0);
    }

    #[tokio::test]
    async fn cancellation_kills_the_child() {
        let (tx, mut rx) = mpsc::channel(64);
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let handle = tokio::spawn(run(sleeper_spec(None), tx, cancel_rx));

        // Wait for the started event, then ask for cancellation.
        let mut saw_started = false;
        while let Some(event) = rx.recv().await {
            if matches!(event, LocalEvent::Started { .. }) {
                saw_started = true;
                break;
            }
        }
        assert!(saw_started);
        cancel_tx.send(true).unwrap();

        let outcome = tokio::time::timeout(Duration::from_secs(20), handle)
            .await
            .expect("run did not return after cancel")
            .unwrap();
        assert!(outcome.cancelled, "{outcome:?}");
        assert_eq!(outcome.exit_code, -1);

        let mut terminal = None;
        while let Some(event) = rx.recv().await {
            terminal = Some(event);
        }
        assert_eq!(terminal, Some(LocalEvent::Cancelled));
    }

    #[tokio::test]
    async fn timeout_reports_failed_with_the_duration() {
        let (tx, mut rx) = mpsc::channel(64);
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let outcome = tokio::time::timeout(
            Duration::from_secs(30),
            run(sleeper_spec(Some(300)), tx, cancel_rx),
        )
        .await
        .expect("timeout path hung");

        assert_eq!(outcome.exit_code, -1);
        assert!(!outcome.cancelled);
        assert!(outcome
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("timed out after 300 ms"));

        let mut terminal = None;
        while let Some(event) = rx.recv().await {
            terminal = Some(event);
        }
        match terminal {
            Some(LocalEvent::Failed { error }) => assert!(error.contains("timed out")),
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn missing_working_directory_fails_with_the_path() {
        let (tx, mut rx) = mpsc::channel(8);
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let missing = std::env::temp_dir().join(format!("mesh-missing-{}", uuid::Uuid::new_v4()));
        let spec = LocalSpec {
            program: "echo".into(),
            args: vec!["x".into()],
            cwd: missing.clone(),
            env: BTreeMap::new(),
            timeout_ms: None,
        };
        let outcome = run(spec, tx, cancel_rx).await;
        assert_eq!(outcome.exit_code, -1);
        assert!(outcome
            .error
            .as_deref()
            .unwrap_or_default()
            .contains(&missing.display().to_string()));

        let event = rx.recv().await.unwrap();
        assert!(matches!(event, LocalEvent::Failed { .. }));
    }

    #[tokio::test]
    async fn non_utf8_output_is_preserved_lossily() {
        // `cmd`'s builtin echo cannot carry a raw invalid byte, so the Windows
        // branch proves the delivery invariant; the Unix branch proves the
        // lossy decoding itself.
        #[cfg(windows)]
        let spec = LocalSpec {
            program: "cmd".into(),
            args: vec!["/C".into(), "echo".into(), "marker".into()],
            cwd: std::env::temp_dir(),
            env: BTreeMap::new(),
            timeout_ms: Some(15_000),
        };
        #[cfg(not(windows))]
        let spec = LocalSpec {
            program: "sh".into(),
            args: vec![
                "-c".into(),
                "printf '\\377marker\\n'".to_string(),
            ],
            cwd: std::env::temp_dir(),
            env: BTreeMap::new(),
            timeout_ms: Some(15_000),
        };

        let (tx, mut rx) = mpsc::channel(16);
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let outcome = run(spec, tx, cancel_rx).await;
        assert_eq!(outcome.exit_code, 0);

        let mut lines = Vec::new();
        while let Some(event) = rx.recv().await {
            if let LocalEvent::Stdout(line) = event {
                lines.push(line);
            }
        }
        assert!(!lines.is_empty());
        assert!(lines.join("\n").contains("marker"));
    }
}
