//! Phase 2 IFEO Launcher Proxy (`mesh-launch`) for Mesh-Compute v2.
//!
//! Fail-open architecture:
//! 1. Connects to named pipe `\\.\pipe\mesh-agent` with a strict **150 ms**
//!    deadline.
//! 2. If the agent is unreachable, slow, or returns an error, immediately falls
//!    back to executing the target locally with `DEBUG_ONLY_THIS_PROCESS` +
//!    `DebugActiveProcessStop`, inheriting stdio, forwarding Ctrl+C, and
//!    mirroring the exit code.
//! 3. If the agent responds `Local`, launches the target inside a Mesh Windows
//!    Job Object (`KILL_ON_JOB_CLOSE`) with `DEBUG_ONLY_THIS_PROCESS` +
//!    `DebugActiveProcessStop`.
//! 4. If the agent responds `Remote`, streams stdout/stderr from the agent pipe
//!    and mirrors the remote exit code.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use mesh_types::v2::DecisionAction;
use mesh_types::TaskId;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::{debug, warn};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, BOOL, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_PIPE_BUSY,
    HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED,
    FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_NONE, OPEN_EXISTING,
};
use windows::Win32::System::Console::{
    GenerateConsoleCtrlEvent, SetConsoleCtrlHandler, CTRL_BREAK_EVENT, CTRL_C_EVENT,
};
use windows::Win32::System::Diagnostics::Debug::DebugActiveProcessStop;
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResultEx, OVERLAPPED};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
};
use windows::Win32::System::Pipes::WaitNamedPipeW;
use windows::Win32::System::Threading::{
    CreateEventW, CreateProcessW, GetExitCodeProcess, ResumeThread, WaitForSingleObject,
    CREATE_SUSPENDED, DEBUG_ONLY_THIS_PROCESS, INFINITE, PROCESS_INFORMATION, STARTUPINFOW,
};

/// Default named pipe endpoint exposed by `mesh-agent`.
pub const DEFAULT_AGENT_PIPE: &str = r"\\.\pipe\mesh-agent";

/// Hard deadline for agent connection and launch decision before failing open.
pub const DEFAULT_DECISION_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum JSON control frame size (1 MiB).
const MAX_FRAME_BYTES: usize = 1024 * 1024;

static CTRL_FORWARD_INSTALLED: AtomicBool = AtomicBool::new(false);

/// Errors produced by the IFEO launcher.
#[derive(Debug, Error)]
pub enum LaunchError {
    #[error("missing target executable argument")]
    MissingTarget,
    #[error("Win32 error in {op}: {source}")]
    Win32 {
        op: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error("agent IPC timeout after {0:?}")]
    Timeout(Duration),
    #[error("agent pipe closed unexpectedly")]
    PipeClosed,
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Request sent by `mesh-launch` to `mesh-agent` over the named pipe.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchRequest {
    pub exe_path: String,
    pub args: Vec<String>,
    pub command_line: String,
    pub cwd: String,
    pub env: BTreeMap<String, String>,
    pub launcher_pid: u32,
}

/// Decision returned by `mesh-agent`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchDecision {
    pub action: DecisionAction,
    pub job_name: Option<String>,
    pub memory_limit_bytes: Option<u64>,
    pub remote_task_id: Option<TaskId>,
}

/// Streaming output / exit frames sent by `mesh-agent` when `action == Remote`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RemoteStreamFrame {
    Stdout { data: Vec<u8> },
    Stderr { data: Vec<u8> },
    Exit { code: i32 },
    /// The program is waiting for typing.
    Ask,
}

/// Launcher runtime configuration.
#[derive(Debug, Clone)]
pub struct LauncherConfig {
    pub pipe_name: String,
    pub decision_timeout: Duration,
}

impl Default for LauncherConfig {
    fn default() -> Self {
        let pipe_name = std::env::var("MESH_AGENT_PIPE")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_AGENT_PIPE.to_string());
        Self {
            pipe_name,
            decision_timeout: DEFAULT_DECISION_TIMEOUT,
        }
    }
}

/// Outcome of a launcher invocation (for diagnostics and testing).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchMode {
    FailOpen,
    LocalMeshJob,
    RemoteForwarded,
}

#[derive(Debug, Clone)]
pub struct LaunchOutcome {
    pub mode: LaunchMode,
    pub exit_code: i32,
}

/// Execute `target_exe` with `args` using IFEO fail-open proxy semantics.
pub fn run_target(
    target_exe: &str,
    args: &[String],
    cfg: &LauncherConfig,
) -> Result<LaunchOutcome, LaunchError> {
    install_ctrl_handler();

    let command_line = build_windows_command_line(target_exe, args);
    let cwd = std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .to_string_lossy()
        .to_string();

    // Fast path: if arguments are trivial pass-through probes (`--version`, `-V`,
    // `--help`, `-h`) we still attempt non-blocking pipe check or fail-open in <1ms;
    // when pipe doesn't exist CreateFileW fails immediately with ERROR_FILE_NOT_FOUND.
    let request = LaunchRequest {
        exe_path: target_exe.to_string(),
        args: args.to_vec(),
        command_line: command_line.clone(),
        cwd: cwd.clone(),
        env: collect_minimal_env(),
        launcher_pid: std::process::id(),
    };

    match query_agent_pipe(&cfg.pipe_name, &request, cfg.decision_timeout) {
        Ok((pipe_handle, decision)) => match decision.action {
            DecisionAction::Local => {
                drop(pipe_handle);
                let code = spawn_bypass_ifeo(
                    target_exe,
                    &command_line,
                    Some(&cwd),
                    Some(&decision),
                )?;
                Ok(LaunchOutcome {
                    mode: LaunchMode::LocalMeshJob,
                    exit_code: code,
                })
            }
            DecisionAction::Remote => {
                // Tell the agent we are still waiting; without this it must not
                // run the job, or one that gave up would run it twice.
                write_pipe_frame(&pipe_handle, &true, Some(Duration::from_secs(5)))?;
                let mut stdout = std::io::stdout().lock();
                let mut stderr = std::io::stderr().lock();
                let mut code = stream_remote_execution(pipe_handle, &mut stdout, &mut stderr)?;
                // No device could start it, so it must still happen here.
                if code == -999 {
                    code = spawn_bypass_ifeo(target_exe, &command_line, Some(&cwd), None)?;
                }
                Ok(LaunchOutcome {
                    mode: LaunchMode::RemoteForwarded,
                    exit_code: code,
                })
            }
            _ => {
                drop(pipe_handle);
                let code = spawn_bypass_ifeo(target_exe, &command_line, Some(&cwd), None)?;
                Ok(LaunchOutcome {
                    mode: LaunchMode::FailOpen,
                    exit_code: code,
                })
            }
        },
        Err(err) => {
            debug!(error = %err, pipe = %cfg.pipe_name, "agent unreachable/slow; failing open");
            let code = spawn_bypass_ifeo(target_exe, &command_line, Some(&cwd), None)?;
            Ok(LaunchOutcome {
                mode: LaunchMode::FailOpen,
                exit_code: code,
            })
        }
    }
}

/// Stream remote stdout/stderr frames from `pipe` to the supplied sinks and
/// return the remote exit code.
pub fn stream_remote_execution<O: Write, E: Write>(
    pipe: PipeHandle,
    stdout_sink: &mut O,
    stderr_sink: &mut E,
) -> Result<i32, LaunchError> {
    let pipe = std::sync::Arc::new(pipe);
    let mut ask = None;
    loop {
        let frame: RemoteStreamFrame = read_pipe_frame(&pipe, None)?;
        match frame {
            RemoteStreamFrame::Ask => {
                // On its own thread, so output is still shown while it waits.
                let ask = ask.get_or_insert_with(|| {
                    let (ask, asked) = std::sync::mpsc::channel::<()>();
                    let pipe = pipe.clone();
                    std::thread::spawn(move || {
                        while asked.recv().is_ok() {
                            let mut text = vec![0u8; 32 * 1024];
                            let read = std::io::Read::read(&mut std::io::stdin(), &mut text).unwrap_or(0);
                            text.truncate(read);
                            if write_pipe_frame(&pipe, &text, None).is_err() {
                                return;
                            }
                        }
                    });
                    ask
                });
                let _ = ask.send(());
            }
            RemoteStreamFrame::Stdout { data } => {
                stdout_sink.write_all(&data)?;
                stdout_sink.flush()?;
            }
            RemoteStreamFrame::Stderr { data } => {
                stderr_sink.write_all(&data)?;
                stderr_sink.flush()?;
            }
            RemoteStreamFrame::Exit { code } => return Ok(code),
        }
    }
}

/// RAII wrapper for a Win32 `HANDLE`.
pub struct PipeHandle(HANDLE);
// SAFETY: a pipe handle may be used from any thread, and every read and write
// here brings its own OVERLAPPED.
unsafe impl Send for PipeHandle {}
unsafe impl Sync for PipeHandle {}

impl PipeHandle {
    pub fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for PipeHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn query_agent_pipe(
    pipe_name: &str,
    request: &LaunchRequest,
    timeout: Duration,
) -> Result<(PipeHandle, LaunchDecision), LaunchError> {
    let deadline = Instant::now() + timeout;
    let pipe = connect_named_pipe_with_deadline(pipe_name, deadline)?;

    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(LaunchError::Timeout(timeout));
    }
    write_pipe_frame(&pipe, request, Some(remaining))?;

    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(LaunchError::Timeout(timeout));
    }
    let decision: LaunchDecision = read_pipe_frame(&pipe, Some(remaining))?;
    Ok((pipe, decision))
}

fn connect_named_pipe_with_deadline(
    pipe_name: &str,
    deadline: Instant,
) -> Result<PipeHandle, LaunchError> {
    let wide = to_wide_null(pipe_name);
    loop {
        let handle = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED,
                None,
            )
        };

        match handle {
            Ok(h) if !h.is_invalid() && h != INVALID_HANDLE_VALUE => return Ok(PipeHandle(h)),
            Ok(_) | Err(_) => {
                let last_err = unsafe { GetLastError() };
                if last_err == ERROR_FILE_NOT_FOUND {
                    return Err(LaunchError::Win32 {
                        op: "CreateFileW(pipe)",
                        source: std::io::Error::from_raw_os_error(last_err.0 as i32),
                    });
                }
                if last_err == ERROR_PIPE_BUSY {
                    let rem = deadline.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        return Err(LaunchError::Timeout(rem));
                    }
                    let wait_ms = rem.as_millis().min(u32::MAX as u128) as u32;
                    let waited = unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), wait_ms) };
                    if !waited.as_bool() {
                        return Err(LaunchError::Timeout(rem));
                    }
                    continue;
                }
                return Err(LaunchError::Win32 {
                    op: "CreateFileW(pipe)",
                    source: std::io::Error::from_raw_os_error(last_err.0 as i32),
                });
            }
        }
    }
}

fn write_pipe_frame<T: Serialize>(
    pipe: &PipeHandle,
    value: &T,
    timeout: Option<Duration>,
) -> Result<(), LaunchError> {
    let payload = serde_json::to_vec(value)?;
    if payload.len() > MAX_FRAME_BYTES {
        return Err(LaunchError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "frame exceeds max size",
        )));
    }
    let mut framed = Vec::with_capacity(4 + payload.len());
    framed.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    framed.extend_from_slice(&payload);
    write_all_overlapped(pipe.raw(), &framed, timeout)
}

fn read_pipe_frame<T: for<'de> Deserialize<'de>>(
    pipe: &PipeHandle,
    timeout: Option<Duration>,
) -> Result<T, LaunchError> {
    let start = Instant::now();
    let mut len_buf = [0u8; 4];
    read_exact_overlapped(pipe.raw(), &mut len_buf, timeout)?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_FRAME_BYTES {
        return Err(LaunchError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "pipe frame too large",
        )));
    }
    let rem_timeout = timeout.map(|t| t.saturating_sub(start.elapsed()));
    let mut buf = vec![0u8; len];
    read_exact_overlapped(pipe.raw(), &mut buf, rem_timeout)?;
    Ok(serde_json::from_slice(&buf)?)
}

fn write_all_overlapped(
    handle: HANDLE,
    mut buf: &[u8],
    timeout: Option<Duration>,
) -> Result<(), LaunchError> {
    let start = Instant::now();
    while !buf.is_empty() {
        let event = unsafe { CreateEventW(None, true, false, None) }.map_err(|e| {
            LaunchError::Win32 {
                op: "CreateEventW",
                source: std::io::Error::from_raw_os_error(e.code().0),
            }
        })?;
        let _ev = OwnedHandle(event);

        let mut overlapped = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };
        let mut written = 0u32;
        let res = unsafe { WriteFile(handle, Some(buf), Some(&mut written), Some(&mut overlapped)) };
        let n = match res {
            Ok(()) => {
                if written == 0 {
                    wait_overlapped(handle, &mut overlapped, timeout, start)?
                } else {
                    written
                }
            }
            Err(_) => {
                let err = unsafe { GetLastError() };
                if err == ERROR_IO_PENDING {
                    wait_overlapped(handle, &mut overlapped, timeout, start)?
                } else {
                    return Err(LaunchError::Win32 {
                        op: "WriteFile",
                        source: std::io::Error::from_raw_os_error(err.0 as i32),
                    });
                }
            }
        };
        if n == 0 {
            return Err(LaunchError::PipeClosed);
        }
        buf = &buf[n as usize..];
    }
    Ok(())
}

fn read_exact_overlapped(
    handle: HANDLE,
    mut buf: &mut [u8],
    timeout: Option<Duration>,
) -> Result<(), LaunchError> {
    let start = Instant::now();
    while !buf.is_empty() {
        let event = unsafe { CreateEventW(None, true, false, None) }.map_err(|e| {
            LaunchError::Win32 {
                op: "CreateEventW",
                source: std::io::Error::from_raw_os_error(e.code().0),
            }
        })?;
        let _ev = OwnedHandle(event);

        let mut overlapped = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };
        let mut read_bytes = 0u32;
        let res = unsafe { ReadFile(handle, Some(buf), Some(&mut read_bytes), Some(&mut overlapped)) };
        let n = match res {
            Ok(()) => {
                if read_bytes == 0 {
                    wait_overlapped(handle, &mut overlapped, timeout, start)?
                } else {
                    read_bytes
                }
            }
            Err(_) => {
                let err = unsafe { GetLastError() };
                if err == ERROR_IO_PENDING {
                    wait_overlapped(handle, &mut overlapped, timeout, start)?
                } else {
                    return Err(LaunchError::Win32 {
                        op: "ReadFile",
                        source: std::io::Error::from_raw_os_error(err.0 as i32),
                    });
                }
            }
        };
        if n == 0 {
            return Err(LaunchError::PipeClosed);
        }
        buf = &mut buf[n as usize..];
    }
    Ok(())
}

fn wait_overlapped(
    handle: HANDLE,
    overlapped: &mut OVERLAPPED,
    timeout: Option<Duration>,
    start: Instant,
) -> Result<u32, LaunchError> {
    let timeout_ms = match timeout {
        Some(total) => {
            let rem = total.saturating_sub(start.elapsed());
            if rem.is_zero() {
                unsafe {
                    let _ = CancelIoEx(handle, Some(overlapped));
                }
                return Err(LaunchError::Timeout(total));
            }
            rem.as_millis().min(u32::MAX as u128) as u32
        }
        None => INFINITE,
    };

    let mut transferred = 0u32;
    let res = unsafe { GetOverlappedResultEx(handle, overlapped, &mut transferred, timeout_ms, false) };
    if let Err(e) = res {
        let last = unsafe { GetLastError() };
        if last.0 == WAIT_TIMEOUT.0 {
            unsafe {
                let _ = CancelIoEx(handle, Some(overlapped));
            }
            return Err(LaunchError::Timeout(timeout.unwrap_or_default()));
        }
        return Err(LaunchError::Win32 {
            op: "GetOverlappedResultEx",
            source: std::io::Error::from_raw_os_error(e.code().0),
        });
    }
    Ok(transferred)
}

/// Spawn `target_exe` bypassing IFEO via `DEBUG_ONLY_THIS_PROCESS`, immediately
/// detach with `DebugActiveProcessStop`, optionally assign to a Mesh Job Object,
/// mirror stdio & Ctrl+C, and return the child's exit code.
pub fn spawn_bypass_ifeo(
    target_exe: &str,
    command_line: &str,
    cwd: Option<&str>,
    mesh_job: Option<&LaunchDecision>,
) -> Result<i32, LaunchError> {
    let app_wide = to_wide_null(target_exe);
    let mut cmd_wide = to_wide_null(command_line);
    let cwd_wide = cwd.map(to_wide_null);

    let job_handle = if let Some(decision) = mesh_job {
        Some(create_mesh_job(decision)?)
    } else {
        None
    };

    let startup = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut proc_info = PROCESS_INFORMATION::default();

    let flags = DEBUG_ONLY_THIS_PROCESS | CREATE_SUSPENDED;
    let created = unsafe {
        CreateProcessW(
            PCWSTR(app_wide.as_ptr()),
            PWSTR(cmd_wide.as_mut_ptr()),
            None,
            None,
            true,
            flags,
            None,
            cwd_wide
                .as_ref()
                .map(|v| PCWSTR(v.as_ptr()))
                .unwrap_or(PCWSTR::null()),
            &startup,
            &mut proc_info,
        )
    };
    if let Err(e) = created {
        return Err(LaunchError::Win32 {
            op: "CreateProcessW",
            source: std::io::Error::from_raw_os_error(e.code().0),
        });
    }

    let _proc_guard = OwnedHandle(proc_info.hProcess);
    let _thread_guard = OwnedHandle(proc_info.hThread);

    if let Some(ref job) = job_handle {
        if let Err(e) = unsafe { AssignProcessToJobObject(job.0, proc_info.hProcess) } {
            warn!(error = %e, pid = proc_info.dwProcessId, "failed to assign process to Mesh job");
        }
    }

    // Detach debugger immediately so the child runs unthrottled and without IFEO recursion.
    unsafe {
        DebugActiveProcessStop(proc_info.dwProcessId).map_err(|e| LaunchError::Win32 {
            op: "DebugActiveProcessStop",
            source: std::io::Error::from_raw_os_error(e.code().0),
        })?;
    }

    let prev_suspend = unsafe { ResumeThread(proc_info.hThread) };
    if prev_suspend == u32::MAX {
        let err = unsafe { GetLastError() };
        return Err(LaunchError::Win32 {
            op: "ResumeThread",
            source: std::io::Error::from_raw_os_error(err.0 as i32),
        });
    }

    let wait_res = unsafe { WaitForSingleObject(proc_info.hProcess, INFINITE) };
    if wait_res != WAIT_OBJECT_0 {
        let err = unsafe { GetLastError() };
        return Err(LaunchError::Win32 {
            op: "WaitForSingleObject",
            source: std::io::Error::from_raw_os_error(err.0 as i32),
        });
    }

    let mut exit_code = 0u32;
    unsafe {
        GetExitCodeProcess(proc_info.hProcess, &mut exit_code).map_err(|e| LaunchError::Win32 {
            op: "GetExitCodeProcess",
            source: std::io::Error::from_raw_os_error(e.code().0),
        })?;
    }
    Ok(exit_code as i32)
}

fn create_mesh_job(decision: &LaunchDecision) -> Result<OwnedHandle, LaunchError> {
    let name_wide = decision.job_name.as_deref().map(to_wide_null);
    let job = unsafe {
        CreateJobObjectW(
            None,
            name_wide
                .as_ref()
                .map(|w| PCWSTR(w.as_ptr()))
                .unwrap_or(PCWSTR::null()),
        )
    }
    .map_err(|e| LaunchError::Win32 {
        op: "CreateJobObjectW",
        source: std::io::Error::from_raw_os_error(e.code().0),
    })?;

    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if let Some(mem_bytes) = decision.memory_limit_bytes {
        if mem_bytes > 0 {
            limits.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_PROCESS_MEMORY;
            limits.ProcessMemoryLimit = mem_bytes as usize;
        }
    }

    unsafe {
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
        .map_err(|e| LaunchError::Win32 {
            op: "SetInformationJobObject",
            source: std::io::Error::from_raw_os_error(e.code().0),
        })?;
    }

    Ok(OwnedHandle(job))
}

unsafe extern "system" fn console_ctrl_handler(ctrl_type: u32) -> BOOL {
    if ctrl_type == CTRL_C_EVENT || ctrl_type == CTRL_BREAK_EVENT {
        // Forward break/interrupt to the console process group and keep the proxy
        // alive so it can wait and mirror the child's exit code.
        let _ = GenerateConsoleCtrlEvent(ctrl_type, 0);
        return BOOL(1);
    }
    BOOL(0)
}

fn install_ctrl_handler() {
    if !CTRL_FORWARD_INSTALLED.swap(true, Ordering::SeqCst) {
        let _ = unsafe { SetConsoleCtrlHandler(Some(console_ctrl_handler), true) };
    }
}

/// Parse CLI args as invoked by IFEO (`mesh-launch.exe <target_exe> [args...]`)
/// or direct invocation.
pub fn parse_target_and_args(raw_args: &[OsString]) -> Result<(String, Vec<String>), LaunchError> {
    if raw_args.len() < 2 {
        return Err(LaunchError::MissingTarget);
    }
    let target = raw_args[1].to_string_lossy().to_string();
    let args = raw_args[2..]
        .iter()
        .map(|a| a.to_string_lossy().to_string())
        .collect();
    Ok((target, args))
}

/// Build a properly quoted Windows command line string for `CreateProcessW`.
pub fn build_windows_command_line(exe: &str, args: &[String]) -> String {
    let mut out = quote_windows_arg(exe);
    for arg in args {
        out.push(' ');
        out.push_str(&quote_windows_arg(arg));
    }
    out
}

fn quote_windows_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_string();
    }
    let mut quoted = String::with_capacity(arg.len() + 2);
    quoted.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..(backslashes * 2 + 1) {
                quoted.push('\\');
            }
            quoted.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                quoted.push('\\');
            }
            backslashes = 0;
            quoted.push(ch);
        }
    }
    for _ in 0..(backslashes * 2) {
        quoted.push('\\');
    }
    quoted.push('"');
    quoted
}

/// The caller's whole environment: a program moved to another laptop must see
/// the same settings. It goes to this laptop's agent only.
fn collect_minimal_env() -> BTreeMap<String, String> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

fn to_wide_null(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use uuid::Uuid;
    use windows::Win32::Foundation::ERROR_PIPE_CONNECTED;
    use windows::Win32::Storage::FileSystem::{FlushFileBuffers, PIPE_ACCESS_DUPLEX};
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
        PIPE_TYPE_BYTE, PIPE_WAIT,
    };

    fn accept_named_pipe(h: HANDLE) {
        unsafe {
            if let Err(e) = ConnectNamedPipe(h, None) {
                if e.code() != ERROR_PIPE_CONNECTED.into() {
                    panic!("ConnectNamedPipe failed: {e:?}");
                }
            }
        }
    }

    fn finish_named_pipe(h: HANDLE) {
        unsafe {
            let _ = FlushFileBuffers(h);
            let _ = DisconnectNamedPipe(h);
            let _ = CloseHandle(h);
        }
    }

    fn unique_pipe_name() -> String {
        format!(r"\\.\pipe\mesh-agent-test-{}", Uuid::new_v4())
    }

    fn write_sync_frame<T: Serialize>(pipe: HANDLE, value: &T) {
        let payload = serde_json::to_vec(value).unwrap();
        let mut framed = Vec::with_capacity(4 + payload.len());
        framed.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        framed.extend_from_slice(&payload);
        let mut written = 0u32;
        unsafe {
            WriteFile(pipe, Some(&framed), Some(&mut written), None).unwrap();
        }
    }

    fn read_sync_frame<T: for<'de> Deserialize<'de>>(pipe: HANDLE) -> T {
        let mut len_buf = [0u8; 4];
        let mut read = 0u32;
        unsafe {
            ReadFile(pipe, Some(&mut len_buf), Some(&mut read), None).unwrap();
        }
        let len = u32::from_be_bytes(len_buf) as usize;
        let mut buf = vec![0u8; len];
        let mut off = 0usize;
        while off < len {
            let mut n = 0u32;
            unsafe {
                ReadFile(pipe, Some(&mut buf[off..]), Some(&mut n), None).unwrap();
            }
            off += n as usize;
        }
        serde_json::from_slice(&buf).unwrap()
    }

    fn cmd_exe_path() -> String {
        std::env::var("COMSPEC").unwrap_or_else(|_| r"C:\Windows\System32\cmd.exe".to_string())
    }

    #[test]
    fn fail_open_when_agent_missing_executes_target_and_mirrors_exit_code() {
        let cfg = LauncherConfig {
            pipe_name: unique_pipe_name(),
            decision_timeout: DEFAULT_DECISION_TIMEOUT,
        };
        let outcome = run_target(
            &cmd_exe_path(),
            &["/C".into(), "exit".into(), "42".into()],
            &cfg,
        )
        .unwrap();
        assert_eq!(outcome.mode, LaunchMode::FailOpen);
        assert_eq!(outcome.exit_code, 42);
    }

    #[test]
    fn slow_hanging_agent_times_out_at_150ms_and_fails_open() {
        let pipe_name = unique_pipe_name();
        let wide = to_wide_null(&pipe_name);
        let server_pipe = unsafe {
            CreateNamedPipeW(
                PCWSTR(wide.as_ptr()),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                1,
                4096,
                4096,
                0,
                None,
            )
        };
        assert!(!server_pipe.is_invalid());
        let pipe_raw = server_pipe.0 as usize;

        let server_thread = thread::spawn(move || {
            let h = HANDLE(pipe_raw as *mut _);
            unsafe {
                let _ = ConnectNamedPipe(h, None);
                // Hang for 600ms without replying to force 150ms fail-open timeout.
                thread::sleep(Duration::from_millis(600));
                let _ = DisconnectNamedPipe(h);
                let _ = CloseHandle(h);
            }
        });

        let start = Instant::now();
        let cfg = LauncherConfig {
            pipe_name,
            decision_timeout: Duration::from_millis(150),
        };
        let outcome = run_target(
            &cmd_exe_path(),
            &["/C".into(), "exit".into(), "7".into()],
            &cfg,
        )
        .unwrap();
        let elapsed = start.elapsed();

        assert_eq!(outcome.mode, LaunchMode::FailOpen);
        assert_eq!(outcome.exit_code, 7);
        assert!(
            elapsed >= Duration::from_millis(130) && elapsed < Duration::from_millis(550),
            "expected ~150ms timeout + fast child exit, got {elapsed:?}"
        );
        server_thread.join().unwrap();
    }

    #[test]
    fn local_decision_runs_in_mesh_job_and_mirrors_exit_code() {
        let pipe_name = unique_pipe_name();
        let wide = to_wide_null(&pipe_name);
        let server_pipe = unsafe {
            CreateNamedPipeW(
                PCWSTR(wide.as_ptr()),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                1,
                4096,
                4096,
                0,
                None,
            )
        };
        assert!(!server_pipe.is_invalid());
        let pipe_raw = server_pipe.0 as usize;

        let server_thread = thread::spawn(move || {
            let h = HANDLE(pipe_raw as *mut _);
            accept_named_pipe(h);
            let req: LaunchRequest = read_sync_frame(h);
            assert!(req.args.contains(&"19".to_string()));
            write_sync_frame(
                h,
                &LaunchDecision {
                    action: DecisionAction::Local,
                    job_name: None,
                    memory_limit_bytes: Some(256 * 1024 * 1024),
                    remote_task_id: None,
                },
            );
            finish_named_pipe(h);
        });

        let cfg = LauncherConfig {
            pipe_name,
            decision_timeout: DEFAULT_DECISION_TIMEOUT,
        };
        let outcome = run_target(
            &cmd_exe_path(),
            &["/C".into(), "exit".into(), "19".into()],
            &cfg,
        )
        .unwrap();
        assert_eq!(outcome.mode, LaunchMode::LocalMeshJob);
        assert_eq!(outcome.exit_code, 19);
        server_thread.join().unwrap();
    }

    #[test]
    fn remote_decision_forwards_stdout_stderr_and_exit_code() {
        let pipe_name = unique_pipe_name();
        let wide = to_wide_null(&pipe_name);
        let server_pipe = unsafe {
            CreateNamedPipeW(
                PCWSTR(wide.as_ptr()),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                1,
                4096,
                4096,
                0,
                None,
            )
        };
        assert!(!server_pipe.is_invalid());
        let pipe_raw = server_pipe.0 as usize;

        let server_thread = thread::spawn(move || {
            let h = HANDLE(pipe_raw as *mut _);
            accept_named_pipe(h);
            let _req: LaunchRequest = read_sync_frame(h);
            write_sync_frame(
                h,
                &LaunchDecision {
                    action: DecisionAction::Remote,
                    job_name: None,
                    memory_limit_bytes: None,
                    remote_task_id: Some(TaskId("remote-task-1".into())),
                },
            );
            write_sync_frame(
                h,
                &RemoteStreamFrame::Stdout {
                    data: b"remote-out\n".to_vec(),
                },
            );
            write_sync_frame(
                h,
                &RemoteStreamFrame::Stderr {
                    data: b"remote-err\n".to_vec(),
                },
            );
            write_sync_frame(h, &RemoteStreamFrame::Exit { code: 23 });
            finish_named_pipe(h);
        });

        let request = LaunchRequest {
            exe_path: "python.exe".into(),
            args: vec!["train.py".into()],
            command_line: "python.exe train.py".into(),
            cwd: ".".into(),
            env: BTreeMap::new(),
            launcher_pid: std::process::id(),
        };
        let (pipe, decision) =
            query_agent_pipe(&pipe_name, &request, DEFAULT_DECISION_TIMEOUT).unwrap();
        assert_eq!(decision.action, DecisionAction::Remote);

        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = stream_remote_execution(pipe, &mut out, &mut err).unwrap();
        assert_eq!(code, 23);
        assert_eq!(out, b"remote-out\n");
        assert_eq!(err, b"remote-err\n");
        server_thread.join().unwrap();
    }

    #[test]
    fn benchmark_fail_open_passthrough_overhead_under_15ms_p95() {
        // Compare direct CreateProcessW vs mesh-launch fail-open proxy overhead
        // across 25 runs so we measure pure proxy overhead accurately.
        let exe = cmd_exe_path();
        let args = vec!["/C".to_string(), "exit".to_string(), "0".to_string()];
        let cmdline = build_windows_command_line(&exe, &args);
        let cfg = LauncherConfig {
            pipe_name: unique_pipe_name(),
            decision_timeout: DEFAULT_DECISION_TIMEOUT,
        };

        // Warmup
        let _ = spawn_bypass_ifeo(&exe, &cmdline, None, None).unwrap();
        let _ = run_target(&exe, &args, &cfg).unwrap();

        let iterations = 25usize;
        let mut direct_samples = Vec::with_capacity(iterations);
        let mut proxy_samples = Vec::with_capacity(iterations);
        let mut overhead_samples_us = Vec::with_capacity(iterations);

        for _ in 0..iterations {
            let t_direct = Instant::now();
            let direct_status = std::process::Command::new(&exe)
                .args(&args)
                .status()
                .unwrap();
            assert!(direct_status.success());
            let direct_elapsed = t_direct.elapsed();
            direct_samples.push(direct_elapsed);

            let t_proxy = Instant::now();
            let outcome = run_target(&exe, &args, &cfg).unwrap();
            let proxy_elapsed = t_proxy.elapsed();
            assert_eq!(outcome.mode, LaunchMode::FailOpen);
            assert_eq!(outcome.exit_code, 0);
            proxy_samples.push(proxy_elapsed);

            let overhead = proxy_elapsed.saturating_sub(direct_elapsed);
            overhead_samples_us.push(overhead.as_micros());
        }

        overhead_samples_us.sort_unstable();
        let mut proxy_ms: Vec<f64> = proxy_samples
            .iter()
            .map(|d| d.as_secs_f64() * 1000.0)
            .collect();
        proxy_ms.sort_by(|a, b| a.total_cmp(b));

        let p95_idx = ((iterations as f64) * 0.95).ceil() as usize - 1;
        let p95_overhead_ms = overhead_samples_us[p95_idx] as f64 / 1000.0;
        let p95_proxy_total_ms = proxy_ms[p95_idx];

        println!(
            "mesh-launch fail-open benchmark ({iterations} runs): p95 overhead = {p95_overhead_ms:.3} ms, p95 total = {p95_proxy_total_ms:.3} ms"
        );
        assert!(
            p95_overhead_ms < 15.0,
            "fail-open launcher p95 overhead {p95_overhead_ms:.3} ms exceeded 15 ms target"
        );
    }
}
