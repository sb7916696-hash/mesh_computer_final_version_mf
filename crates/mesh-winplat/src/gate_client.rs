//! User-mode client and IOCTL ABI matching `drivers/mesh-gate/mesh-gate.h` (§6.11).
//!
//! When the kernel pre-launch gate driver (`mesh-gate.sys`) is not installed or
//! unreachable, `GateClient` automatically operates in fail-open mode, returning
//! `GateVerdict::Allow` within the 100 ms budget.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use thiserror::Error;
use tracing::{debug, warn};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, GENERIC_READ, GENERIC_WRITE, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;

use crate::to_wide_null;

/// Win32 device symlink exposed by `mesh-gate.sys`.
pub const MESH_GATE_DEVICE_PATH: &str = r"\\.\MeshGate";

/// Wire protocol version shared with `drivers/mesh-gate/mesh-gate.h`.
pub const MESH_GATE_PROTOCOL_VERSION: u32 = 1;

/// Default maximum time to wait on a user-mode gate decision before failing open.
pub const DEFAULT_GATE_TIMEOUT: Duration = Duration::from_millis(100);

/// Hard upper bound per specification §6.11 (never exceed 150 ms).
pub const HARD_CAP_GATE_TIMEOUT: Duration = Duration::from_millis(150);

const FILE_DEVICE_UNKNOWN: u32 = 0x0000_0022;
const METHOD_BUFFERED: u32 = 0;
const FILE_ANY_ACCESS: u32 = 0;

/// Equivalent to the WDK `CTL_CODE(DeviceType, Function, Method, Access)` macro.
pub const fn ctl_code(device_type: u32, function: u32, method: u32, access: u32) -> u32 {
    (device_type << 16) | (access << 14) | (function << 2) | method
}

pub const IOCTL_MESH_GATE_GET_VERSION: u32 =
    ctl_code(FILE_DEVICE_UNKNOWN, 0x800, METHOD_BUFFERED, FILE_ANY_ACCESS);
pub const IOCTL_MESH_GATE_GET_PENDING_EVENT: u32 =
    ctl_code(FILE_DEVICE_UNKNOWN, 0x801, METHOD_BUFFERED, FILE_ANY_ACCESS);
pub const IOCTL_MESH_GATE_POST_VERDICT: u32 =
    ctl_code(FILE_DEVICE_UNKNOWN, 0x802, METHOD_BUFFERED, FILE_ANY_ACCESS);
pub const IOCTL_MESH_GATE_SET_CACHE_ENTRY: u32 =
    ctl_code(FILE_DEVICE_UNKNOWN, 0x803, METHOD_BUFFERED, FILE_ANY_ACCESS);
pub const IOCTL_MESH_GATE_CLEAR_CACHE: u32 =
    ctl_code(FILE_DEVICE_UNKNOWN, 0x804, METHOD_BUFFERED, FILE_ANY_ACCESS);
pub const IOCTL_MESH_GATE_SET_SAFE_MODE: u32 =
    ctl_code(FILE_DEVICE_UNKNOWN, 0x805, METHOD_BUFFERED, FILE_ANY_ACCESS);

#[derive(Debug, Error)]
pub enum GateError {
    #[error("Win32 DeviceIoControl failed: {0}")]
    Ioctl(String),
    #[error("gate protocol version mismatch: driver={driver}, client={client}")]
    VersionMismatch { driver: u32, client: u32 },
}

/// Verdict returned by the gate service / cached in kernel.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateVerdict {
    Allow = 0,
    AllowFrozen = 1,
    Deny = 2,
}

impl GateVerdict {
    pub fn from_raw(raw: u32) -> Self {
        match raw {
            1 => Self::AllowFrozen,
            2 => Self::Deny,
            _ => Self::Allow,
        }
    }
}

/// Binary cache key matching `(image_file_id, file_size, last_write_time)` in `mesh-gate.h`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct GateCacheKey {
    pub image_file_id: u64,
    pub image_size: u64,
    pub last_write_time: i64,
}

/// Process launch notification passed from `mesh-gate.sys` via `IOCTL_MESH_GATE_GET_PENDING_EVENT`.
#[repr(C)]
#[derive(Debug, Clone)]
pub struct GateProcessEvent {
    pub request_id: u64,
    pub pid: u32,
    pub ppid: u32,
    pub creator_pid: u32,
    pub session_id: u32,
    pub elevation: u32,
    pub _reserved: u32,
    pub cache_key: GateCacheKey,
    pub image_path: [u16; 260],
    pub command_line: [u16; 512],
}

impl Default for GateProcessEvent {
    fn default() -> Self {
        Self {
            request_id: 0,
            pid: 0,
            ppid: 0,
            creator_pid: 0,
            session_id: 0,
            elevation: 0,
            _reserved: 0,
            cache_key: GateCacheKey::default(),
            image_path: [0u16; 260],
            command_line: [0u16; 512],
        }
    }
}

/// Verdict payload posted back via `IOCTL_MESH_GATE_POST_VERDICT`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct GateVerdictResponse {
    pub request_id: u64,
    pub verdict: u32,
    pub deny_ntstatus: i32,
    pub cache_ttl_ms: u32,
    pub _reserved: u32,
}

/// Cache entry update pushed via `IOCTL_MESH_GATE_SET_CACHE_ENTRY`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct GateCacheEntry {
    pub key: GateCacheKey,
    pub verdict: u32,
    pub ttl_ms: u32,
}

#[derive(Debug, Clone, Copy)]
struct CachedVerdict {
    verdict: GateVerdict,
    expires_at: Instant,
}

/// Thread-safe TTL verdict cache mirrored between kernel and user mode.
#[derive(Debug, Default)]
pub struct VerdictCache {
    entries: Mutex<HashMap<GateCacheKey, CachedVerdict>>,
}

impl VerdictCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, key: GateCacheKey, verdict: GateVerdict, ttl: Duration) {
        if let Ok(mut guard) = self.entries.lock() {
            guard.insert(
                key,
                CachedVerdict {
                    verdict,
                    expires_at: Instant::now() + ttl,
                },
            );
        }
    }

    pub fn get(&self, key: &GateCacheKey) -> Option<GateVerdict> {
        let mut guard = self.entries.lock().ok()?;
        let entry = guard.get(key).copied()?;
        if Instant::now() <= entry.expires_at {
            Some(entry.verdict)
        } else {
            guard.remove(key);
            None
        }
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.entries.lock() {
            guard.clear();
        }
    }

    pub fn len(&self) -> usize {
        self.entries.lock().map(|g| g.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Client handle to `\\.\MeshGate`, with automatic 100 ms fail-open fallback when absent.
pub struct GateClient {
    handle: Option<HANDLE>,
    cache: Arc<VerdictCache>,
    safe_mode: Mutex<bool>,
}

// SAFETY: Win32 device `HANDLE` is thread-safe for synchronous/overlapped IOCTLs and
// `safe_mode` / `cache` are synchronized via `Mutex`.
unsafe impl Send for GateClient {}
// SAFETY: Shared access only invokes thread-safe Win32 IOCTLs or mutex-guarded state.
unsafe impl Sync for GateClient {}

impl Drop for GateClient {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            if !handle.is_invalid() && handle != INVALID_HANDLE_VALUE {
                // SAFETY: `handle` is owned by this `GateClient` from `CreateFileW`.
                unsafe {
                    let _ = CloseHandle(handle);
                }
            }
        }
    }
}

impl GateClient {
    /// Connects to `\\.\MeshGate`. When the kernel driver is absent, returns a
    /// fail-open client (`is_driver_present() == false`) rather than an error.
    pub fn connect_or_absent() -> Result<Self, GateError> {
        let wide = to_wide_null(MESH_GATE_DEVICE_PATH);
        // SAFETY: `wide` is null-terminated UTF-16 device path; `CreateFileW` opens
        // an existing device object or fails with `ERROR_FILE_NOT_FOUND` / `ERROR_PATH_NOT_FOUND`.
        let res = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        };

        let handle = match res {
            Ok(h) if !h.is_invalid() && h != INVALID_HANDLE_VALUE => Some(h),
            Ok(_) => None,
            Err(err) => {
                let code = err.code().0 as u32;
                let not_found =
                    code == 0x8007_0000 | ERROR_FILE_NOT_FOUND.0
                        || code == 0x8007_0000 | ERROR_PATH_NOT_FOUND.0;
                if not_found {
                    debug!("mesh-gate kernel driver not present; using fail-open fallback");
                    None
                } else {
                    warn!(error = %err, "mesh-gate device open failed; falling back to fail-open");
                    None
                }
            }
        };

        let client = Self {
            handle,
            cache: Arc::new(VerdictCache::new()),
            safe_mode: Mutex::new(false),
        };

        if client.handle.is_some() {
            let ver = client.query_driver_version()?;
            if ver != MESH_GATE_PROTOCOL_VERSION {
                return Err(GateError::VersionMismatch {
                    driver: ver,
                    client: MESH_GATE_PROTOCOL_VERSION,
                });
            }
        }

        Ok(client)
    }

    /// Creates an explicitly disconnected fail-open client (useful when driver is disabled).
    pub fn absent_fallback() -> Self {
        Self {
            handle: None,
            cache: Arc::new(VerdictCache::new()),
            safe_mode: Mutex::new(false),
        }
    }

    pub fn is_driver_present(&self) -> bool {
        self.handle.is_some()
    }

    pub fn cache(&self) -> &VerdictCache {
        &self.cache
    }

    /// Toggles safe mode locally and in the kernel driver (if loaded).
    pub fn set_safe_mode(&self, enabled: bool) -> Result<(), GateError> {
        if let Ok(mut guard) = self.safe_mode.lock() {
            *guard = enabled;
        }
        if let Some(handle) = self.handle {
            let flag: u32 = u32::from(enabled);
            let mut bytes_ret = 0u32;
            // SAFETY: `handle` is an open `\\.\MeshGate` device handle and `flag` matches 4-byte input ABI.
            unsafe {
                DeviceIoControl(
                    handle,
                    IOCTL_MESH_GATE_SET_SAFE_MODE,
                    Some(&flag as *const u32 as *const _),
                    std::mem::size_of::<u32>() as u32,
                    None,
                    0,
                    Some(&mut bytes_ret),
                    None,
                )
            }
            .map_err(|e| GateError::Ioctl(format!("IOCTL_MESH_GATE_SET_SAFE_MODE: {e}")))?;
        }
        Ok(())
    }

    pub fn is_safe_mode(&self) -> bool {
        self.safe_mode.lock().map(|g| *g).unwrap_or(true)
    }

    /// Queries the driver's ABI version via `IOCTL_MESH_GATE_GET_VERSION`.
    pub fn query_driver_version(&self) -> Result<u32, GateError> {
        let Some(handle) = self.handle else {
            return Ok(MESH_GATE_PROTOCOL_VERSION);
        };
        let mut version = 0u32;
        let mut bytes_ret = 0u32;
        // SAFETY: `handle` is open and `version` is a 4-byte writable output buffer.
        unsafe {
            DeviceIoControl(
                handle,
                IOCTL_MESH_GATE_GET_VERSION,
                None,
                0,
                Some(&mut version as *mut u32 as *mut _),
                std::mem::size_of::<u32>() as u32,
                Some(&mut bytes_ret),
                None,
            )
        }
        .map_err(|e| GateError::Ioctl(format!("IOCTL_MESH_GATE_GET_VERSION: {e}")))?;
        Ok(version)
    }

    /// Pushes a cached verdict entry into the user-mode cache and (if loaded) kernel cache.
    pub fn set_cache_entry(
        &self,
        key: GateCacheKey,
        verdict: GateVerdict,
        ttl: Duration,
    ) -> Result<(), GateError> {
        self.cache.insert(key, verdict, ttl);
        if let Some(handle) = self.handle {
            let entry = GateCacheEntry {
                key,
                verdict: verdict as u32,
                ttl_ms: ttl.as_millis().min(u32::MAX as u128) as u32,
            };
            let mut bytes_ret = 0u32;
            // SAFETY: `handle` is open and `entry` is `#[repr(C)]` matching `mesh-gate.h`.
            unsafe {
                DeviceIoControl(
                    handle,
                    IOCTL_MESH_GATE_SET_CACHE_ENTRY,
                    Some(&entry as *const GateCacheEntry as *const _),
                    std::mem::size_of::<GateCacheEntry>() as u32,
                    None,
                    0,
                    Some(&mut bytes_ret),
                    None,
                )
            }
            .map_err(|e| GateError::Ioctl(format!("IOCTL_MESH_GATE_SET_CACHE_ENTRY: {e}")))?;
        }
        Ok(())
    }

    /// Evaluates a gate verdict with a bounded timeout (default 100 ms, capped at 150 ms).
    /// Fails open (`GateVerdict::Allow`) if safe mode is active, the driver is absent
    /// (unless `evaluate_when_absent` is used in user-mode tests), or the resolver exceeds timeout.
    pub fn decide_or_fail_open<F>(
        &self,
        key: &GateCacheKey,
        timeout: Duration,
        resolver: F,
    ) -> GateVerdict
    where
        F: FnOnce() -> GateVerdict + Send + 'static,
    {
        if self.is_safe_mode() {
            return GateVerdict::Allow;
        }
        if let Some(hit) = self.cache.get(key) {
            return hit;
        }
        if !self.is_driver_present() {
            return GateVerdict::Allow;
        }
        self.resolve_with_timeout(timeout, resolver)
    }

    /// Evaluates a verdict resolver with a strict bounded wait (<= 150 ms, defaulting to 100 ms),
    /// returning `GateVerdict::Allow` if the resolver does not finish in time.
    pub fn resolve_with_timeout<F>(&self, timeout: Duration, resolver: F) -> GateVerdict
    where
        F: FnOnce() -> GateVerdict + Send + 'static,
    {
        let bounded = timeout.min(HARD_CAP_GATE_TIMEOUT);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let v = resolver();
            let _ = tx.send(v);
        });
        match rx.recv_timeout(bounded) {
            Ok(v) => v,
            Err(_) => {
                warn!(
                    timeout_ms = bounded.as_millis() as u64,
                    "gate verdict timed out; failing open (Allow)"
                );
                GateVerdict::Allow
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_abi_layout_and_codes() {
        assert_eq!(std::mem::size_of::<GateCacheKey>(), 24);
        assert_eq!(std::mem::size_of::<GateVerdictResponse>(), 24);
        assert_eq!(std::mem::size_of::<GateCacheEntry>(), 32);
        assert_eq!(
            IOCTL_MESH_GATE_GET_VERSION,
            ctl_code(0x22, 0x800, 0, 0)
        );
        assert_ne!(IOCTL_MESH_GATE_GET_PENDING_EVENT, IOCTL_MESH_GATE_POST_VERDICT);
    }

    #[test]
    fn verdict_cache_hit_and_expiry() {
        let cache = VerdictCache::new();
        let key = GateCacheKey {
            image_file_id: 42,
            image_size: 1024,
            last_write_time: 9999,
        };
        cache.insert(key, GateVerdict::AllowFrozen, Duration::from_millis(80));
        assert_eq!(cache.get(&key), Some(GateVerdict::AllowFrozen));
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(cache.get(&key), None);
    }

    #[test]
    fn connect_when_driver_absent_fails_open() {
        let client = GateClient::connect_or_absent().expect("connect_or_absent should succeed");
        // On a normal dev host without mesh-gate.sys loaded, driver is absent and fail-open.
        let key = GateCacheKey::default();
        let verdict = client.decide_or_fail_open(&key, DEFAULT_GATE_TIMEOUT, || GateVerdict::Deny);
        if !client.is_driver_present() {
            assert_eq!(verdict, GateVerdict::Allow);
        }
    }

    #[test]
    fn slow_resolver_fails_open_within_100ms_budget() {
        let client = GateClient::absent_fallback();
        let start = Instant::now();
        let verdict = client.resolve_with_timeout(DEFAULT_GATE_TIMEOUT, || {
            std::thread::sleep(Duration::from_millis(400));
            GateVerdict::Deny
        });
        let elapsed = start.elapsed();
        assert_eq!(verdict, GateVerdict::Allow);
        assert!(
            elapsed < Duration::from_millis(200),
            "fail-open wait took too long: {elapsed:?}"
        );
    }
}
