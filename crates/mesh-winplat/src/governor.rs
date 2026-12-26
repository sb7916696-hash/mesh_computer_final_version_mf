//! Windows Job Objects, Freeze/Thaw with dead-man timer, and Relief Ladder (§6.5, §6.6).

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use thiserror::Error;
use tracing::{debug, trace, warn};
use windows::core::{PCSTR, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, HANDLE, INVALID_HANDLE_VALUE, WAIT_TIMEOUT,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, Thread32First, Thread32Next,
    PROCESSENTRY32W, TH32CS_SNAPPROCESS, TH32CS_SNAPTHREAD, THREADENTRY32,
};
use windows::Win32::System::IO::{
    CreateIoCompletionPort, GetQueuedCompletionStatus, OVERLAPPED,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, QueryInformationJobObject,
    SetInformationJobObject, JOBOBJECT_ASSOCIATE_COMPLETION_PORT,
    JOBOBJECT_BASIC_PROCESS_ID_LIST, JOBOBJECT_CPU_RATE_CONTROL_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOBOBJECT_NOTIFICATION_LIMIT_INFORMATION,
    JOB_OBJECT_CPU_RATE_CONTROL_ENABLE, JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
    JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_JOB_MEMORY,
    JOB_OBJECT_LIMIT_JOB_READ_BYTES, JOB_OBJECT_LIMIT_JOB_TIME,
    JOB_OBJECT_LIMIT_JOB_WRITE_BYTES, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK, JobObjectAssociateCompletionPortInformation,
    JobObjectBasicProcessIdList, JobObjectCpuRateControlInformation,
    JobObjectExtendedLimitInformation, JobObjectNotificationLimitInformation,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::LibraryLoader::GetProcAddress;
use windows::Win32::System::ProcessStatus::EmptyWorkingSet;
use windows::Win32::System::Threading::{
    OpenProcess, OpenThread, ProcessPowerThrottling, ResumeThread, SetPriorityClass,
    SetProcessInformation, SuspendThread, BELOW_NORMAL_PRIORITY_CLASS, IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION, PROCESS_SET_QUOTA,
    PROCESS_SUSPEND_RESUME, PROCESS_TERMINATE, THREAD_SUSPEND_RESUME,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, TerminateProcess, WaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE,
};

use crate::to_wide_null;

/// A process suspended with no dead-man timer, while its work runs elsewhere.
///
/// The caller must end or release it, and must release it if whoever asked for
/// the hold goes away.
pub struct HeldProcess {
    pid: u32,
    handle: isize,
    /// What it had already started, suspended with it: a compiler's inner
    /// stage left running would do the work, and write the files, twice.
    started: Vec<HeldProcess>,
}

/// Every process with its parent, leaving out the terminal's own.
fn parents() -> Vec<(u32, u32)> {
    let mut found = Vec::new();
    // SAFETY: the entry's size is set as the call requires, and the snapshot
    // is closed once.
    unsafe {
        let Ok(all) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return found;
        };
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(all, &mut entry).is_ok();
        while more {
            let end = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(0);
            let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
            if !name.eq_ignore_ascii_case("conhost.exe") {
                found.push((entry.th32ProcessID, entry.th32ParentProcessID));
            }
            more = Process32NextW(all, &mut entry).is_ok();
        }
        let _ = CloseHandle(all);
    }
    found
}

/// Suspend `pid` and what it started, until [`HeldProcess::release`] or
/// [`HeldProcess::end`].
pub fn hold_process(pid: u32) -> Result<HeldProcess, GovernorError> {
    let mut held = hold_one(pid)?;
    // Suspended first, it can start nothing more; its children still could
    // before their turn, so look again until there are no new ones.
    let mut family = vec![(pid, held.born())];
    for _ in 0..8 {
        let mut found = false;
        for (child, parent) in parents() {
            let Some(after) = family.iter().find(|(p, _)| *p == parent).map(|(_, born)| *born) else {
                continue;
            };
            if family.iter().any(|(p, _)| *p == child) {
                continue;
            }
            let Ok(one) = hold_one(child) else {
                continue;
            };
            // A number can be used again, so an older process is not its child.
            let born = one.born();
            if born < after {
                one.release();
                continue;
            }
            family.push((child, born));
            held.started.push(one);
            found = true;
        }
        if !found {
            break;
        }
    }
    Ok(held)
}

fn hold_one(pid: u32) -> Result<HeldProcess, GovernorError> {
    let rights = PROCESS_TERMINATE | PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION;
    // SAFETY: plain call; the handle is closed below or when the value drops.
    let handle = unsafe { OpenProcess(rights, false, pid) }
        .map_err(|e| GovernorError::ProcessControl {
            op: "OpenProcess",
            pid,
            msg: format!("{e}"),
        })?;
    let held = HeldProcess {
        pid,
        handle: handle.0 as isize,
        started: Vec::new(),
    };
    if !try_nt_suspend_process(pid, true) {
        return Err(GovernorError::ProcessControl {
            op: "NtSuspendProcess",
            pid,
            msg: "refused".to_string(),
        });
    }
    Ok(held)
}

impl HeldProcess {
    fn raw(&self) -> HANDLE {
        HANDLE(self.handle as *mut c_void)
    }

    /// When it was started, in Windows' own units.
    fn born(&self) -> u64 {
        let mut times = [windows::Win32::Foundation::FILETIME::default(); 4];
        let [born, ended, kernel, user] = &mut times;
        // SAFETY: the handle carries PROCESS_QUERY_LIMITED_INFORMATION.
        let _ = unsafe { GetProcessTimes(self.raw(), born, ended, kernel, user) };
        u64::from(born.dwHighDateTime) << 32 | u64::from(born.dwLowDateTime)
    }

    /// Let the program run on this machine.
    pub fn release(&self) {
        for child in &self.started {
            child.release();
        }
        let _ = try_nt_suspend_process(self.pid, false);
    }

    /// End the program with the exit code its work produced elsewhere.
    pub fn end(&self, code: u32) {
        for child in &self.started {
            child.end(code);
        }
        // SAFETY: the handle carries PROCESS_TERMINATE and lives as long as `self`.
        let _ = unsafe { TerminateProcess(self.raw(), code) };
    }

    /// Block until the program is gone.
    pub fn wait(&self) {
        // SAFETY: the handle carries PROCESS_SYNCHRONIZE and lives as long as `self`.
        let _ = unsafe { WaitForSingleObject(self.raw(), INFINITE) };
    }
}

impl Drop for HeldProcess {
    fn drop(&mut self) {
        // SAFETY: the handle is owned by this value and closed once.
        let _ = unsafe { CloseHandle(self.raw()) };
    }
}

/// Maximum allowed freeze duration before automatic dead-man thaw (2 seconds per §6.6).
pub const DEADMAN_MAX: Duration = Duration::from_secs(2);

/// Freeze operation latency budget for foreground-sensitive safety (50 ms per §6.6).
pub const FREEZE_BUDGET: Duration = Duration::from_millis(50);

#[allow(dead_code)]
const JOB_OBJECT_MSG_END_OF_JOB_TIME: u32 = 1;
#[allow(dead_code)]
const JOB_OBJECT_MSG_END_OF_PROCESS_TIME: u32 = 2;
#[allow(dead_code)]
const JOB_OBJECT_MSG_ACTIVE_PROCESS_LIMIT: u32 = 3;
const JOB_OBJECT_MSG_ACTIVE_PROCESS_ZERO: u32 = 4;
const JOB_OBJECT_MSG_NEW_PROCESS: u32 = 6;
const JOB_OBJECT_MSG_EXIT_PROCESS: u32 = 7;
const JOB_OBJECT_MSG_ABNORMAL_EXIT_PROCESS: u32 = 8;
#[allow(dead_code)]
const JOB_OBJECT_MSG_PROCESS_MEMORY_LIMIT: u32 = 9;
const JOB_OBJECT_MSG_JOB_MEMORY_LIMIT: u32 = 10;
const JOB_OBJECT_MSG_NOTIFICATION_LIMIT: u32 = 11;

/// Undocumented Windows 8+ JobObjectFreezeInformation class.
const JOB_OBJECT_FREEZE_INFORMATION_CLASS: u32 = 18;

#[repr(C)]
struct JobObjectFreezeInformation {
    flags: u32,
    freeze: u8,
    swap: u8,
    reserved: [u8; 2],
    high_edge_filter: u32,
}

#[derive(Debug, Error)]
pub enum GovernorError {
    #[error("CreateJobObjectW failed: {0}")]
    CreateJob(String),
    #[error("SetInformationJobObject failed: {0}")]
    SetJobInfo(String),
    #[error("AssignProcessToJobObject failed: {0}")]
    AssignJob(String),
    #[error("IOCP operation failed: {0}")]
    Iocp(String),
    #[error("process control operation `{op}` failed for pid {pid}: {msg}")]
    ProcessControl {
        op: &'static str,
        pid: u32,
        msg: String,
    },
}

/// Whether a Job Object is a non-destructive local monitor or an enforced worker sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    LocalWatch,
    RemoteSandbox,
}

/// Limits applied to a [`MeshJob`].
#[derive(Debug, Clone, Default)]
pub struct JobLimits {
    pub memory_bytes: Option<u64>,
    pub io_read_bytes: Option<u64>,
    pub io_write_bytes: Option<u64>,
    pub user_time_100ns: Option<i64>,
    pub active_processes: Option<u32>,
    pub cpu_rate_percent: Option<u32>,
    pub kill_on_close: bool,
    pub allow_silent_breakaway: bool,
}

/// Outcome of assigning an external or Mesh-owned process to a [`MeshJob`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignOutcome {
    Assigned { already_in_parent_job: bool },
    MonitorFallback,
}

/// Owned Windows Job Object handle (closed automatically on drop).
pub struct MeshJob {
    handle: isize,
    kind: JobKind,
}

impl Drop for MeshJob {
    fn drop(&mut self) {
        if self.handle != 0 {
            let h = HANDLE(self.handle as *mut c_void);
            if !h.is_invalid() {
                // SAFETY: `self.handle` is an owned Job Object handle from `CreateJobObjectW`.
                unsafe {
                    let _ = CloseHandle(h);
                }
            }
        }
    }
}

impl MeshJob {
    /// Creates a new Job Object configured according to `kind` and `limits`.
    pub fn create(name: Option<&str>, kind: JobKind, limits: &JobLimits) -> Result<Self, GovernorError> {
        let wide_name = name.map(to_wide_null);
        let name_ptr = wide_name
            .as_ref()
            .map(|w| PCWSTR(w.as_ptr()))
            .unwrap_or(PCWSTR::null());

        // SAFETY: `name_ptr` is either null or a valid null-terminated UTF-16 string.
        let handle = unsafe { CreateJobObjectW(None, name_ptr) }
            .map_err(|e| GovernorError::CreateJob(format!("{e}")))?;

        let job = Self {
            handle: handle.0 as isize,
            kind,
        };
        job.apply_limits(limits)?;
        Ok(job)
    }

    pub fn kind(&self) -> JobKind {
        self.kind
    }

    pub fn raw_handle(&self) -> HANDLE {
        HANDLE(self.handle as *mut c_void)
    }

    /// Applies notification limits (`LocalWatch`) or enforced limits (`RemoteSandbox`).
    pub fn apply_limits(&self, limits: &JobLimits) -> Result<(), GovernorError> {
        let handle = self.raw_handle();
        match self.kind {
            JobKind::LocalWatch => {
                let mut notif = JOBOBJECT_NOTIFICATION_LIMIT_INFORMATION::default();
                let mut flags = windows::Win32::System::JobObjects::JOB_OBJECT_LIMIT(0);
                if let Some(mem) = limits.memory_bytes {
                    notif.JobMemoryLimit = mem;
                    flags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
                }
                if let Some(read_b) = limits.io_read_bytes {
                    notif.IoReadBytesLimit = read_b;
                    flags |= JOB_OBJECT_LIMIT_JOB_READ_BYTES;
                }
                if let Some(write_b) = limits.io_write_bytes {
                    notif.IoWriteBytesLimit = write_b;
                    flags |= JOB_OBJECT_LIMIT_JOB_WRITE_BYTES;
                }
                if let Some(user_t) = limits.user_time_100ns {
                    notif.PerJobUserTimeLimit = user_t;
                    flags |= JOB_OBJECT_LIMIT_JOB_TIME;
                }
                notif.LimitFlags = flags;
                if flags.0 != 0 {
                    // SAFETY: `handle` is a valid job handle and `notif` matches `JobObjectNotificationLimitInformation`.
                    unsafe {
                        SetInformationJobObject(
                            handle,
                            JobObjectNotificationLimitInformation,
                            &notif as *const _ as *const c_void,
                            std::mem::size_of::<JOBOBJECT_NOTIFICATION_LIMIT_INFORMATION>() as u32,
                        )
                    }
                    .map_err(|e| {
                        GovernorError::SetJobInfo(format!("NotificationLimitInformation: {e}"))
                    })?;
                }
            }
            JobKind::RemoteSandbox => {
                let mut ext = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                let mut flags = windows::Win32::System::JobObjects::JOB_OBJECT_LIMIT(0);
                if limits.kill_on_close {
                    flags |= JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                }
                if limits.allow_silent_breakaway {
                    flags |= JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
                }
                if let Some(mem) = limits.memory_bytes {
                    ext.JobMemoryLimit = mem as usize;
                    flags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
                }
                if let Some(procs) = limits.active_processes {
                    ext.BasicLimitInformation.ActiveProcessLimit = procs;
                    flags |= JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
                }
                ext.BasicLimitInformation.LimitFlags = flags;
                if flags.0 != 0 {
                    // SAFETY: `handle` is valid and `ext` matches `JobObjectExtendedLimitInformation`.
                    unsafe {
                        SetInformationJobObject(
                            handle,
                            JobObjectExtendedLimitInformation,
                            &ext as *const _ as *const c_void,
                            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                        )
                    }
                    .map_err(|e| {
                        GovernorError::SetJobInfo(format!("ExtendedLimitInformation: {e}"))
                    })?;
                }
            }
        }

        if let Some(pct) = limits.cpu_rate_percent {
            self.set_cpu_rate_cap(pct)?;
        }
        Ok(())
    }

    /// Sets a hard CPU rate cap percentage (`1..=100`) on this Job Object.
    pub fn set_cpu_rate_cap(&self, percent: u32) -> Result<(), GovernorError> {
        let clamped = percent.clamp(1, 100);
        let mut info = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION {
            ControlFlags: JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
            ..Default::default()
        };
        info.Anonymous.CpuRate = clamped * 100; // units of 0.01% (1..=10000)

        // SAFETY: `self.raw_handle()` is valid and `info` matches `JobObjectCpuRateControlInformation`.
        unsafe {
            SetInformationJobObject(
                self.raw_handle(),
                JobObjectCpuRateControlInformation,
                &info as *const _ as *const c_void,
                std::mem::size_of::<JOBOBJECT_CPU_RATE_CONTROL_INFORMATION>() as u32,
            )
        }
        .map_err(|e| GovernorError::SetJobInfo(format!("CpuRateControlInformation: {e}")))
    }

    /// Attempts to assign `pid` to this Job Object (supporting Windows 8+ nested jobs).
    /// Returns [`AssignOutcome::MonitorFallback`] if the target is already in a non-nestable job.
    pub fn assign_process(&self, pid: u32) -> Result<AssignOutcome, GovernorError> {
        let access = PROCESS_SET_QUOTA | PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION;
        // SAFETY: `OpenProcess` with requested rights is valid for a target PID.
        let proc_handle = unsafe { OpenProcess(access, false, pid) }
            .map_err(|e| GovernorError::AssignJob(format!("OpenProcess({pid}): {e}")))?;

        let mut in_job = windows::Win32::Foundation::BOOL(0);
        // SAFETY: `proc_handle` is a valid process handle and `in_job` is stack storage.
        let already_in_parent_job = unsafe { IsProcessInJob(proc_handle, None, &mut in_job) }
            .map(|()| in_job.as_bool())
            .unwrap_or(false);

        // SAFETY: Both `self.raw_handle()` and `proc_handle` are valid Win32 handles.
        let assign_res = unsafe { AssignProcessToJobObject(self.raw_handle(), proc_handle) };
        // SAFETY: `proc_handle` is owned here and must be closed regardless of assignment result.
        unsafe {
            let _ = CloseHandle(proc_handle);
        }

        match assign_res {
            Ok(()) => Ok(AssignOutcome::Assigned {
                already_in_parent_job,
            }),
            Err(err) => {
                let code = err.code().0 as u32;
                if already_in_parent_job && code == (0x8007_0000 | ERROR_ACCESS_DENIED.0) {
                    debug!(pid, "process is in a non-nestable job; using monitor fallback");
                    Ok(AssignOutcome::MonitorFallback)
                } else {
                    Err(GovernorError::AssignJob(format!(
                        "AssignProcessToJobObject({pid}): {err}"
                    )))
                }
            }
        }
    }

    /// Queries the PIDs currently active inside this Job Object.
    pub fn process_ids(&self) -> Vec<u32> {
        let mut buf = vec![0u64; 256];
        let byte_len = (buf.len() * std::mem::size_of::<u64>()) as u32;
        let mut ret_len = 0u32;
        // SAFETY: `buf` provides `byte_len` writable bytes aligned for `JOBOBJECT_BASIC_PROCESS_ID_LIST`.
        let res = unsafe {
            QueryInformationJobObject(
                self.raw_handle(),
                JobObjectBasicProcessIdList,
                buf.as_mut_ptr() as *mut c_void,
                byte_len,
                Some(&mut ret_len),
            )
        };
        if res.is_err() {
            return Vec::new();
        }
        // SAFETY: `QueryInformationJobObject` populated `JOBOBJECT_BASIC_PROCESS_ID_LIST` header
        // followed by `NumberOfProcessIdsInList` `usize` entries within `buf`.
        unsafe {
            let list = &*(buf.as_ptr() as *const JOBOBJECT_BASIC_PROCESS_ID_LIST);
            let count = list.NumberOfProcessIdsInList as usize;
            let pids_ptr = list.ProcessIdList.as_ptr();
            let max_entries = buf.len().saturating_sub(1);
            let safe_count = count.min(max_entries);
            (0..safe_count)
                .map(|i| *pids_ptr.add(i) as u32)
                .collect()
        }
    }
}

/// Notification events emitted by a [`JobCompletionPort`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobNotificationEvent {
    NewProcess { completion_key: usize, pid: u32 },
    ExitProcess { completion_key: usize, pid: u32 },
    AbnormalExitProcess { completion_key: usize, pid: u32 },
    ActiveProcessZero { completion_key: usize },
    JobMemoryLimit { completion_key: usize },
    NotificationLimit { completion_key: usize },
    Other {
        completion_key: usize,
        msg: u32,
        arg: usize,
    },
}

/// I/O Completion Port bound to one or more [`MeshJob`] instances.
pub struct JobCompletionPort {
    handle: isize,
}

impl Drop for JobCompletionPort {
    fn drop(&mut self) {
        if self.handle != 0 {
            let h = HANDLE(self.handle as *mut c_void);
            if !h.is_invalid() {
                // SAFETY: `self.handle` is owned from `CreateIoCompletionPort`.
                unsafe {
                    let _ = CloseHandle(h);
                }
            }
        }
    }
}

impl JobCompletionPort {
    pub fn new() -> Result<Self, GovernorError> {
        // SAFETY: Passing `INVALID_HANDLE_VALUE` and `None` creates a standalone IOCP.
        let handle = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, None, 0, 1) }
            .map_err(|e| GovernorError::Iocp(format!("CreateIoCompletionPort: {e}")))?;
        Ok(Self {
            handle: handle.0 as isize,
        })
    }

    pub fn associate_job(&self, job: &MeshJob, completion_key: usize) -> Result<(), GovernorError> {
        let assoc = JOBOBJECT_ASSOCIATE_COMPLETION_PORT {
            CompletionKey: completion_key as *mut c_void,
            CompletionPort: HANDLE(self.handle as *mut c_void),
        };
        // SAFETY: `job.raw_handle()` and `assoc.CompletionPort` are valid Win32 handles.
        unsafe {
            SetInformationJobObject(
                job.raw_handle(),
                JobObjectAssociateCompletionPortInformation,
                &assoc as *const _ as *const c_void,
                std::mem::size_of::<JOBOBJECT_ASSOCIATE_COMPLETION_PORT>() as u32,
            )
        }
        .map_err(|e| GovernorError::Iocp(format!("AssociateCompletionPort: {e}")))
    }

    /// Polls for the next job notification event up to `timeout`.
    pub fn poll_event(&self, timeout: Duration) -> Result<Option<JobNotificationEvent>, GovernorError> {
        let mut msg: u32 = 0;
        let mut completion_key: usize = 0;
        let mut overlapped: *mut OVERLAPPED = std::ptr::null_mut();
        let ms = timeout.as_millis().min(u32::MAX as u128) as u32;

        // SAFETY: All out-pointers are valid stack variables for `GetQueuedCompletionStatus`.
        let res = unsafe {
            GetQueuedCompletionStatus(
                HANDLE(self.handle as *mut c_void),
                &mut msg,
                &mut completion_key,
                &mut overlapped,
                ms,
            )
        };

        match res {
            Ok(()) => {
                let arg = overlapped as usize;
                let ev = match msg {
                    JOB_OBJECT_MSG_NEW_PROCESS => JobNotificationEvent::NewProcess {
                        completion_key,
                        pid: arg as u32,
                    },
                    JOB_OBJECT_MSG_EXIT_PROCESS => JobNotificationEvent::ExitProcess {
                        completion_key,
                        pid: arg as u32,
                    },
                    JOB_OBJECT_MSG_ABNORMAL_EXIT_PROCESS => {
                        JobNotificationEvent::AbnormalExitProcess {
                            completion_key,
                            pid: arg as u32,
                        }
                    }
                    JOB_OBJECT_MSG_ACTIVE_PROCESS_ZERO => {
                        JobNotificationEvent::ActiveProcessZero { completion_key }
                    }
                    JOB_OBJECT_MSG_JOB_MEMORY_LIMIT => {
                        JobNotificationEvent::JobMemoryLimit { completion_key }
                    }
                    JOB_OBJECT_MSG_NOTIFICATION_LIMIT => {
                        JobNotificationEvent::NotificationLimit { completion_key }
                    }
                    other => JobNotificationEvent::Other {
                        completion_key,
                        msg: other,
                        arg,
                    },
                };
                Ok(Some(ev))
            }
            Err(err) => {
                let code = err.code().0 as u32;
                if code == (0x8007_0000 | WAIT_TIMEOUT.0) {
                    Ok(None)
                } else {
                    Err(GovernorError::Iocp(format!("GetQueuedCompletionStatus: {err}")))
                }
            }
        }
    }
}

/// Mechanism used to freeze/thaw a process or job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreezeMethod {
    NtJobFreeze,
    NtSuspendProcess,
    ThreadSnapshotSuspend,
}

#[derive(Debug, Clone, Copy)]
enum FreezeTarget {
    Pid(u32),
    Job(isize),
}

// SAFETY: Raw job handle is only used for Win32/NT thread-safe job calls while alive.
unsafe impl Send for FreezeTarget {}

/// Guard representing an active freeze with a dead-man auto-thaw watchdog.
/// Dropping the guard without explicitly calling [`FreezeGuard::thaw`] automatically
/// thaws the target (fail-open).
pub struct FreezeGuard {
    target: FreezeTarget,
    method: FreezeMethod,
    frozen_at: Instant,
    thawed: Arc<AtomicBool>,
    cancel_signal: Arc<(Mutex<bool>, Condvar)>,
    watchdog: Option<JoinHandle<()>>,
}

impl FreezeGuard {
    pub fn method(&self) -> FreezeMethod {
        self.method
    }

    pub fn elapsed(&self) -> Duration {
        self.frozen_at.elapsed()
    }

    pub fn is_thawed(&self) -> bool {
        self.thawed.load(Ordering::SeqCst)
    }

    /// Explicitly thaws the frozen target and cancels the dead-man timer.
    pub fn thaw(mut self) -> Result<(), GovernorError> {
        let res = self.thaw_inner();
        if let Some(jh) = self.watchdog.take() {
            let _ = jh.join();
        }
        res
    }

    fn thaw_inner(&self) -> Result<(), GovernorError> {
        {
            let (lock, cvar) = &*self.cancel_signal;
            if let Ok(mut cancelled) = lock.lock() {
                *cancelled = true;
                cvar.notify_all();
            }
        }
        if self
            .thawed
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            perform_thaw(self.target, self.method)?;
        }
        Ok(())
    }
}

impl Drop for FreezeGuard {
    fn drop(&mut self) {
        let _ = self.thaw_inner();
        if let Some(jh) = self.watchdog.take() {
            let _ = jh.join();
        }
    }
}

/// Outcome of a budget-checked freeze attempt.
pub enum FreezeOutcome {
    Frozen(FreezeGuard),
    /// Freeze exceeded the 50 ms foreground budget and was immediately thawed.
    AbortedOverBudget {
        elapsed: Duration,
        method: FreezeMethod,
    },
}

/// Freezes a process by PID with a dead-man timer (clamped to <= 2 s) and a 50 ms
/// foreground budget check.
pub fn freeze_process_with_deadman(
    pid: u32,
    is_foreground: bool,
    deadman_timeout: Duration,
) -> Result<FreezeOutcome, GovernorError> {
    freeze_target_with_deadman(FreezeTarget::Pid(pid), is_foreground, deadman_timeout)
}

/// Freezes all processes in a [`MeshJob`] (trying `NtSetInformationJobObject` class 18
/// first, then `NtSuspendProcess`, then per-thread suspend) with a <= 2 s dead-man timer.
pub fn freeze_job_with_deadman(
    job: &MeshJob,
    is_foreground: bool,
    deadman_timeout: Duration,
) -> Result<FreezeOutcome, GovernorError> {
    freeze_target_with_deadman(
        FreezeTarget::Job(job.handle),
        is_foreground,
        deadman_timeout,
    )
}

fn freeze_target_with_deadman(
    target: FreezeTarget,
    is_foreground: bool,
    deadman_timeout: Duration,
) -> Result<FreezeOutcome, GovernorError> {
    let clamped_deadman = deadman_timeout.min(DEADMAN_MAX);
    let start = Instant::now();
    let method = perform_freeze(target)?;
    let elapsed = start.elapsed();

    if is_foreground && elapsed > FREEZE_BUDGET {
        warn!(
            elapsed_ms = elapsed.as_millis() as u64,
            "foreground freeze exceeded 50 ms budget; auto-thawing immediately"
        );
        let _ = perform_thaw(target, method);
        return Ok(FreezeOutcome::AbortedOverBudget { elapsed, method });
    }

    let thawed = Arc::new(AtomicBool::new(false));
    let cancel_signal = Arc::new((Mutex::new(false), Condvar::new()));

    let thawed_bg = Arc::clone(&thawed);
    let cancel_bg = Arc::clone(&cancel_signal);
    let watchdog = std::thread::Builder::new()
        .name("mesh-freeze-deadman".to_string())
        .spawn(move || {
            let (lock, cvar) = &*cancel_bg;
            let deadline = Instant::now() + clamped_deadman;
            if let Ok(mut guard) = lock.lock() {
                while !*guard {
                    let now = Instant::now();
                    if now >= deadline {
                        break;
                    }
                    let rem = deadline.saturating_duration_since(now);
                    let (g, timeout_res) = match cvar.wait_timeout(guard, rem) {
                        Ok(pair) => pair,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    guard = g;
                    if timeout_res.timed_out() {
                        break;
                    }
                }
                if !*guard
                    && thawed_bg
                        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                {
                    warn!(
                        deadman_ms = clamped_deadman.as_millis() as u64,
                        "freeze dead-man timer fired; auto-thawing target"
                    );
                    let _ = perform_thaw(target, method);
                }
            }
        })
        .ok();

    Ok(FreezeOutcome::Frozen(FreezeGuard {
        target,
        method,
        frozen_at: start,
        thawed,
        cancel_signal,
        watchdog,
    }))
}

fn perform_freeze(target: FreezeTarget) -> Result<FreezeMethod, GovernorError> {
    match target {
        FreezeTarget::Job(job_raw) => {
            let h = HANDLE(job_raw as *mut c_void);
            if try_nt_freeze_job(h, true) {
                return Ok(FreezeMethod::NtJobFreeze);
            }
            let pids = query_job_pids(h);
            for pid in &pids {
                if !try_nt_suspend_process(*pid, true) {
                    suspend_threads_for_pid(*pid, true)?;
                }
            }
            Ok(FreezeMethod::NtSuspendProcess)
        }
        FreezeTarget::Pid(pid) => {
            if try_nt_suspend_process(pid, true) {
                Ok(FreezeMethod::NtSuspendProcess)
            } else {
                suspend_threads_for_pid(pid, true)?;
                Ok(FreezeMethod::ThreadSnapshotSuspend)
            }
        }
    }
}

fn perform_thaw(target: FreezeTarget, method: FreezeMethod) -> Result<(), GovernorError> {
    match (target, method) {
        (FreezeTarget::Job(job_raw), FreezeMethod::NtJobFreeze) => {
            let h = HANDLE(job_raw as *mut c_void);
            if try_nt_freeze_job(h, false) {
                return Ok(());
            }
            for pid in query_job_pids(h) {
                if !try_nt_suspend_process(pid, false) {
                    let _ = suspend_threads_for_pid(pid, false);
                }
            }
            Ok(())
        }
        (FreezeTarget::Job(job_raw), _) => {
            let h = HANDLE(job_raw as *mut c_void);
            for pid in query_job_pids(h) {
                if !try_nt_suspend_process(pid, false) {
                    let _ = suspend_threads_for_pid(pid, false);
                }
            }
            Ok(())
        }
        (FreezeTarget::Pid(pid), FreezeMethod::NtSuspendProcess) => {
            if try_nt_suspend_process(pid, false) {
                Ok(())
            } else {
                suspend_threads_for_pid(pid, false)
            }
        }
        (FreezeTarget::Pid(pid), _) => suspend_threads_for_pid(pid, false),
    }
}

fn query_job_pids(job_handle: HANDLE) -> Vec<u32> {
    let job = MeshJob {
        handle: job_handle.0 as isize,
        kind: JobKind::LocalWatch,
    };
    let pids = job.process_ids();
    std::mem::forget(job); // Do not close borrowed handle.
    pids
}

fn try_nt_freeze_job(job_handle: HANDLE, freeze: bool) -> bool {
    type NtSetInfoJobFn = unsafe extern "system" fn(HANDLE, u32, *const c_void, u32) -> i32;
    let ntdll = to_wide_null("ntdll.dll");
    // SAFETY: `ntdll.dll` is loaded in every process; `GetModuleHandleW` returns a borrowed HMODULE.
    let Ok(module) = (unsafe { GetModuleHandleW(PCWSTR(ntdll.as_ptr())) }) else {
        return false;
    };
    // SAFETY: `NtSetInformationJobObject` ASCII name is null-terminated.
    let Some(proc) = (unsafe {
        GetProcAddress(module, PCSTR(c"NtSetInformationJobObject".as_ptr().cast()))
    }) else {
        return false;
    };

    let info = JobObjectFreezeInformation {
        flags: if freeze { 1 } else { 0 },
        freeze: u8::from(freeze),
        swap: 0,
        reserved: [0; 2],
        high_edge_filter: 0,
    };
    // SAFETY: `proc` matches `NtSetInformationJobObject(HANDLE, ULONG, PVOID, ULONG)` ABI
    // and `info` is `#[repr(C)]` with exact byte size.
    let status = unsafe {
        let f: NtSetInfoJobFn = std::mem::transmute(proc);
        f(
            job_handle,
            JOB_OBJECT_FREEZE_INFORMATION_CLASS,
            &info as *const _ as *const c_void,
            std::mem::size_of::<JobObjectFreezeInformation>() as u32,
        )
    };
    if status == 0 {
        true
    } else {
        trace!(status, freeze, "NtSetInformationJobObject freeze unavailable, using fallback");
        false
    }
}

fn try_nt_suspend_process(pid: u32, suspend: bool) -> bool {
    type NtSuspendResumeFn = unsafe extern "system" fn(HANDLE) -> i32;
    let ntdll = to_wide_null("ntdll.dll");
    // SAFETY: `ntdll.dll` is always loaded; `GetModuleHandleW` does not transfer ownership.
    let Ok(module) = (unsafe { GetModuleHandleW(PCWSTR(ntdll.as_ptr())) }) else {
        return false;
    };
    let sym = if suspend {
        c"NtSuspendProcess"
    } else {
        c"NtResumeProcess"
    };
    // SAFETY: `sym` is null-terminated ASCII name of an exported ntdll routine.
    let Some(proc) = (unsafe { GetProcAddress(module, PCSTR(sym.as_ptr().cast())) }) else {
        return false;
    };

    // SAFETY: `OpenProcess` requests `PROCESS_SUSPEND_RESUME` only for target `pid`.
    let Ok(proc_handle) = (unsafe { OpenProcess(PROCESS_SUSPEND_RESUME, false, pid) }) else {
        return false;
    };
    // SAFETY: `proc` takes a single valid `HANDLE` with `PROCESS_SUSPEND_RESUME`.
    let ntstatus = unsafe {
        let f: NtSuspendResumeFn = std::mem::transmute(proc);
        f(proc_handle)
    };
    // SAFETY: `proc_handle` is closed before returning.
    unsafe {
        let _ = CloseHandle(proc_handle);
    }
    ntstatus == 0
}

fn suspend_threads_for_pid(pid: u32, suspend: bool) -> Result<(), GovernorError> {
    // SAFETY: `CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)` snapshots system threads.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) }.map_err(|e| {
        GovernorError::ProcessControl {
            op: "CreateToolhelp32Snapshot",
            pid,
            msg: format!("{e}"),
        }
    })?;

    let mut entry = THREADENTRY32 {
        dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    let mut touched = 0u32;

    // SAFETY: `snap` is valid and `entry.dwSize` is initialized.
    if unsafe { Thread32First(snap, &mut entry) }.is_ok() {
        loop {
            if entry.th32OwnerProcessID == pid {
                // SAFETY: `OpenThread` with `THREAD_SUSPEND_RESUME` on an owned thread ID.
                if let Ok(th) = unsafe { OpenThread(THREAD_SUSPEND_RESUME, false, entry.th32ThreadID) }
                {
                    // SAFETY: `th` is a valid thread handle with `THREAD_SUSPEND_RESUME`.
                    unsafe {
                        if suspend {
                            let _ = SuspendThread(th);
                        } else {
                            let _ = ResumeThread(th);
                        }
                        let _ = CloseHandle(th);
                    }
                    touched += 1;
                }
            }
            // SAFETY: `snap` and `entry` remain valid for enumeration.
            if unsafe { Thread32Next(snap, &mut entry) }.is_err() {
                break;
            }
        }
    }

    // SAFETY: `snap` is owned and closed after enumeration.
    unsafe {
        let _ = CloseHandle(snap);
    }

    if touched == 0 {
        return Err(GovernorError::ProcessControl {
            op: if suspend { "SuspendThread" } else { "ResumeThread" },
            pid,
            msg: "no threads suspended/resumed".to_string(),
        });
    }
    Ok(())
}

/// Relief priority levels for local pressure mitigation (§6.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReliefPriority {
    Normal,
    BelowNormal,
    Idle,
}

/// Applies Win32 priority class (`SetPriorityClass`) to `pid`.
pub fn set_process_priority(pid: u32, level: ReliefPriority) -> Result<(), GovernorError> {
    // SAFETY: `OpenProcess` with `PROCESS_SET_INFORMATION` is standard for priority control.
    let handle = unsafe { OpenProcess(PROCESS_SET_INFORMATION, false, pid) }.map_err(|e| {
        GovernorError::ProcessControl {
            op: "OpenProcess",
            pid,
            msg: format!("{e}"),
        }
    })?;

    let class = match level {
        ReliefPriority::Normal => NORMAL_PRIORITY_CLASS,
        ReliefPriority::BelowNormal => BELOW_NORMAL_PRIORITY_CLASS,
        ReliefPriority::Idle => IDLE_PRIORITY_CLASS,
    };

    // SAFETY: `handle` is valid with `PROCESS_SET_INFORMATION`.
    let res = unsafe { SetPriorityClass(handle, class) };
    // SAFETY: `handle` is closed immediately after `SetPriorityClass`.
    unsafe {
        let _ = CloseHandle(handle);
    }
    res.map_err(|e| GovernorError::ProcessControl {
        op: "SetPriorityClass",
        pid,
        msg: format!("{e}"),
    })
}

/// Enables or disables EcoQoS efficiency mode via `SetProcessInformation(ProcessPowerThrottling)`.
pub fn set_process_eco_qos(pid: u32, enable: bool) -> Result<(), GovernorError> {
    // SAFETY: `OpenProcess` with `PROCESS_SET_INFORMATION` for `SetProcessInformation`.
    let handle = unsafe { OpenProcess(PROCESS_SET_INFORMATION, false, pid) }.map_err(|e| {
        GovernorError::ProcessControl {
            op: "OpenProcess",
            pid,
            msg: format!("{e}"),
        }
    })?;

    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: if enable {
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED
        } else {
            0
        },
    };

    // SAFETY: `handle` is valid and `state` matches `PROCESS_POWER_THROTTLING_STATE`.
    let res = unsafe {
        SetProcessInformation(
            handle,
            ProcessPowerThrottling,
            &state as *const _ as *const c_void,
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    };
    // SAFETY: `handle` is closed before returning.
    unsafe {
        let _ = CloseHandle(handle);
    }
    res.map_err(|e| GovernorError::ProcessControl {
        op: "SetProcessInformation(ProcessPowerThrottling)",
        pid,
        msg: format!("{e}"),
    })
}

/// Trims a background process's working set via `EmptyWorkingSet`.
pub fn trim_working_set(pid: u32) -> Result<(), GovernorError> {
    // SAFETY: `EmptyWorkingSet` requires `PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA`.
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA,
            false,
            pid,
        )
    }
    .map_err(|e| GovernorError::ProcessControl {
        op: "OpenProcess",
        pid,
        msg: format!("{e}"),
    })?;

    // SAFETY: `handle` is valid with `PROCESS_SET_QUOTA`.
    let res = unsafe { EmptyWorkingSet(handle) };
    // SAFETY: `handle` is closed immediately.
    unsafe {
        let _ = CloseHandle(handle);
    }
    res.map_err(|e| GovernorError::ProcessControl {
        op: "EmptyWorkingSet",
        pid,
        msg: format!("{e}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn spawn_sleep_child() -> std::process::Child {
        Command::new("cmd.exe")
            .args(["/C", "ping -n 10 127.0.0.1 >nul"])
            .spawn()
            .expect("spawn cmd child")
    }

    #[test]
    fn what_a_held_program_started_is_held_and_ended_with_it() {
        let mut child = spawn_sleep_child();
        let started = |parent: u32| {
            for _ in 0..50 {
                if let Some((pid, _)) = parents().into_iter().find(|(_, p)| *p == parent) {
                    return pid;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            panic!("it started nothing");
        };
        let inner = started(child.id());
        let held = hold_process(child.id()).expect("hold");
        assert_eq!(held.started.iter().map(|h| h.pid).collect::<Vec<_>>(), [inner]);
        held.end(7);
        assert_eq!(child.wait().expect("wait").code(), Some(7));
        held.started[0].wait();
        assert!(!parents().iter().any(|(pid, _)| *pid == inner));
    }

    #[test]
    fn job_object_iocp_and_relief_ladder_on_child() {
        let mut child = spawn_sleep_child();
        let pid = child.id();

        let iocp = JobCompletionPort::new().expect("create iocp");
        let job = MeshJob::create(
            None,
            JobKind::RemoteSandbox,
            &JobLimits {
                memory_bytes: Some(256 * 1024 * 1024),
                active_processes: Some(4),
                cpu_rate_percent: Some(50),
                kill_on_close: true,
                allow_silent_breakaway: false,
                ..Default::default()
            },
        )
        .expect("create job");

        iocp.associate_job(&job, 77).expect("associate job");
        let assigned = job.assign_process(pid).expect("assign process");
        assert!(matches!(
            assigned,
            AssignOutcome::Assigned { .. } | AssignOutcome::MonitorFallback
        ));

        set_process_priority(pid, ReliefPriority::BelowNormal).expect("below normal");
        set_process_eco_qos(pid, true).expect("enable EcoQoS");
        trim_working_set(pid).expect("trim working set");
        set_process_priority(pid, ReliefPriority::Normal).expect("restore normal");

        // Poll IOCP briefly (may have NewProcess if assigned before process exited).
        let _ = iocp.poll_event(Duration::from_millis(25));

        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn freeze_thaw_and_deadman_auto_thaw_work() {
        let mut child = spawn_sleep_child();
        let pid = child.id();

        match freeze_process_with_deadman(pid, false, Duration::from_millis(120))
            .expect("freeze process")
        {
            FreezeOutcome::Frozen(guard) => {
                assert!(!guard.is_thawed());
                // Wait past 120 ms dead-man timer and verify auto-thaw fired.
                std::thread::sleep(Duration::from_millis(240));
                assert!(guard.is_thawed());
                guard.thaw().expect("idempotent thaw");
            }
            FreezeOutcome::AbortedOverBudget { .. } => {
                panic!("non-foreground freeze should not abort on foreground budget");
            }
        }

        // Also verify explicit thaw before dead-man expires.
        if let FreezeOutcome::Frozen(guard) =
            freeze_process_with_deadman(pid, false, Duration::from_secs(10)).expect("freeze 2")
        {
            assert!(!guard.is_thawed());
            guard.thaw().expect("explicit thaw");
        }

        let _ = child.kill();
        let _ = child.wait();
    }
}
