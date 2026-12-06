//! User-mode Windows sandbox wrapper for remote task execution.
//!
//! Enforces:
//! - Isolated per-task directory jail (`staging_root/<task_id>`) with ACL verification
//! - Job Object enforced limits (`mem_bytes`, `commit_bytes`, `cpu_rate_percent`,
//!   active process count, UI restrictions, `KILL_ON_JOB_CLOSE`)
//! - Restricted token + integrity level (`Low` / `Medium`)
//! - Alternate desktop handle (`CreateDesktopW`)
//! - Default-deny outbound network firewall rule specifications

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::path::{Path, PathBuf};

use mesh_types::TaskId;
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::ExecError;

#[cfg(windows)]
use windows::core::{PCWSTR, PWSTR};
#[cfg(windows)]
use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL, LUID};
#[cfg(windows)]
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSidToSidW, GetNamedSecurityInfoW, SetEntriesInAclW,
    SetNamedSecurityInfoW, EXPLICIT_ACCESS_W, SET_ACCESS, SE_FILE_OBJECT, TRUSTEE_IS_SID,
    TRUSTEE_IS_USER, TRUSTEE_W,
};
#[cfg(windows)]
use windows::Win32::Security::{
    CreateRestrictedToken, GetAclInformation, GetTokenInformation, SetTokenInformation,
    TokenIntegrityLevel, TokenUser, ACCESS_ALLOWED_ACE, ACL, ACL_SIZE_INFORMATION,
    AclSizeInformation, ACE_HEADER, DACL_SECURITY_INFORMATION, DISABLE_MAX_PRIVILEGE,
    OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SID_AND_ATTRIBUTES, TOKEN_ADJUST_DEFAULT, TOKEN_ASSIGN_PRIMARY,
    TOKEN_DUPLICATE, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER,
};
#[cfg(windows)]
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAndIoAccountingInformation,
    JobObjectBasicUIRestrictions, JobObjectCpuRateControlInformation,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
    TerminateJobObject, JOBOBJECT_BASIC_AND_IO_ACCOUNTING_INFORMATION,
    JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECT_CPU_RATE_CONTROL_INFORMATION,
    JOBOBJECT_CPU_RATE_CONTROL_INFORMATION_0, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_CPU_RATE_CONTROL_ENABLE, JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
    JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_JOB_MEMORY,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
    JOB_OBJECT_UILIMIT_DESKTOP, JOB_OBJECT_UILIMIT_EXITWINDOWS, JOB_OBJECT_UILIMIT_GLOBALATOMS,
    JOB_OBJECT_UILIMIT_HANDLES, JOB_OBJECT_UILIMIT_READCLIPBOARD,
    JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
};
#[cfg(windows)]
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, CreateDesktopW, DESKTOP_CONTROL_FLAGS, HDESK,
};
#[cfg(windows)]
use windows::Win32::System::SystemServices::SE_GROUP_INTEGRITY;
#[cfg(windows)]
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
};

/// Token integrity level applied to sandboxed worker processes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum IntegrityLevel {
    #[default]
    Low,
    Medium,
}

/// Outbound/inbound network allowlist rule for a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkAllowRule {
    pub protocol: String,
    pub remote_addr: Option<String>,
    pub remote_port: Option<u16>,
}

/// Network policy for a sandboxed task (default-deny outbound).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum NetworkPolicy {
    #[default]
    DefaultDeny,
    AllowList(Vec<NetworkAllowRule>),
}

/// Declarative Windows Firewall rule specification generated per task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirewallRuleSpec {
    pub name: String,
    pub direction: String,
    pub action: String,
    pub program: Option<String>,
    pub local_sid: Option<String>,
    pub protocol: Option<String>,
    pub remote_ip: Option<String>,
    pub remote_port: Option<u16>,
}

/// Generate default-deny outbound firewall rules (plus any explicit allowlist rules).
pub fn build_firewall_rules(
    task_id: &TaskId,
    exe_path: Option<&Path>,
    local_sid: Option<&str>,
    policy: &NetworkPolicy,
) -> Vec<FirewallRuleSpec> {
    let safe_id = sanitize_task_id(&task_id.0).unwrap_or_else(|_| "unknown".to_string());
    let program = exe_path.map(|p| p.to_string_lossy().to_string());
    let sid = local_sid.map(ToOwned::to_owned);

    let mut rules = vec![FirewallRuleSpec {
        name: format!("MeshSandbox-DenyOut-{safe_id}"),
        direction: "outbound".to_string(),
        action: "block".to_string(),
        program: program.clone(),
        local_sid: sid.clone(),
        protocol: None,
        remote_ip: None,
        remote_port: None,
    }];

    if let NetworkPolicy::AllowList(allows) = policy {
        for (idx, allow) in allows.iter().enumerate() {
            rules.push(FirewallRuleSpec {
                name: format!("MeshSandbox-AllowOut-{safe_id}-{idx}"),
                direction: "outbound".to_string(),
                action: "allow".to_string(),
                program: program.clone(),
                local_sid: sid.clone(),
                protocol: Some(allow.protocol.clone()),
                remote_ip: allow.remote_addr.clone(),
                remote_port: allow.remote_port,
            });
        }
    }
    rules
}

/// Complete sandbox policy for executing a single remote task.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxPolicy {
    pub staging_root: PathBuf,
    pub task_id: TaskId,
    pub mem_bytes: u64,
    pub commit_bytes: u64,
    pub cpu_rate_percent: f32,
    pub active_process_limit: u32,
    pub kill_on_job_close: bool,
    pub ui_restrictions: bool,
    pub integrity_level: IntegrityLevel,
    pub use_restricted_token: bool,
    pub use_alternate_desktop: bool,
    pub apply_jail_acl: bool,
    pub network_policy: NetworkPolicy,
}

impl SandboxPolicy {
    /// Strict production defaults for an untrusted/sandboxed remote task.
    pub fn strict(staging_root: impl Into<PathBuf>, task_id: TaskId) -> Self {
        Self {
            staging_root: staging_root.into(),
            task_id,
            mem_bytes: 0,
            commit_bytes: 0,
            cpu_rate_percent: 0.0,
            active_process_limit: 64,
            kill_on_job_close: true,
            ui_restrictions: true,
            integrity_level: IntegrityLevel::Low,
            use_restricted_token: true,
            use_alternate_desktop: true,
            apply_jail_acl: true,
            network_policy: NetworkPolicy::DefaultDeny,
        }
    }
}

/// Sanitize a task identifier so it can never escape `staging_root`.
pub fn sanitize_task_id(raw: &str) -> Result<String, ExecError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return Err(ExecError::InvalidPath(
            "task_id cannot be empty or relative traversal".into(),
        ));
    }
    let sanitized: String = trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.is_empty() {
        return Err(ExecError::InvalidPath(
            "task_id yielded empty sanitized name".into(),
        ));
    }
    Ok(sanitized)
}

/// Isolated per-task directory jail (`staging_root/task_id`).
#[derive(Debug, Clone)]
pub struct TaskJail {
    pub staging_root: PathBuf,
    pub root_dir: PathBuf,
    pub work_dir: PathBuf,
    pub tmp_dir: PathBuf,
    pub out_dir: PathBuf,
}

impl TaskJail {
    /// Create `staging_root/<task_id>` with `work/`, `tmp/`, and `out/` subdirectories.
    pub fn create(staging_root: &Path, task_id: &TaskId, harden_acl: bool) -> Result<Self, ExecError> {
        std::fs::create_dir_all(staging_root)?;
        let safe_id = sanitize_task_id(&task_id.0)?;
        let root_dir = staging_root.join(&safe_id);
        let work_dir = root_dir.join("work");
        let tmp_dir = root_dir.join("tmp");
        let out_dir = root_dir.join("out");

        std::fs::create_dir_all(&work_dir)?;
        std::fs::create_dir_all(&tmp_dir)?;
        std::fs::create_dir_all(&out_dir)?;

        if harden_acl {
            apply_restrictive_jail_acl(&root_dir)?;
        }

        debug!(jail = %root_dir.display(), harden_acl, "created per-task sandbox jail");
        Ok(Self {
            staging_root: staging_root.to_path_buf(),
            root_dir,
            work_dir,
            tmp_dir,
            out_dir,
        })
    }

    /// Inspect and verify ACL isolation on the jail root.
    pub fn verify_acl(&self) -> Result<AclVerificationReport, ExecError> {
        verify_jail_acl(&self.root_dir)
    }

    /// Remove the entire jail directory tree safely.
    pub fn cleanup(&self) -> Result<(), ExecError> {
        if !self.root_dir.exists() {
            return Ok(());
        }
        let canon_root = std::fs::canonicalize(&self.staging_root)?;
        let canon_jail = std::fs::canonicalize(&self.root_dir)?;
        if !canon_jail.starts_with(&canon_root) || canon_jail == canon_root {
            return Err(ExecError::InvalidPath(format!(
                "refusing to clean jail outside staging_root: {}",
                canon_jail.display()
            )));
        }
        std::fs::remove_dir_all(&canon_jail)?;
        debug!(jail = %canon_jail.display(), "cleaned per-task sandbox jail");
        Ok(())
    }
}

/// Summary of ACL inspection on a jail directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AclVerificationReport {
    pub path: PathBuf,
    pub is_isolated: bool,
    pub owner_sid: Option<String>,
    pub has_dacl: bool,
    pub allows_everyone: bool,
    pub ace_sids: Vec<String>,
    pub notes: Vec<String>,
}

#[cfg(windows)]
fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn path_to_wide_null(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(windows)]
fn sid_to_string(psid: PSID) -> Option<String> {
    if psid.is_invalid() {
        return None;
    }
    let mut wide_ptr = PWSTR::null();
    // SAFETY: `psid` is validated non-null/valid by caller; `ConvertSidToStringSidW`
    // allocates `wide_ptr` via LocalAlloc which we free with `LocalFree`.
    let res = unsafe { ConvertSidToStringSidW(psid, &mut wide_ptr) };
    if res.is_err() || wide_ptr.is_null() {
        return None;
    }
    // SAFETY: `wide_ptr` is a null-terminated UTF-16 string allocated by `ConvertSidToStringSidW`.
    let s = unsafe { wide_ptr.to_string().ok() };
    // SAFETY: `wide_ptr` was allocated by `ConvertSidToStringSidW`.
    unsafe {
        let _ = LocalFree(HLOCAL(wide_ptr.0 as *mut c_void));
    }
    s
}

#[cfg(windows)]
fn current_user_sid_bytes() -> Result<Vec<u8>, ExecError> {
    let mut token = HANDLE::default();
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle; `token` receives our process token.
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).map_err(|e| {
            ExecError::Win32 {
                op: "OpenProcessToken(TOKEN_QUERY)",
                source: std::io::Error::from_raw_os_error(e.code().0),
            }
        })?;
    }

    let mut needed = 0u32;
    // SAFETY: Querying required buffer size for `TokenUser` on a valid token handle.
    let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut needed) };
    let mut buf = vec![0u8; needed as usize];
    // SAFETY: `buf` has size `needed` as reported by `GetTokenInformation`.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            needed,
            &mut needed,
        )
    };
    // SAFETY: `token` is a valid handle opened above.
    unsafe {
        let _ = CloseHandle(token);
    }
    ok.map_err(|e| ExecError::Win32 {
        op: "GetTokenInformation(TokenUser)",
        source: std::io::Error::from_raw_os_error(e.code().0),
    })?;
    Ok(buf)
}

/// Apply an owner-only protected DACL to `jail_root` (removing inherited broad ACEs).
pub fn apply_restrictive_jail_acl(jail_root: &Path) -> Result<(), ExecError> {
    #[cfg(windows)]
    {
        let user_buf = current_user_sid_bytes()?;
        // SAFETY: `user_buf` was populated by `GetTokenInformation(TokenUser)`.
        let token_user = unsafe { &*(user_buf.as_ptr().cast::<TOKEN_USER>()) };
        let user_sid = token_user.User.Sid;

        let ea = EXPLICIT_ACCESS_W {
            grfAccessPermissions: 0x001F_01FF, // FILE_ALL_ACCESS
            grfAccessMode: SET_ACCESS,
            grfInheritance: windows::Win32::Security::SUB_CONTAINERS_AND_OBJECTS_INHERIT,
            Trustee: TRUSTEE_W {
                pMultipleTrustee: std::ptr::null_mut(),
                MultipleTrusteeOperation: windows::Win32::Security::Authorization::NO_MULTIPLE_TRUSTEE,
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: TRUSTEE_IS_USER,
                ptstrName: PWSTR(user_sid.0.cast()),
            },
        };

        let mut new_dacl: *mut ACL = std::ptr::null_mut();
        // SAFETY: `ea` points to a valid `EXPLICIT_ACCESS_W` with valid `user_sid` lifetime.
        let err = unsafe { SetEntriesInAclW(Some(&[ea]), None, &mut new_dacl) };
        if err.0 != 0 {
            return Err(ExecError::Win32 {
                op: "SetEntriesInAclW",
                source: std::io::Error::from_raw_os_error(err.0 as i32),
            });
        }

        let wide_path = path_to_wide_null(jail_root);
        // SAFETY: `wide_path` is null-terminated; `new_dacl` was allocated by `SetEntriesInAclW`.
        let set_err = unsafe {
            SetNamedSecurityInfoW(
                PCWSTR(wide_path.as_ptr()),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                None,
                None,
                Some(new_dacl),
                None,
            )
        };
        if !new_dacl.is_null() {
            // SAFETY: `new_dacl` was allocated by `SetEntriesInAclW` (LocalAlloc).
            unsafe {
                let _ = LocalFree(HLOCAL(new_dacl.cast()));
            }
        }
        if set_err.0 != 0 {
            return Err(ExecError::Win32 {
                op: "SetNamedSecurityInfoW",
                source: std::io::Error::from_raw_os_error(set_err.0 as i32),
            });
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = jail_root;
        Ok(())
    }
}

/// Inspect the DACL of `jail_root` and report whether broad groups (`Everyone` / `S-1-1-0`)
/// or unisolated permissions are present.
pub fn verify_jail_acl(jail_root: &Path) -> Result<AclVerificationReport, ExecError> {
    #[cfg(windows)]
    {
        let wide_path = path_to_wide_null(jail_root);
        let mut owner_psid = PSID::default();
        let mut dacl_ptr: *mut ACL = std::ptr::null_mut();
        let mut sd = PSECURITY_DESCRIPTOR::default();

        // SAFETY: Output pointers are valid stack variables; `sd` is freed via `LocalFree` below.
        let err = unsafe {
            GetNamedSecurityInfoW(
                PCWSTR(wide_path.as_ptr()),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                Some(&mut owner_psid),
                None,
                Some(&mut dacl_ptr),
                None,
                &mut sd,
            )
        };
        if err.0 != 0 {
            return Err(ExecError::Win32 {
                op: "GetNamedSecurityInfoW",
                source: std::io::Error::from_raw_os_error(err.0 as i32),
            });
        }

        let owner_sid = sid_to_string(owner_psid);
        let mut ace_sids = Vec::new();
        let mut allows_everyone = false;
        let has_dacl = !dacl_ptr.is_null();

        if has_dacl {
            let mut size_info = ACL_SIZE_INFORMATION::default();
            // SAFETY: `dacl_ptr` is non-null and returned by `GetNamedSecurityInfoW`.
            let got_info = unsafe {
                GetAclInformation(
                    dacl_ptr,
                    (&mut size_info as *mut ACL_SIZE_INFORMATION).cast(),
                    size_of::<ACL_SIZE_INFORMATION>() as u32,
                    AclSizeInformation,
                )
            };
            if got_info.is_ok() {
                for idx in 0..size_info.AceCount {
                    let mut ace_ptr: *mut c_void = std::ptr::null_mut();
                    // SAFETY: `idx < AceCount` for valid `dacl_ptr`.
                    if unsafe { windows::Win32::Security::GetAce(dacl_ptr, idx, &mut ace_ptr) }
                        .is_ok()
                        && !ace_ptr.is_null()
                    {
                        // SAFETY: `ace_ptr` points to a valid ACE starting with `ACE_HEADER`.
                        let header = unsafe { &*(ace_ptr.cast::<ACE_HEADER>()) };
                        if header.AceType == 0 {
                            // ACCESS_ALLOWED_ACE_TYPE
                            // SAFETY: `AceType == 0` identifies `ACCESS_ALLOWED_ACE`.
                            let allowed = unsafe { &*(ace_ptr.cast::<ACCESS_ALLOWED_ACE>()) };
                            let sid_ptr = std::ptr::addr_of!(allowed.SidStart) as *mut c_void;
                            if let Some(s) = sid_to_string(PSID(sid_ptr)) {
                                if s == "S-1-1-0" || s == "S-1-5-32-545" {
                                    allows_everyone = true;
                                }
                                ace_sids.push(s);
                            }
                        }
                    }
                }
            }
        }

        if !sd.0.is_null() {
            // SAFETY: `sd` was allocated by `GetNamedSecurityInfoW`.
            unsafe {
                let _ = LocalFree(HLOCAL(sd.0));
            }
        }

        let is_isolated = has_dacl && !allows_everyone && !ace_sids.is_empty();
        let mut notes = Vec::new();
        if allows_everyone {
            notes.push("DACL contains Everyone (S-1-1-0) or Users (S-1-5-32-545)".to_string());
        }
        if !has_dacl {
            notes.push("directory has NULL DACL (unrestricted)".to_string());
        }

        Ok(AclVerificationReport {
            path: jail_root.to_path_buf(),
            is_isolated,
            owner_sid,
            has_dacl,
            allows_everyone,
            ace_sids,
            notes,
        })
    }
    #[cfg(not(windows))]
    {
        Ok(AclVerificationReport {
            path: jail_root.to_path_buf(),
            is_isolated: jail_root.exists(),
            owner_sid: None,
            has_dacl: false,
            allows_everyone: false,
            ace_sids: Vec::new(),
            notes: vec!["non-windows platform".to_string()],
        })
    }
}

/// Accounting metrics reported by a sandboxed Job Object.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobAccounting {
    pub peak_process_memory_bytes: u64,
    pub peak_job_memory_bytes: u64,
    pub active_processes: u32,
    pub total_processes: u32,
    pub user_time_ms: u64,
    pub kernel_time_ms: u64,
}

/// RAII wrapper around a Win32 Job Object enforcing sandbox limits.
#[derive(Debug)]
pub struct SandboxJob {
    #[cfg(windows)]
    handle: HANDLE,
    #[cfg(not(windows))]
    _marker: (),
}

// SAFETY: Win32 Job Object handles are kernel objects safe to send/share across threads
// while synchronized by callers; `Drop` closes the handle once.
unsafe impl Send for SandboxJob {}
unsafe impl Sync for SandboxJob {}

impl SandboxJob {
    /// Create and configure a Win32 Job Object matching `policy`.
    pub fn create(policy: &SandboxPolicy) -> Result<Self, ExecError> {
        #[cfg(windows)]
        {
            // SAFETY: `CreateJobObjectW` with null security attributes & anonymous name.
            let handle = unsafe { CreateJobObjectW(None, PCWSTR::null()) }.map_err(|e| {
                ExecError::Win32 {
                    op: "CreateJobObjectW",
                    source: std::io::Error::from_raw_os_error(e.code().0),
                }
            })?;

            let job = Self { handle };

            // 1. Extended limits: KILL_ON_JOB_CLOSE, memory limits, active process limit.
            // SAFETY: Zero-initialized POD Win32 struct.
            let mut ext: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
            if policy.kill_on_job_close {
                ext.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            }
            if policy.mem_bytes > 0 {
                ext.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_PROCESS_MEMORY;
                ext.ProcessMemoryLimit = policy.mem_bytes as usize;
            }
            if policy.commit_bytes > 0 {
                ext.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
                ext.JobMemoryLimit = policy.commit_bytes as usize;
            }
            if policy.active_process_limit > 0 {
                ext.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
                ext.BasicLimitInformation.ActiveProcessLimit = policy.active_process_limit;
            }

            // SAFETY: `job.handle` is a valid Job handle and `ext` has exact struct size.
            unsafe {
                SetInformationJobObject(
                    job.handle,
                    JobObjectExtendedLimitInformation,
                    (&ext as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            }
            .map_err(|e| ExecError::Win32 {
                op: "SetInformationJobObject(ExtendedLimit)",
                source: std::io::Error::from_raw_os_error(e.code().0),
            })?;

            // 2. CPU rate hard cap (units of 1/100th percent: 100..=10000).
            if policy.cpu_rate_percent > 0.0 && policy.cpu_rate_percent < 100.0 {
                let cpu_rate = (policy.cpu_rate_percent * 100.0).round().clamp(100.0, 10_000.0) as u32;
                let cpu_info = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION {
                    ControlFlags: JOB_OBJECT_CPU_RATE_CONTROL_ENABLE
                        | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
                    Anonymous: JOBOBJECT_CPU_RATE_CONTROL_INFORMATION_0 { CpuRate: cpu_rate },
                };
                // SAFETY: `job.handle` is valid and `cpu_info` matches `JobObjectCpuRateControlInformation`.
                unsafe {
                    SetInformationJobObject(
                        job.handle,
                        JobObjectCpuRateControlInformation,
                        (&cpu_info as *const JOBOBJECT_CPU_RATE_CONTROL_INFORMATION).cast(),
                        size_of::<JOBOBJECT_CPU_RATE_CONTROL_INFORMATION>() as u32,
                    )
                }
                .map_err(|e| ExecError::Win32 {
                    op: "SetInformationJobObject(CpuRateControl)",
                    source: std::io::Error::from_raw_os_error(e.code().0),
                })?;
            }

            // 3. UI restrictions: isolate clipboard, global atoms, desktop switch, handles.
            if policy.ui_restrictions {
                let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS {
                    UIRestrictionsClass: JOB_OBJECT_UILIMIT_READCLIPBOARD
                        | JOB_OBJECT_UILIMIT_WRITECLIPBOARD
                        | JOB_OBJECT_UILIMIT_GLOBALATOMS
                        | JOB_OBJECT_UILIMIT_DESKTOP
                        | JOB_OBJECT_UILIMIT_EXITWINDOWS
                        | JOB_OBJECT_UILIMIT_HANDLES,
                };
                // SAFETY: `job.handle` is valid and `ui` matches `JobObjectBasicUIRestrictions`.
                unsafe {
                    SetInformationJobObject(
                        job.handle,
                        JobObjectBasicUIRestrictions,
                        (&ui as *const JOBOBJECT_BASIC_UI_RESTRICTIONS).cast(),
                        size_of::<JOBOBJECT_BASIC_UI_RESTRICTIONS>() as u32,
                    )
                }
                .map_err(|e| ExecError::Win32 {
                    op: "SetInformationJobObject(BasicUIRestrictions)",
                    source: std::io::Error::from_raw_os_error(e.code().0),
                })?;
            }

            info!(
                task_id = %policy.task_id.0,
                mem_bytes = policy.mem_bytes,
                commit_bytes = policy.commit_bytes,
                cpu_rate_percent = policy.cpu_rate_percent,
                "configured Win32 sandbox Job Object"
            );
            Ok(job)
        }
        #[cfg(not(windows))]
        {
            let _ = policy;
            Ok(Self { _marker: () })
        }
    }

    /// Assign an existing process by PID to this Job Object.
    pub fn assign_pid(&self, pid: u32) -> Result<(), ExecError> {
        #[cfg(windows)]
        {
            // SAFETY: Opening process handle with minimum quota/terminate rights for job assignment.
            let proc_handle =
                unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid) }
                    .map_err(|e| ExecError::Win32 {
                        op: "OpenProcess",
                        source: std::io::Error::from_raw_os_error(e.code().0),
                    })?;
            // SAFETY: Both `self.handle` and `proc_handle` are valid kernel handles.
            let assign_res = unsafe { AssignProcessToJobObject(self.handle, proc_handle) };
            // SAFETY: Close temporary process handle regardless of assignment outcome.
            unsafe {
                let _ = CloseHandle(proc_handle);
            }
            assign_res.map_err(|e| ExecError::Win32 {
                op: "AssignProcessToJobObject",
                source: std::io::Error::from_raw_os_error(e.code().0),
            })?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = pid;
            Ok(())
        }
    }

    /// Assign a raw Win32 process handle (`HANDLE`) to this Job Object.
    pub fn assign_raw_handle(&self, raw_handle: isize) -> Result<(), ExecError> {
        #[cfg(windows)]
        {
            let proc_handle = HANDLE(raw_handle as *mut c_void);
            // SAFETY: Caller provides an open process handle for the lifetime of this call.
            unsafe { AssignProcessToJobObject(self.handle, proc_handle) }.map_err(|e| {
                ExecError::Win32 {
                    op: "AssignProcessToJobObject(raw)",
                    source: std::io::Error::from_raw_os_error(e.code().0),
                }
            })
        }
        #[cfg(not(windows))]
        {
            let _ = raw_handle;
            Ok(())
        }
    }

    /// Terminate all processes inside this Job Object with `exit_code`.
    pub fn terminate(&self, exit_code: u32) -> Result<(), ExecError> {
        #[cfg(windows)]
        {
            // SAFETY: `self.handle` is a valid Job Object handle.
            unsafe { TerminateJobObject(self.handle, exit_code) }.map_err(|e| ExecError::Win32 {
                op: "TerminateJobObject",
                source: std::io::Error::from_raw_os_error(e.code().0),
            })
        }
        #[cfg(not(windows))]
        {
            let _ = exit_code;
            Ok(())
        }
    }

    /// Query peak memory, process counts, and CPU time from the Job Object.
    pub fn query_accounting(&self) -> Result<JobAccounting, ExecError> {
        #[cfg(windows)]
        {
            // SAFETY: Zero-initialized POD Win32 struct.
            let mut ext: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
            let mut returned = 0u32;
            // SAFETY: `self.handle` is valid and `ext` matches `JobObjectExtendedLimitInformation`.
            unsafe {
                QueryInformationJobObject(
                    self.handle,
                    JobObjectExtendedLimitInformation,
                    (&mut ext as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                    Some(&mut returned),
                )
            }
            .map_err(|e| ExecError::Win32 {
                op: "QueryInformationJobObject(ExtendedLimit)",
                source: std::io::Error::from_raw_os_error(e.code().0),
            })?;

            // SAFETY: Zero-initialized POD Win32 struct.
            let mut acct: JOBOBJECT_BASIC_AND_IO_ACCOUNTING_INFORMATION = unsafe { zeroed() };
            // SAFETY: `self.handle` is valid and `acct` matches `JobObjectBasicAndIoAccountingInformation`.
            unsafe {
                QueryInformationJobObject(
                    self.handle,
                    JobObjectBasicAndIoAccountingInformation,
                    (&mut acct as *mut JOBOBJECT_BASIC_AND_IO_ACCOUNTING_INFORMATION).cast(),
                    size_of::<JOBOBJECT_BASIC_AND_IO_ACCOUNTING_INFORMATION>() as u32,
                    Some(&mut returned),
                )
            }
            .map_err(|e| ExecError::Win32 {
                op: "QueryInformationJobObject(Accounting)",
                source: std::io::Error::from_raw_os_error(e.code().0),
            })?;

            // Win32 FILETIME ticks are 100-nanosecond intervals (10_000 per millisecond).
            let user_ms = (acct.BasicInfo.TotalUserTime as u64) / 10_000;
            let kernel_ms = (acct.BasicInfo.TotalKernelTime as u64) / 10_000;

            Ok(JobAccounting {
                peak_process_memory_bytes: ext.PeakProcessMemoryUsed as u64,
                peak_job_memory_bytes: ext.PeakJobMemoryUsed as u64,
                active_processes: acct.BasicInfo.ActiveProcesses,
                total_processes: acct.BasicInfo.TotalProcesses,
                user_time_ms: user_ms,
                kernel_time_ms: kernel_ms,
            })
        }
        #[cfg(not(windows))]
        {
            Ok(JobAccounting::default())
        }
    }
}

#[cfg(windows)]
impl Drop for SandboxJob {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            // SAFETY: `self.handle` is owned exclusively by `SandboxJob`.
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

/// RAII wrapper around a Win32 restricted primary token (`CreateRestrictedToken`).
#[derive(Debug)]
pub struct RestrictedTokenHandle {
    #[cfg(windows)]
    handle: HANDLE,
    pub integrity: IntegrityLevel,
}

unsafe impl Send for RestrictedTokenHandle {}
unsafe impl Sync for RestrictedTokenHandle {}

impl RestrictedTokenHandle {
    /// Derive a restricted token from the current process token and apply `integrity`.
    pub fn create(integrity: IntegrityLevel) -> Result<Self, ExecError> {
        #[cfg(windows)]
        {
            let mut source_token = HANDLE::default();
            // SAFETY: `GetCurrentProcess` returns a pseudo-handle.
            unsafe {
                OpenProcessToken(
                    GetCurrentProcess(),
                    TOKEN_DUPLICATE | TOKEN_ADJUST_DEFAULT | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY,
                    &mut source_token,
                )
            }
            .map_err(|e| ExecError::Win32 {
                op: "OpenProcessToken(restricted)",
                source: std::io::Error::from_raw_os_error(e.code().0),
            })?;

            let mut restricted = HANDLE::default();
            // SAFETY: `source_token` is valid; `DISABLE_MAX_PRIVILEGE` strips privileges.
            let cr_res = unsafe {
                CreateRestrictedToken(
                    source_token,
                    DISABLE_MAX_PRIVILEGE,
                    None,
                    None,
                    None,
                    &mut restricted,
                )
            };
            // SAFETY: Close `source_token` immediately after duplication.
            unsafe {
                let _ = CloseHandle(source_token);
            }
            cr_res.map_err(|e| ExecError::Win32 {
                op: "CreateRestrictedToken",
                source: std::io::Error::from_raw_os_error(e.code().0),
            })?;

            let wrapper = Self {
                handle: restricted,
                integrity,
            };

            if integrity == IntegrityLevel::Low {
                let low_sid_w = to_wide_null("S-1-16-4096");
                let mut low_sid = PSID::default();
                // SAFETY: `low_sid_w` is null-terminated; `low_sid` is freed with `LocalFree`.
                unsafe { ConvertStringSidToSidW(PCWSTR(low_sid_w.as_ptr()), &mut low_sid) }
                    .map_err(|e| ExecError::Win32 {
                        op: "ConvertStringSidToSidW(S-1-16-4096)",
                        source: std::io::Error::from_raw_os_error(e.code().0),
                    })?;

                let tml = TOKEN_MANDATORY_LABEL {
                    Label: SID_AND_ATTRIBUTES {
                        Sid: low_sid,
                        Attributes: SE_GROUP_INTEGRITY as u32,
                    },
                };
                // SAFETY: `wrapper.handle` and `low_sid` are valid for the duration of this call.
                let set_res = unsafe {
                    SetTokenInformation(
                        wrapper.handle,
                        TokenIntegrityLevel,
                        (&tml as *const TOKEN_MANDATORY_LABEL).cast(),
                        size_of::<TOKEN_MANDATORY_LABEL>() as u32,
                    )
                };
                if !low_sid.0.is_null() {
                    // SAFETY: `low_sid` was allocated by `ConvertStringSidToSidW`.
                    unsafe {
                        let _ = LocalFree(HLOCAL(low_sid.0));
                    }
                }
                set_res.map_err(|e| ExecError::Win32 {
                    op: "SetTokenInformation(TokenIntegrityLevel)",
                    source: std::io::Error::from_raw_os_error(e.code().0),
                })?;
            }

            // Touch `LUID` import cleanly on non-unused paths or keep minimal.
            let _ = size_of::<LUID>();
            Ok(wrapper)
        }
        #[cfg(not(windows))]
        {
            Ok(Self { integrity })
        }
    }

    #[cfg(windows)]
    pub fn raw_handle(&self) -> isize {
        self.handle.0 as isize
    }
}

#[cfg(windows)]
impl Drop for RestrictedTokenHandle {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            // SAFETY: `self.handle` is owned exclusively by `RestrictedTokenHandle`.
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

/// RAII wrapper around an alternate Win32 desktop (`CreateDesktopW`).
#[derive(Debug)]
pub struct AlternateDesktopHandle {
    #[cfg(windows)]
    hdesk: HDESK,
    pub desktop_name: String,
}

unsafe impl Send for AlternateDesktopHandle {}
unsafe impl Sync for AlternateDesktopHandle {}

impl AlternateDesktopHandle {
    /// Create a hidden/isolated desktop named `mesh_<sanitized_id>`.
    pub fn create(task_id: &TaskId) -> Result<Self, ExecError> {
        let safe_id = sanitize_task_id(&task_id.0)?;
        let desktop_name = format!("mesh_{safe_id}");
        #[cfg(windows)]
        {
            let wide_name = to_wide_null(&desktop_name);
            // `GENERIC_ALL` / standard desktop access mask `0x000F01FF`.
            const DESKTOP_ALL: u32 = 0x000F_01FF;
            // SAFETY: `wide_name` is null-terminated; created desktop is closed on `Drop`.
            let hdesk = unsafe {
                CreateDesktopW(
                    PCWSTR(wide_name.as_ptr()),
                    PCWSTR::null(),
                    None,
                    DESKTOP_CONTROL_FLAGS(0),
                    DESKTOP_ALL,
                    None,
                )
            }
            .map_err(|e| ExecError::Win32 {
                op: "CreateDesktopW",
                source: std::io::Error::from_raw_os_error(e.code().0),
            })?;
            Ok(Self {
                hdesk,
                desktop_name,
            })
        }
        #[cfg(not(windows))]
        {
            Ok(Self { desktop_name })
        }
    }
}

#[cfg(windows)]
impl Drop for AlternateDesktopHandle {
    fn drop(&mut self) {
        if !self.hdesk.is_invalid() {
            // SAFETY: `self.hdesk` was returned by `CreateDesktopW` and is owned by `self`.
            unsafe {
                let _ = CloseDesktop(self.hdesk);
            }
        }
    }
}

/// Combined sandbox context created per task execution.
#[derive(Debug)]
pub struct SandboxContext {
    pub jail: TaskJail,
    pub job: SandboxJob,
    pub restricted_token: Option<RestrictedTokenHandle>,
    pub alternate_desktop: Option<AlternateDesktopHandle>,
    pub firewall_rules: Vec<FirewallRuleSpec>,
}

impl SandboxContext {
    /// Provision directory jail, Job Object, optional restricted token, optional alternate desktop,
    /// and firewall rule specifications for `policy`.
    pub fn provision(policy: &SandboxPolicy, exe_path: Option<&Path>) -> Result<Self, ExecError> {
        let jail = TaskJail::create(&policy.staging_root, &policy.task_id, policy.apply_jail_acl)?;
        let job = SandboxJob::create(policy)?;

        let restricted_token = if policy.use_restricted_token {
            match RestrictedTokenHandle::create(policy.integrity_level) {
                Ok(tok) => Some(tok),
                Err(e) => {
                    warn!(error = %e, "restricted token creation failed; continuing with job limits");
                    None
                }
            }
        } else {
            None
        };

        let alternate_desktop = if policy.use_alternate_desktop {
            match AlternateDesktopHandle::create(&policy.task_id) {
                Ok(desk) => Some(desk),
                Err(e) => {
                    warn!(error = %e, "alternate desktop creation failed; continuing with job UI limits");
                    None
                }
            }
        } else {
            None
        };

        let firewall_rules = build_firewall_rules(
            &policy.task_id,
            exe_path,
            None,
            &policy.network_policy,
        );

        Ok(Self {
            jail,
            job,
            restricted_token,
            alternate_desktop,
            firewall_rules,
        })
    }

    /// Clean up the directory jail after the Job Object is terminated/closed.
    pub fn cleanup(&self) -> Result<(), ExecError> {
        let _ = self.job.terminate(1);
        self.jail.cleanup()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_jail_creates_isolates_acls_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let tid = TaskId("task-abc-123".into());
        let jail = TaskJail::create(dir.path(), &tid, true).unwrap();
        assert!(jail.work_dir.exists());
        assert!(jail.tmp_dir.exists());
        assert!(jail.out_dir.exists());

        let report = jail.verify_acl().unwrap();
        assert!(report.has_dacl, "expected DACL on jail");
        assert!(!report.allows_everyone, "DACL must not allow Everyone: {:?}", report.ace_sids);
        assert!(report.is_isolated, "expected isolated ACL: {:?}", report);

        jail.cleanup().unwrap();
        assert!(!jail.root_dir.exists());
    }

    #[test]
    fn sanitize_rejects_traversal() {
        assert!(sanitize_task_id("..").is_err());
        assert!(sanitize_task_id("").is_err());
        assert_eq!(sanitize_task_id("t1/../../bad").unwrap(), "t1_______bad");
    }

    #[test]
    fn sandbox_job_restricted_token_and_desktop_work_in_usermode() {
        let dir = tempfile::tempdir().unwrap();
        let policy = SandboxPolicy {
            mem_bytes: 512 * 1024 * 1024,
            commit_bytes: 512 * 1024 * 1024,
            cpu_rate_percent: 50.0,
            ..SandboxPolicy::strict(dir.path(), TaskId("job-test-1".into()))
        };
        let job = SandboxJob::create(&policy).unwrap();
        let acct = job.query_accounting().unwrap();
        assert_eq!(acct.active_processes, 0);

        let tok = RestrictedTokenHandle::create(IntegrityLevel::Low).unwrap();
        assert_eq!(tok.integrity, IntegrityLevel::Low);

        let desk = AlternateDesktopHandle::create(&TaskId("desk-test-1".into())).unwrap();
        assert!(desk.desktop_name.starts_with("mesh_"));
    }

    #[test]
    fn firewall_rules_default_deny_outbound() {
        let rules = build_firewall_rules(
            &TaskId("fw1".into()),
            Some(Path::new("C:\\mesh\\work\\tool.exe")),
            Some("S-1-5-21-1001"),
            &NetworkPolicy::DefaultDeny,
        );
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].direction, "outbound");
        assert_eq!(rules[0].action, "block");
    }
}
