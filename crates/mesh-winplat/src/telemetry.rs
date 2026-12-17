//! Native Windows telemetry using Win32, PDH, DXGI, and optional dynamic NVML.
//!
//! Zero PowerShell / external subprocess invocations.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Mutex;

use mesh_types::v2::{ContributionMode, CpuAd, GpuAd, MemAd, OwnerAd, PowerAd};
use thiserror::Error;
use tracing::{debug, trace, warn};
use windows::core::{PCSTR, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, FreeLibrary, HANDLE, HMODULE, HWND, LUID};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Memory::{
    CreateMemoryResourceNotification, LowMemoryResourceNotification,
    QueryMemoryResourceNotification,
};
use windows::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
    PdhGetFormattedCounterValue, PdhOpenQueryW, PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA,
    PDH_FMT_COUNTERVALUE, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_MORE_DATA, PDH_NO_DATA,
};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::ProcessStatus::{
    GetPerformanceInfo, GetProcessMemoryInfo, PERFORMANCE_INFORMATION, PROCESS_MEMORY_COUNTERS,
};
use windows::Win32::System::SystemInformation::{
    GetSystemInfo, GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX, SYSTEM_INFO,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUNS_BUSY, QUNS_NOT_PRESENT, QUNS_PRESENTATION_MODE,
    QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use crate::{from_wide_slice, to_wide_null};

/// PDH success return code (`ERROR_SUCCESS`).
const PDH_SUCCESS: u32 = 0;

#[derive(Debug, Error)]
pub enum TelemetryError {
    #[error("Win32 memory query failed: {0}")]
    MemoryQuery(String),
    #[error("PDH operation `{op}` failed with status 0x{code:08x}")]
    Pdh { op: &'static str, code: u32 },
    #[error("DXGI enumeration failed: {0}")]
    Dxgi(String),
    #[error("power/owner query failed: {0}")]
    PowerOwner(String),
}

/// Physical memory, commit charge, and low-memory notification state.
#[derive(Debug, Clone, Default)]
pub struct MemoryTelemetry {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub commit_used_bytes: u64,
    pub commit_limit_bytes: u64,
    pub low_memory_pressure: bool,
}

/// CPU utilization and thermal throttling proxy.
#[derive(Debug, Clone, Default)]
pub struct CpuTelemetry {
    pub logical_cores: u32,
    pub utility_percent: f32,
    pub perf_percent_of_max: f32,
    pub used_fallback_counter: bool,
    pub awaiting_second_sample: bool,
}

/// Optional NVIDIA NVML metrics (present only when `nvml.dll` is installed).
#[derive(Debug, Clone, Default)]
pub struct NvmlDeviceMetrics {
    pub index: u32,
    pub name: String,
    pub vram_total_bytes: u64,
    pub vram_used_bytes: u64,
    pub vram_free_bytes: u64,
    pub temp_c: Option<u32>,
    pub graphics_clock_mhz: Option<u32>,
    pub power_mw: Option<u32>,
    pub gpu_util_percent: Option<u32>,
}

/// DXGI + PDH (+ optional NVML) telemetry for a single GPU adapter.
#[derive(Debug, Clone, Default)]
pub struct GpuTelemetry {
    pub luid: String,
    pub name: String,
    pub vendor_id: u32,
    pub device_id: u32,
    pub is_software: bool,
    pub vram_total_bytes: u64,
    pub vram_used_bytes: u64,
    pub engine_util_percent: f32,
    pub engine_utilization_by_type: HashMap<String, f32>,
    pub nvml: Option<NvmlDeviceMetrics>,
}

/// Combined power + interactive owner activity telemetry.
#[derive(Debug, Clone, Default)]
pub struct PowerOwnerTelemetry {
    pub on_battery: bool,
    pub charging: bool,
    pub battery_percent: Option<u8>,
    pub battery_saver: bool,
    pub idle_secs: u64,
    pub fullscreen: bool,
    pub locked_or_absent: bool,
}

/// Full local node hardware/owner telemetry snapshot.
#[derive(Debug, Clone, Default)]
pub struct TelemetrySnapshot {
    pub cpu: CpuTelemetry,
    pub memory: MemoryTelemetry,
    pub gpus: Vec<GpuTelemetry>,
    pub process_vram_bytes: HashMap<u32, u64>,
    pub power_owner: PowerOwnerTelemetry,
    pub foreground_working_set_bytes: u64,
}

impl TelemetrySnapshot {
    pub fn to_cpu_ad(&self) -> CpuAd {
        CpuAd {
            logical_cores: self.cpu.logical_cores,
            utility_percent: self.cpu.utility_percent,
            perf_percent_of_max: self.cpu.perf_percent_of_max,
        }
    }

    pub fn to_mem_ad(&self) -> MemAd {
        MemAd {
            total_bytes: self.memory.total_bytes,
            available_bytes: self.memory.available_bytes,
            commit_used_bytes: self.memory.commit_used_bytes,
            commit_limit_bytes: self.memory.commit_limit_bytes,
        }
    }

    pub fn to_gpu_ads(&self) -> Vec<GpuAd> {
        self.gpus
            .iter()
            .filter(|g| !g.is_software)
            .map(|g| GpuAd {
                luid: g.luid.clone(),
                name: g.name.clone(),
                vram_total_bytes: g.vram_total_bytes,
                vram_used_bytes: g.vram_used_bytes,
                engine_util_percent: g.engine_util_percent,
                encoders: Vec::new(),
                compute_capability: None,
            })
            .collect()
    }

    pub fn to_power_ad(&self) -> PowerAd {
        let plan = if self.power_owner.battery_saver {
            "battery_saver"
        } else if self.power_owner.on_battery {
            "balanced_battery"
        } else {
            "ac_power"
        };
        PowerAd {
            on_battery: self.power_owner.on_battery,
            plan: plan.to_string(),
        }
    }

    pub fn to_owner_ad(
        &self,
        contribution_mode: ContributionMode,
        allow_stream_sessions: bool,
    ) -> OwnerAd {
        OwnerAd {
            idle_secs: self.power_owner.idle_secs,
            fullscreen: self.power_owner.fullscreen,
            locked: self.power_owner.locked_or_absent,
            contribution_mode,
            allow_stream_sessions,
        }
    }
}

/// Computes the adaptive memory reserve per spec §6.3:
/// `effective_reserve = max(user_reserve, os_baseline + fg_working_set / 2)`.
pub fn adaptive_reserve_bytes(user_reserve: u64, os_baseline: u64, fg_working_set: u64) -> u64 {
    user_reserve.max(os_baseline.saturating_add(fg_working_set / 2))
}

/// Returns the working set size in bytes of the current foreground window's process,
/// or `0` if there is no foreground window or the process cannot be queried.
pub fn foreground_working_set_bytes() -> u64 {
    // SAFETY: `GetForegroundWindow` takes no pointers and returns null HWND if none.
    let hwnd: HWND = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return 0;
    }

    let mut pid: u32 = 0;
    // SAFETY: `hwnd` was just returned by `GetForegroundWindow` and `pid` is a valid stack mut u32.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 {
        return 0;
    }

    // SAFETY: `OpenProcess` with `PROCESS_QUERY_LIMITED_INFORMATION` is read-only and safe.
    let Ok(proc_handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return 0;
    };

    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: `proc_handle` is a valid process handle and `counters` is initialized with `cb`.
    let res = unsafe {
        GetProcessMemoryInfo(
            proc_handle,
            &mut counters,
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
    };
    // SAFETY: `proc_handle` is an owned valid HANDLE from `OpenProcess`.
    unsafe {
        let _ = CloseHandle(proc_handle);
    }

    if res.is_ok() {
        counters.WorkingSetSize as u64
    } else {
        0
    }
}

/// Queries physical RAM (`GlobalMemoryStatusEx`), commit charge (`GetPerformanceInfo`),
/// and optionally checks a `LowMemoryResourceNotification` handle.
pub fn sample_memory(low_mem_handle: Option<HANDLE>) -> Result<MemoryTelemetry, TelemetryError> {
    let mut mem_status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `mem_status` has `dwLength` initialized to `size_of::<MEMORYSTATUSEX>()`.
    unsafe { GlobalMemoryStatusEx(&mut mem_status) }
        .map_err(|e| TelemetryError::MemoryQuery(format!("GlobalMemoryStatusEx: {e}")))?;

    let mut perf = PERFORMANCE_INFORMATION {
        cb: std::mem::size_of::<PERFORMANCE_INFORMATION>() as u32,
        ..Default::default()
    };
    // SAFETY: `perf` has `cb` initialized to `size_of::<PERFORMANCE_INFORMATION>()`.
    unsafe {
        GetPerformanceInfo(
            &mut perf,
            std::mem::size_of::<PERFORMANCE_INFORMATION>() as u32,
        )
    }
    .map_err(|e| TelemetryError::MemoryQuery(format!("GetPerformanceInfo: {e}")))?;

    let page_size = perf.PageSize as u64;
    let commit_used_bytes = (perf.CommitTotal as u64).saturating_mul(page_size);
    let commit_limit_bytes = (perf.CommitLimit as u64).saturating_mul(page_size);

    let mut low_memory_pressure = false;
    if let Some(handle) = low_mem_handle {
        if !handle.is_invalid() {
            let mut signalled = windows::Win32::Foundation::BOOL(0);
            // SAFETY: `handle` was created by `CreateMemoryResourceNotification` and `signalled` is valid.
            if unsafe { QueryMemoryResourceNotification(handle, &mut signalled) }.is_ok() {
                low_memory_pressure = signalled.as_bool();
            }
        }
    }

    Ok(MemoryTelemetry {
        total_bytes: mem_status.ullTotalPhys,
        available_bytes: mem_status.ullAvailPhys,
        commit_used_bytes,
        commit_limit_bytes,
        low_memory_pressure,
    })
}

/// Enumerates DXGI hardware/software adapters (`CreateDXGIFactory1`).
pub fn enumerate_dxgi_adapters() -> Result<Vec<GpuTelemetry>, TelemetryError> {
    // SAFETY: `CreateDXGIFactory1` returns an owning COM pointer to `IDXGIFactory1`.
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }
        .map_err(|e| TelemetryError::Dxgi(format!("CreateDXGIFactory1: {e}")))?;

    let mut out = Vec::new();
    let mut idx = 0u32;
    loop {
        // SAFETY: `EnumAdapters1` returns `DXGI_ERROR_NOT_FOUND` once `idx` exceeds adapter count.
        let adapter: IDXGIAdapter1 = match unsafe { factory.EnumAdapters1(idx) } {
            Ok(a) => a,
            Err(_) => break,
        };
        idx += 1;

        // SAFETY: `GetDesc1` populates a valid `DXGI_ADAPTER_DESC1` struct.
        if let Ok(desc) = unsafe { adapter.GetDesc1() } {
            let luid = format_luid(desc.AdapterLuid);
            let name = from_wide_slice(&desc.Description).trim().to_string();
            let is_software = (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0;
            out.push(GpuTelemetry {
                luid,
                name,
                vendor_id: desc.VendorId,
                device_id: desc.DeviceId,
                is_software,
                vram_total_bytes: desc.DedicatedVideoMemory as u64,
                vram_used_bytes: 0,
                engine_util_percent: 0.0,
                engine_utilization_by_type: HashMap::new(),
                nvml: None,
            });
        }
    }
    Ok(out)
}

/// Formats a Win32 `LUID` into the lowercase hex string matched against PDH GPU instances.
pub fn format_luid(luid: LUID) -> String {
    format!("0x{:08x}_0x{:08x}", luid.HighPart as u32, luid.LowPart)
}

/// Samples power status, user idle time, and fullscreen/presentation notification state.
pub fn sample_power_and_owner() -> Result<PowerOwnerTelemetry, TelemetryError> {
    let mut sps = SYSTEM_POWER_STATUS::default();
    // SAFETY: `sps` is stack-allocated and valid for `GetSystemPowerStatus`.
    unsafe { GetSystemPowerStatus(&mut sps) }
        .map_err(|e| TelemetryError::PowerOwner(format!("GetSystemPowerStatus: {e}")))?;

    let on_battery = sps.ACLineStatus == 0;
    let charging = (sps.BatteryFlag & 8) != 0;
    let battery_percent = if sps.BatteryLifePercent <= 100 {
        Some(sps.BatteryLifePercent)
    } else {
        None
    };
    let battery_saver = (sps.SystemStatusFlag & 1) != 0;

    let mut lii = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: `lii` has `cbSize` set to `size_of::<LASTINPUTINFO>()`.
    let has_input = unsafe { GetLastInputInfo(&mut lii) }.as_bool();
    let idle_secs = if has_input {
        // SAFETY: `GetTickCount64` has no preconditions.
        let now_ms = unsafe { GetTickCount64() } as u32;
        (now_ms.wrapping_sub(lii.dwTime) / 1000) as u64
    } else {
        0
    };

    let (fullscreen, locked_or_absent) =
        // SAFETY: `SHQueryUserNotificationState` writes into a local enum out-pointer.
        match unsafe { SHQueryUserNotificationState() } {
            Ok(state) => {
                let fs = state == QUNS_RUNNING_D3D_FULL_SCREEN
                    || state == QUNS_PRESENTATION_MODE
                    || state == QUNS_BUSY;
                let absent = state == QUNS_NOT_PRESENT;
                (fs, absent)
            }
            Err(e) => {
                trace!(error = %e, "SHQueryUserNotificationState unavailable in current context");
                (false, false)
            }
        };

    Ok(PowerOwnerTelemetry {
        on_battery,
        charging,
        battery_percent,
        battery_saver,
        idle_secs,
        fullscreen,
        locked_or_absent,
    })
}

/// Optional dynamic NVML loader (`nvml.dll`). Absent on non-NVIDIA systems is normal.
pub struct NvmlHandle {
    module: HMODULE,
    init_v2: unsafe extern "C" fn() -> i32,
    shutdown: unsafe extern "C" fn() -> i32,
    device_get_count_v2: unsafe extern "C" fn(*mut u32) -> i32,
    device_get_handle_by_index_v2: unsafe extern "C" fn(u32, *mut *mut c_void) -> i32,
    device_get_name: Option<unsafe extern "C" fn(*mut c_void, *mut u8, u32) -> i32>,
    device_get_memory_info: Option<unsafe extern "C" fn(*mut c_void, *mut NvmlMemory) -> i32>,
    device_get_temperature: Option<unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32>,
    device_get_clock_info: Option<unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32>,
    device_get_power_usage: Option<unsafe extern "C" fn(*mut c_void, *mut u32) -> i32>,
    device_get_utilization_rates:
        Option<unsafe extern "C" fn(*mut c_void, *mut NvmlUtilization) -> i32>,
}

// SAFETY: `NvmlHandle` stores an `HMODULE` and C function pointers from `nvml.dll`,
// whose APIs are thread-safe after `nvmlInit_v2`.
unsafe impl Send for NvmlHandle {}
// SAFETY: `NvmlHandle` only performs read-only NVML queries once initialized.
unsafe impl Sync for NvmlHandle {}

#[repr(C)]
#[derive(Default)]
struct NvmlMemory {
    total: u64,
    free: u64,
    used: u64,
}

#[repr(C)]
#[derive(Default)]
struct NvmlUtilization {
    gpu: u32,
    memory: u32,
}

impl NvmlHandle {
    /// Attempts to dynamically load `nvml.dll` from standard system search paths.
    /// Returns `None` cleanly if NVML is absent.
    pub fn try_load() -> Option<Self> {
        let candidates = [
            "nvml.dll",
            r"C:\Windows\System32\nvml.dll",
            r"C:\Program Files\NVIDIA Corporation\NVSMI\nvml.dll",
        ];

        let mut loaded_module = None;
        for path in candidates {
            let wide = to_wide_null(path);
            // SAFETY: `wide` is a null-terminated UTF-16 path. If missing, `LoadLibraryW` returns Err.
            if let Ok(module) = unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) } {
                loaded_module = Some(module);
                break;
            }
        }
        let module = loaded_module?;

        unsafe fn load_sym<T>(module: HMODULE, name: &'static [u8]) -> Option<T> {
            let proc = GetProcAddress(module, PCSTR(name.as_ptr()))?;
            Some(std::mem::transmute_copy(&proc))
        }

        // SAFETY: `module` is a valid loaded `nvml.dll` HMODULE; all symbol strings are
        // null-terminated and match NVIDIA's documented C ABI in `nvml.h`.
        let handle = unsafe {
            let Some(init_v2) =
                load_sym::<unsafe extern "C" fn() -> i32>(module, b"nvmlInit_v2\0")
            else {
                let _ = FreeLibrary(module);
                return None;
            };
            let Some(shutdown) =
                load_sym::<unsafe extern "C" fn() -> i32>(module, b"nvmlShutdown\0")
            else {
                let _ = FreeLibrary(module);
                return None;
            };
            let Some(device_get_count_v2) =
                load_sym::<unsafe extern "C" fn(*mut u32) -> i32>(module, b"nvmlDeviceGetCount_v2\0")
            else {
                let _ = FreeLibrary(module);
                return None;
            };
            let Some(device_get_handle_by_index_v2) =
                load_sym::<unsafe extern "C" fn(u32, *mut *mut c_void) -> i32>(
                    module,
                    b"nvmlDeviceGetHandleByIndex_v2\0",
                )
            else {
                let _ = FreeLibrary(module);
                return None;
            };

            if init_v2() != 0 {
                let _ = FreeLibrary(module);
                return None;
            }

            Self {
                module,
                init_v2,
                shutdown,
                device_get_count_v2,
                device_get_handle_by_index_v2,
                device_get_name: load_sym(module, b"nvmlDeviceGetName\0"),
                device_get_memory_info: load_sym(module, b"nvmlDeviceGetMemoryInfo\0"),
                device_get_temperature: load_sym(module, b"nvmlDeviceGetTemperature\0"),
                device_get_clock_info: load_sym(module, b"nvmlDeviceGetClockInfo\0"),
                device_get_power_usage: load_sym(module, b"nvmlDeviceGetPowerUsage\0"),
                device_get_utilization_rates: load_sym(module, b"nvmlDeviceGetUtilizationRates\0"),
            }
        };
        let _ = handle.init_v2;
        Some(handle)
    }

    /// Queries all NVML devices currently visible.
    pub fn query_devices(&self) -> Vec<NvmlDeviceMetrics> {
        let mut count = 0u32;
        // SAFETY: `self.device_get_count_v2` was loaded from initialized `nvml.dll`.
        if unsafe { (self.device_get_count_v2)(&mut count) } != 0 {
            return Vec::new();
        }

        let mut out = Vec::with_capacity(count as usize);
        for index in 0..count {
            let mut dev: *mut c_void = std::ptr::null_mut();
            // SAFETY: `dev` receives an opaque NVML device handle for valid `index < count`.
            if unsafe { (self.device_get_handle_by_index_v2)(index, &mut dev) } != 0
                || dev.is_null()
            {
                continue;
            }

            let mut metrics = NvmlDeviceMetrics {
                index,
                ..Default::default()
            };

            if let Some(f) = self.device_get_name {
                let mut buf = [0u8; 96];
                // SAFETY: `buf` is a writable 96-byte buffer per NVML_DEVICE_NAME_BUFFER_SIZE.
                if unsafe { f(dev, buf.as_mut_ptr(), buf.len() as u32) } == 0 {
                    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                    metrics.name = String::from_utf8_lossy(&buf[..end]).to_string();
                }
            }
            if let Some(f) = self.device_get_memory_info {
                let mut mem = NvmlMemory::default();
                // SAFETY: `mem` is valid stack storage matching `nvmlMemory_t`.
                if unsafe { f(dev, &mut mem) } == 0 {
                    metrics.vram_total_bytes = mem.total;
                    metrics.vram_free_bytes = mem.free;
                    metrics.vram_used_bytes = mem.used;
                }
            }
            if let Some(f) = self.device_get_temperature {
                let mut temp = 0u32;
                // SAFETY: `0` is `NVML_TEMPERATURE_GPU` and `temp` is a valid `*mut u32`.
                if unsafe { f(dev, 0, &mut temp) } == 0 {
                    metrics.temp_c = Some(temp);
                }
            }
            if let Some(f) = self.device_get_clock_info {
                let mut mhz = 0u32;
                // SAFETY: `0` is `NVML_CLOCK_GRAPHICS` and `mhz` is a valid `*mut u32`.
                if unsafe { f(dev, 0, &mut mhz) } == 0 {
                    metrics.graphics_clock_mhz = Some(mhz);
                }
            }
            if let Some(f) = self.device_get_power_usage {
                let mut mw = 0u32;
                // SAFETY: `mw` is a valid `*mut u32`.
                if unsafe { f(dev, &mut mw) } == 0 {
                    metrics.power_mw = Some(mw);
                }
            }
            if let Some(f) = self.device_get_utilization_rates {
                let mut util = NvmlUtilization::default();
                // SAFETY: `util` is valid stack storage matching `nvmlUtilization_t`.
                if unsafe { f(dev, &mut util) } == 0 {
                    metrics.gpu_util_percent = Some(util.gpu);
                }
            }
            out.push(metrics);
        }
        out
    }
}

impl Drop for NvmlHandle {
    fn drop(&mut self) {
        // SAFETY: `nvmlShutdown` pairs with `nvmlInit_v2` and `FreeLibrary` balances `LoadLibraryW`.
        unsafe {
            let _ = (self.shutdown)();
            let _ = FreeLibrary(self.module);
        }
    }
}

struct PdhState {
    query: isize,
    cpu_counter: Option<isize>,
    cpu_used_fallback: bool,
    perf_freq_counter: Option<isize>,
    gpu_adapter_mem_counter: Option<isize>,
    gpu_process_mem_counter: Option<isize>,
    gpu_engine_counter: Option<isize>,
    collected_once: bool,
}

impl Drop for PdhState {
    fn drop(&mut self) {
        if self.query != 0 {
            // SAFETY: `self.query` is a valid PDH query handle opened via `PdhOpenQueryW`.
            unsafe {
                let _ = PdhCloseQuery(self.query);
            }
        }
    }
}

/// Stateful native Windows telemetry collector using PDH + DXGI + Win32 + optional NVML.
pub struct WindowsTelemetrySampler {
    pdh: Mutex<PdhState>,
    low_mem_handle: isize,
    nvml: Option<NvmlHandle>,
    logical_cores: u32,
}

impl Drop for WindowsTelemetrySampler {
    fn drop(&mut self) {
        if self.low_mem_handle != 0 {
            let h = HANDLE(self.low_mem_handle as *mut c_void);
            if !h.is_invalid() {
                // SAFETY: `self.low_mem_handle` was created by `CreateMemoryResourceNotification`.
                unsafe {
                    let _ = CloseHandle(h);
                }
            }
        }
    }
}

impl WindowsTelemetrySampler {
    /// Initializes PDH counters, low-memory notification handle, and optional NVML.
    pub fn new() -> Result<Self, TelemetryError> {
        let mut query: isize = 0;
        // SAFETY: `query` receives a valid PDH HQUERY handle on success.
        let status = unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) };
        if status != PDH_SUCCESS {
            return Err(TelemetryError::Pdh {
                op: "PdhOpenQueryW",
                code: status,
            });
        }

        let (cpu_counter, cpu_used_fallback) =
            match add_english_counter(query, r"\Processor Information(_Total)\% Processor Utility") {
                Some(c) => (Some(c), false),
                None => {
                    warn!("PDH Processor Utility counter unavailable, falling back to % Processor Time");
                    (
                        add_english_counter(query, r"\Processor Information(_Total)\% Processor Time"),
                        true,
                    )
                }
            };

        let perf_freq_counter = add_english_counter(
            query,
            r"\Processor Information(_Total)\% of Maximum Frequency",
        );
        let gpu_adapter_mem_counter =
            add_english_counter(query, r"\GPU Adapter Memory(*)\Dedicated Usage");
        let gpu_process_mem_counter =
            add_english_counter(query, r"\GPU Process Memory(*)\Dedicated Usage");
        let gpu_engine_counter =
            add_english_counter(query, r"\GPU Engine(*)\Utilization Percentage");

        // Prime initial PDH sample so rate counters have a baseline as soon as possible.
        // SAFETY: `query` is an open PDH query handle.
        let prime_status = unsafe { PdhCollectQueryData(query) };
        if prime_status != PDH_SUCCESS && prime_status != PDH_NO_DATA {
            debug!(status = prime_status, "initial PdhCollectQueryData returned non-zero");
        }

        // SAFETY: `LowMemoryResourceNotification` is a documented Win32 enum value.
        let low_mem_handle = unsafe { CreateMemoryResourceNotification(LowMemoryResourceNotification) }
            .map(|h| h.0 as isize)
            .unwrap_or(0);

        let mut sys_info = SYSTEM_INFO::default();
        // SAFETY: `sys_info` is a valid mutable `SYSTEM_INFO`.
        unsafe { GetSystemInfo(&mut sys_info) };
        let logical_cores = sys_info.dwNumberOfProcessors.max(1);

        let nvml = NvmlHandle::try_load();
        if nvml.is_some() {
            debug!("NVML dynamically loaded for NVIDIA GPU telemetry");
        }

        Ok(Self {
            pdh: Mutex::new(PdhState {
                query,
                cpu_counter,
                cpu_used_fallback,
                perf_freq_counter,
                gpu_adapter_mem_counter,
                gpu_process_mem_counter,
                gpu_engine_counter,
                collected_once: prime_status == PDH_SUCCESS,
            }),
            low_mem_handle,
            nvml,
            logical_cores,
        })
    }

    /// Collects a full telemetry snapshot without invoking any subprocess.
    pub fn sample(&self) -> Result<TelemetrySnapshot, TelemetryError> {
        let low_mem = if self.low_mem_handle != 0 {
            Some(HANDLE(self.low_mem_handle as *mut c_void))
        } else {
            None
        };
        let memory = sample_memory(low_mem)?;
        let power_owner = sample_power_and_owner().unwrap_or_default();
        let foreground_working_set_bytes = foreground_working_set_bytes();

        let (cpu, gpu_adapter_vram, process_vram_bytes, gpu_engines) = {
            let mut state = self
                .pdh
                .lock()
                .map_err(|_| TelemetryError::MemoryQuery("PDH mutex poisoned".to_string()))?;

            // SAFETY: `state.query` is a valid open PDH query protected by `self.pdh`.
            let collect_status = unsafe { PdhCollectQueryData(state.query) };
            let awaiting_second_sample = if collect_status == PDH_NO_DATA {
                true
            } else {
                let first = !state.collected_once;
                state.collected_once = collect_status == PDH_SUCCESS;
                first
            };

            let utility_percent = state
                .cpu_counter
                .and_then(read_pdh_double)
                .unwrap_or(0.0)
                .clamp(0.0, 200.0) as f32;
            let perf_percent_of_max = state
                .perf_freq_counter
                .and_then(read_pdh_double)
                .unwrap_or(100.0)
                .clamp(0.0, 300.0) as f32;

            let cpu = CpuTelemetry {
                logical_cores: self.logical_cores,
                utility_percent,
                perf_percent_of_max,
                used_fallback_counter: state.cpu_used_fallback,
                awaiting_second_sample,
            };

            let adapter_items = state
                .gpu_adapter_mem_counter
                .map(read_pdh_double_array)
                .unwrap_or_default();
            let process_items = state
                .gpu_process_mem_counter
                .map(read_pdh_double_array)
                .unwrap_or_default();
            let engine_items = state
                .gpu_engine_counter
                .map(read_pdh_double_array)
                .unwrap_or_default();

            (
                cpu,
                parse_gpu_adapter_vram(&adapter_items),
                parse_gpu_process_vram(&process_items),
                parse_gpu_engine_util(&engine_items),
            )
        };

        let mut gpus = enumerate_dxgi_adapters().unwrap_or_default();
        let nvml_devices = self
            .nvml
            .as_ref()
            .map(NvmlHandle::query_devices)
            .unwrap_or_default();

        for gpu in &mut gpus {
            let luid_lower = gpu.luid.to_ascii_lowercase();
            if let Some(&used) = gpu_adapter_vram.get(&luid_lower) {
                gpu.vram_used_bytes = used;
            }
            if let Some(engines) = gpu_engines.get(&luid_lower) {
                gpu.engine_utilization_by_type = engines.clone();
                gpu.engine_util_percent = engines
                    .values()
                    .copied()
                    .fold(0.0f32, f32::max)
                    .clamp(0.0, 100.0);
            }
            if gpu.vendor_id == 0x10DE {
                if let Some(nv) = nvml_devices.iter().find(|n| {
                    !n.name.is_empty()
                        && (gpu.name.to_ascii_lowercase().contains(&n.name.to_ascii_lowercase())
                            || n.name.to_ascii_lowercase().contains(&gpu.name.to_ascii_lowercase()))
                }) {
                    gpu.nvml = Some(nv.clone());
                    if gpu.vram_used_bytes == 0 && nv.vram_used_bytes > 0 {
                        gpu.vram_used_bytes = nv.vram_used_bytes;
                    }
                }
            }
        }

        Ok(TelemetrySnapshot {
            cpu,
            memory,
            gpus,
            process_vram_bytes,
            power_owner,
            foreground_working_set_bytes,
        })
    }
}

fn add_english_counter(query: isize, path: &str) -> Option<isize> {
    let wide = to_wide_null(path);
    let mut counter: isize = 0;
    // SAFETY: `query` is a valid PDH query handle and `wide` is null-terminated UTF-16.
    let status = unsafe { PdhAddEnglishCounterW(query, PCWSTR(wide.as_ptr()), 0, &mut counter) };
    if status == PDH_SUCCESS {
        Some(counter)
    } else {
        debug!(path, status, "failed to add PDH counter");
        None
    }
}

fn read_pdh_double(counter: isize) -> Option<f64> {
    let mut val = PDH_FMT_COUNTERVALUE::default();
    // SAFETY: `counter` is a valid PDH counter handle and `val` is properly initialized.
    let status = unsafe { PdhGetFormattedCounterValue(counter, PDH_FMT_DOUBLE, None, &mut val) };
    if status == PDH_NO_DATA {
        return None;
    }
    if status != PDH_SUCCESS {
        trace!(status, "PdhGetFormattedCounterValue failed");
        return None;
    }
    if val.CStatus != PDH_CSTATUS_VALID_DATA && val.CStatus != PDH_CSTATUS_NEW_DATA {
        return None;
    }
    // SAFETY: `PDH_FMT_DOUBLE` format guarantees the `doubleValue` union arm is active.
    let v = unsafe { val.Anonymous.doubleValue };
    if v.is_finite() {
        Some(v)
    } else {
        None
    }
}

fn read_pdh_double_array(counter: isize) -> Vec<(String, f64)> {
    let mut buf_size: u32 = 0;
    let mut item_count: u32 = 0;
    // SAFETY: First sizing call with `None` buffer and `0` size returns `PDH_MORE_DATA`.
    let status = unsafe {
        PdhGetFormattedCounterArrayW(
            counter,
            PDH_FMT_DOUBLE,
            &mut buf_size,
            &mut item_count,
            None,
        )
    };
    if status == PDH_NO_DATA || buf_size == 0 {
        return Vec::new();
    }
    if status != PDH_MORE_DATA && status != PDH_SUCCESS {
        return Vec::new();
    }

    let item_size = std::mem::size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>();
    let cap = (buf_size as usize).div_ceil(item_size).max(1);
    let mut items = vec![PDH_FMT_COUNTERVALUE_ITEM_W::default(); cap];
    let mut actual_buf_size = (items.len() * item_size) as u32;
    let mut actual_count: u32 = 0;

    // SAFETY: `items` provides `actual_buf_size` writable bytes aligned for `PDH_FMT_COUNTERVALUE_ITEM_W`.
    let status = unsafe {
        PdhGetFormattedCounterArrayW(
            counter,
            PDH_FMT_DOUBLE,
            &mut actual_buf_size,
            &mut actual_count,
            Some(items.as_mut_ptr()),
        )
    };
    if status != PDH_SUCCESS {
        return Vec::new();
    }

    let mut result = Vec::with_capacity(actual_count as usize);
    let count = (actual_count as usize).min(items.len());
    for item in &items[..count] {
        if item.FmtValue.CStatus != PDH_CSTATUS_VALID_DATA
            && item.FmtValue.CStatus != PDH_CSTATUS_NEW_DATA
        {
            continue;
        }
        if item.szName.is_null() {
            continue;
        }
        // SAFETY: `item.szName` is a valid null-terminated UTF-16 string inside PDH's buffer.
        let name = unsafe { item.szName.to_string() }.unwrap_or_default();
        // SAFETY: `PDH_FMT_DOUBLE` format populates `doubleValue`.
        let value = unsafe { item.FmtValue.Anonymous.doubleValue };
        if value.is_finite() {
            result.push((name, value));
        }
    }
    result
}

/// Extracts `luid_0xXXXXXXXX_0xXXXXXXXX` -> `0xXXXXXXXX_0xXXXXXXXX` (lowercase) from a PDH GPU instance name.
pub(crate) fn extract_luid_token(instance_name: &str) -> Option<String> {
    let lower = instance_name.to_ascii_lowercase();
    let idx = lower.find("luid_")?;
    let rest = &lower[idx + 5..];
    let mut parts = rest.split('_');
    let high = parts.next()?;
    let low = parts.next()?;
    if high.starts_with("0x") && low.starts_with("0x") {
        Some(format!("{high}_{low}"))
    } else {
        None
    }
}

/// Extracts `pid_<N>_` from a PDH GPU Process Memory / GPU Engine instance name.
pub(crate) fn extract_pid_token(instance_name: &str) -> Option<u32> {
    let lower = instance_name.to_ascii_lowercase();
    let idx = lower.find("pid_")?;
    let rest = &lower[idx + 4..];
    let pid_str = rest.split('_').next()?;
    pid_str.parse::<u32>().ok()
}

/// Extracts `engtype_<NAME>` from a PDH GPU Engine instance name.
pub(crate) fn extract_engtype_token(instance_name: &str) -> String {
    let lower = instance_name.to_ascii_lowercase();
    if let Some(idx) = lower.find("engtype_") {
        let rest = &lower[idx + 8..];
        rest.split('_').next().unwrap_or("other").to_string()
    } else {
        "other".to_string()
    }
}

fn parse_gpu_adapter_vram(items: &[(String, f64)]) -> HashMap<String, u64> {
    let mut map = HashMap::new();
    for (name, val) in items {
        if let Some(luid) = extract_luid_token(name) {
            let bytes = (*val).max(0.0) as u64;
            let entry = map.entry(luid).or_insert(0u64);
            *entry = (*entry).max(bytes);
        }
    }
    map
}

fn parse_gpu_process_vram(items: &[(String, f64)]) -> HashMap<u32, u64> {
    let mut map = HashMap::new();
    for (name, val) in items {
        if let Some(pid) = extract_pid_token(name) {
            let bytes = (*val).max(0.0) as u64;
            let entry = map.entry(pid).or_insert(0u64);
            *entry = entry.saturating_add(bytes);
        }
    }
    map
}

fn parse_gpu_engine_util(items: &[(String, f64)]) -> HashMap<String, HashMap<String, f32>> {
    let mut map: HashMap<String, HashMap<String, f32>> = HashMap::new();
    for (name, val) in items {
        if let Some(luid) = extract_luid_token(name) {
            let eng = extract_engtype_token(name);
            let pct = (*val).max(0.0) as f32;
            let per_eng = map.entry(luid).or_default();
            let entry = per_eng.entry(eng).or_insert(0.0f32);
            *entry = (*entry + pct).min(100.0);
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_reserve_formula_matches_spec() {
        let user = 4 * 1024 * 1024 * 1024u64;
        let baseline = 2 * 1024 * 1024 * 1024u64;
        let fg_small = 1024 * 1024 * 1024u64;
        assert_eq!(adaptive_reserve_bytes(user, baseline, fg_small), user);

        let fg_huge = 8 * 1024 * 1024 * 1024u64;
        assert_eq!(
            adaptive_reserve_bytes(user, baseline, fg_huge),
            baseline + fg_huge / 2
        );
    }

    #[test]
    fn pdh_instance_token_parsers() {
        let s = "pid_4321_luid_0x00000000_0x00012A4B_phys_0_eng_0_engtype_3D";
        assert_eq!(extract_pid_token(s), Some(4321));
        assert_eq!(
            extract_luid_token(s),
            Some("0x00000000_0x00012a4b".to_string())
        );
        assert_eq!(extract_engtype_token(s), "3d");
    }

    #[test]
    fn live_windows_telemetry_plausibility() {
        let sampler = WindowsTelemetrySampler::new().expect("PDH sampler init");
        // Wait briefly so PDH rate counters have two distinct timestamps.
        std::thread::sleep(std::time::Duration::from_millis(150));
        let snap = sampler.sample().expect("telemetry sample");

        assert!(snap.cpu.logical_cores >= 1);
        assert!(snap.cpu.utility_percent >= 0.0 && snap.cpu.utility_percent <= 200.0);
        assert!(snap.cpu.perf_percent_of_max >= 0.0);

        assert!(snap.memory.total_bytes >= 512 * 1024 * 1024);
        assert!(snap.memory.available_bytes > 0);
        assert!(snap.memory.available_bytes <= snap.memory.total_bytes);
        assert!(snap.memory.commit_limit_bytes >= snap.memory.commit_used_bytes);

        // DXGI enumeration should work on Windows host (may have >= 1 adapters including Basic Render Driver).
        let adapters = enumerate_dxgi_adapters().expect("dxgi enum");
        assert!(!adapters.is_empty());

        // Power & owner queries should succeed cleanly.
        let po = sample_power_and_owner().expect("power owner");
        assert!(po.idle_secs < 10_000_000);
    }

    #[test]
    fn nvml_absent_or_present_does_not_panic() {
        if let Some(nvml) = NvmlHandle::try_load() {
            let devs = nvml.query_devices();
            for d in devs {
                assert!(d.vram_total_bytes >= d.vram_used_bytes);
            }
        }
    }
}
