//! Platform adapters for Mesh-Compute.

pub mod notify;
pub mod service;

use mesh_types::PlatformInfo;
use std::process::{Child, Command};
use sysinfo::{Pid, System};
use thiserror::Error;
use tracing::info;

#[derive(Debug, Error)]
pub enum PlatformError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("process not found: {0}")]
    ProcessNotFound(u32),
}

pub trait PlatformAdapter: Send + Sync {
    fn get_hostname(&self) -> String;
    fn get_os_name(&self) -> String;
    fn get_os_version(&self) -> String;
    fn get_arch(&self) -> String;
}

/// Default adapter using sysinfo/std.
pub struct DefaultPlatformAdapter;

impl PlatformAdapter for DefaultPlatformAdapter {
    fn get_hostname(&self) -> String {
        System::host_name().unwrap_or_else(|| "unknown".to_string())
    }
    fn get_os_name(&self) -> String {
        std::env::consts::OS.to_string()
    }
    fn get_os_version(&self) -> String {
        System::os_version().unwrap_or_else(|| "unknown".to_string())
    }
    fn get_arch(&self) -> String {
        std::env::consts::ARCH.to_string()
    }
}

pub fn get_platform_info() -> PlatformInfo {
    let adapter = DefaultPlatformAdapter;
    PlatformInfo {
        os_name: adapter.get_os_name(),
        os_version: adapter.get_os_version(),
        architecture: adapter.get_arch(),
        hostname: adapter.get_hostname(),
    }
}

// Process management

pub fn spawn_daemon(program: &str, args: &[&str]) -> Result<Child, PlatformError> {
    info!(program, ?args, "spawning daemon");
    let child = Command::new(program).args(args).spawn()?;
    Ok(child)
}

pub fn kill_process(pid: u32) -> Result<(), PlatformError> {
    let mut sys = System::new_all();
    sys.refresh_all();
    let spid = Pid::from_u32(pid);
    if sys.process(spid).is_none() {
        return Err(PlatformError::ProcessNotFound(pid));
    }
    // Use taskkill on windows, kill elsewhere
    #[cfg(target_os = "windows")]
    {
        Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .status()?;
    }
    #[cfg(not(target_os = "windows"))]
    {
        unsafe {
            libc_kill(pid);
        }
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn libc_kill(pid: u32) {
    // Use std process kill via sysinfo? Fallback: kill command
    let _ = Command::new("kill").arg(pid.to_string()).status();
}

pub fn is_process_running(pid: u32) -> bool {
    let mut sys = System::new_all();
    sys.refresh_all();
    sys.process(Pid::from_u32(pid)).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostname_nonempty() {
        let a = DefaultPlatformAdapter;
        assert!(!a.get_hostname().is_empty());
    }

    #[test]
    fn os_name_known() {
        let a = DefaultPlatformAdapter;
        let os = a.get_os_name();
        assert!(os == "windows" || os == "linux" || os == "macos");
    }

    #[test]
    fn platform_info() {
        let info = get_platform_info();
        assert!(!info.os_name.is_empty());
        assert!(!info.architecture.is_empty());
    }

    #[test]
    fn is_process_running_self() {
        // current process pid
        let pid = std::process::id();
        assert!(is_process_running(pid));
    }
}