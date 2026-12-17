//! Native Windows platform layer for Mesh-Compute v2.
//!
//! All direct Win32/NT/DXGI/PDH/ETW/Registry/Job Object FFI lives in this crate.
//! Every `unsafe` block is documented with a `// SAFETY:` invariant and covered
//! by unit tests. No `.unwrap()` or `.expect()` is permitted outside `#[cfg(test)]`.

pub mod gate_client;
pub mod governor;
pub mod ifeo;
pub mod inventory;
pub mod telemetry;
pub mod watcher;

use thiserror::Error;

/// Top-level error type for Windows platform operations.
#[derive(Debug, Error)]
pub enum WinplatError {
    #[error("telemetry error: {0}")]
    Telemetry(#[from] telemetry::TelemetryError),
    #[error("governor error: {0}")]
    Governor(#[from] governor::GovernorError),
    #[error("watcher error: {0}")]
    Watcher(#[from] watcher::WatcherError),
    #[error("ifeo registry error: {0}")]
    Ifeo(#[from] ifeo::IfeoError),
    #[error("inventory error: {0}")]
    Inventory(#[from] inventory::InventoryError),
    #[error("gate client error: {0}")]
    Gate(#[from] gate_client::GateError),
}

/// Convert a Rust string into a null-terminated UTF-16 buffer for Win32 `*W` APIs.
pub(crate) fn to_wide_null(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Convert a null-terminated UTF-16 slice into a trimmed Rust `String`.
pub(crate) fn from_wide_slice(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Returns the Windows OS build number via `ntdll!RtlGetVersion` (unaffected by
/// app compatibility manifests), returning `0` if unavailable.
pub fn os_build_number() -> u32 {
    #[repr(C)]
    struct OsversionInfoExW {
        dw_os_version_info_size: u32,
        dw_major_version: u32,
        dw_minor_version: u32,
        dw_build_number: u32,
        dw_platform_id: u32,
        sz_csd_version: [u16; 128],
        w_service_pack_major: u16,
        w_service_pack_minor: u16,
        w_suite_mask: u16,
        w_product_type: u8,
        w_reserved: u8,
    }
    type RtlGetVersionFn = unsafe extern "system" fn(*mut OsversionInfoExW) -> i32;

    use windows::core::PCSTR;
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

    let ntdll = to_wide_null("ntdll.dll");
    // SAFETY: `ntdll` is a valid null-terminated UTF-16 string and ntdll.dll is
    // mapped in every Win32 process; we do not free the handle returned by GetModuleHandleW.
    let module = unsafe { GetModuleHandleW(windows::core::PCWSTR(ntdll.as_ptr())) };
    let Ok(module) = module else {
        return 0;
    };

    // SAFETY: `RtlGetVersion` ASCII literal is null-terminated; function pointer
    // signature matches the documented ntdll `RtlGetVersion(PRTL_OSVERSIONINFOW)` ABI.
    let proc = unsafe { GetProcAddress(module, PCSTR(c"RtlGetVersion".as_ptr().cast())) };
    let Some(proc) = proc else {
        return 0;
    };

    // SAFETY: `proc` was resolved by name from `ntdll.dll` with matching signature,
    // and `info` is zero-initialized with `dw_os_version_info_size` set to struct size.
    unsafe {
        let rtl_get_version: RtlGetVersionFn = std::mem::transmute(proc);
        let mut info: OsversionInfoExW = std::mem::zeroed();
        info.dw_os_version_info_size = std::mem::size_of::<OsversionInfoExW>() as u32;
        if rtl_get_version(&mut info) == 0 {
            info.dw_build_number
        } else {
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_roundtrip_and_os_build() {
        let wide = to_wide_null("MeshCompute");
        assert_eq!(wide.last(), Some(&0));
        assert_eq!(from_wide_slice(&wide), "MeshCompute");

        let build = os_build_number();
        assert!(build >= 10240, "expected Windows 10/11 build, got {build}");
    }
}
