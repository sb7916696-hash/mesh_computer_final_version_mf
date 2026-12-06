//! Reversible `MeshManaged=1` IFEO `Debugger` registry management (§6.2, §6.7, §6.9).
//!
//! All mutating operations take an [`IfeoRoot`] so unit tests operate inside
//! an isolated `HKEY_CURRENT_USER` test key and never touch host `HKLM`.

use thiserror::Error;
use tracing::{debug, info};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, WIN32_ERROR,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegDeleteValueW, RegEnumKeyExW, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ,
    KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SAM_FLAGS, REG_SZ, REG_VALUE_TYPE,
};

use crate::{from_wide_slice, to_wide_null};

pub const DEFAULT_IFEO_SUBKEY_64: &str =
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options";
pub const DEFAULT_IFEO_SUBKEY_WOW64: &str =
    r"SOFTWARE\WOW6432Node\Microsoft\Windows NT\CurrentVersion\Image File Execution Options";

const VALUE_DEBUGGER: &str = "Debugger";
const VALUE_MESH_MANAGED: &str = "MeshManaged";

#[derive(Debug, Error)]
pub enum IfeoError {
    #[error("Win32 registry error in `{op}` ({path}): 0x{code:08x}")]
    Registry {
        op: &'static str,
        path: String,
        code: u32,
    },
    #[error("refusing to overwrite non-Mesh Debugger key for `{exe}`")]
    UnmanagedDebuggerPresent { exe: String },
}

/// Registry hive selection for IFEO operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistryHive {
    LocalMachine,
    CurrentUser,
}

impl RegistryHive {
    fn as_hkey(self) -> HKEY {
        match self {
            Self::LocalMachine => HKEY_LOCAL_MACHINE,
            Self::CurrentUser => HKEY_CURRENT_USER,
        }
    }
}

/// Configurable root paths for IFEO entries (production uses HKLM; tests use HKCU sandbox).
#[derive(Debug, Clone)]
pub struct IfeoRoot {
    pub hive: RegistryHive,
    pub subkeys: Vec<String>,
}

impl Default for IfeoRoot {
    fn default() -> Self {
        Self::production_hklm()
    }
}

impl IfeoRoot {
    pub fn production_hklm() -> Self {
        Self {
            hive: RegistryHive::LocalMachine,
            subkeys: vec![
                DEFAULT_IFEO_SUBKEY_64.to_string(),
                DEFAULT_IFEO_SUBKEY_WOW64.to_string(),
            ],
        }
    }

    pub fn custom_test_hkcu(subkey: impl Into<String>) -> Self {
        Self {
            hive: RegistryHive::CurrentUser,
            subkeys: vec![subkey.into()],
        }
    }
}

/// Summary returned by [`reconcile_ifeo_on_startup`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    pub removed_exes: Vec<String>,
    pub kept_exes: Vec<String>,
}

struct OwnedHkey(HKEY);

impl Drop for OwnedHkey {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is an open registry key handle owned by this wrapper.
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
}

fn open_key(hive: HKEY, subkey: &str, sam: REG_SAM_FLAGS) -> Result<Option<OwnedHkey>, IfeoError> {
    let wide = to_wide_null(subkey);
    let mut out = HKEY::default();
    // SAFETY: `hive` is a valid predefined or open HKEY and `wide` is null-terminated UTF-16.
    let err = unsafe { RegOpenKeyExW(hive, PCWSTR(wide.as_ptr()), 0, sam, &mut out) };
    if err == ERROR_SUCCESS {
        Ok(Some(OwnedHkey(out)))
    } else if err == ERROR_FILE_NOT_FOUND {
        Ok(None)
    } else {
        Err(IfeoError::Registry {
            op: "RegOpenKeyExW",
            path: subkey.to_string(),
            code: err.0,
        })
    }
}

fn create_key(hive: HKEY, subkey: &str, sam: REG_SAM_FLAGS) -> Result<OwnedHkey, IfeoError> {
    let wide = to_wide_null(subkey);
    let mut out = HKEY::default();
    // SAFETY: `hive` is valid, `wide` is null-terminated UTF-16, `out` receives the opened handle.
    let err = unsafe {
        RegCreateKeyExW(
            hive,
            PCWSTR(wide.as_ptr()),
            0,
            None,
            REG_OPTION_NON_VOLATILE,
            sam,
            None,
            &mut out,
            None,
        )
    };
    if err == ERROR_SUCCESS {
        Ok(OwnedHkey(out))
    } else {
        Err(IfeoError::Registry {
            op: "RegCreateKeyExW",
            path: subkey.to_string(),
            code: err.0,
        })
    }
}

fn query_dword(key: HKEY, name: &str) -> Option<u32> {
    let wide = to_wide_null(name);
    let mut ty = REG_VALUE_TYPE::default();
    let mut val = 0u32;
    let mut len = std::mem::size_of::<u32>() as u32;
    // SAFETY: `key` is valid, `wide` is null-terminated, `val` has 4 writable bytes.
    let err = unsafe {
        RegQueryValueExW(
            key,
            PCWSTR(wide.as_ptr()),
            None,
            Some(&mut ty),
            Some(&mut val as *mut u32 as *mut u8),
            Some(&mut len),
        )
    };
    if err == ERROR_SUCCESS && ty == REG_DWORD && len == 4 {
        Some(val)
    } else {
        None
    }
}

fn query_string(key: HKEY, name: &str) -> Option<String> {
    let wide = to_wide_null(name);
    let mut ty = REG_VALUE_TYPE::default();
    let mut bytes = 0u32;
    // SAFETY: Sizing query with `None` data buffer returns required byte count in `bytes`.
    let err = unsafe {
        RegQueryValueExW(
            key,
            PCWSTR(wide.as_ptr()),
            None,
            Some(&mut ty),
            None,
            Some(&mut bytes),
        )
    };
    if err != ERROR_SUCCESS || ty != REG_SZ || bytes == 0 {
        return None;
    }
    let u16_len = (bytes as usize).div_ceil(2);
    let mut buf = vec![0u16; u16_len];
    let mut actual = (buf.len() * 2) as u32;
    // SAFETY: `buf` provides `actual` writable bytes.
    let err2 = unsafe {
        RegQueryValueExW(
            key,
            PCWSTR(wide.as_ptr()),
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut actual),
        )
    };
    if err2 == ERROR_SUCCESS {
        Some(from_wide_slice(&buf))
    } else {
        None
    }
}

fn set_string(key: HKEY, name: &str, value: &str, ctx: &str) -> Result<(), IfeoError> {
    let wide_name = to_wide_null(name);
    let wide_val = to_wide_null(value);
    // SAFETY: `wide_val` is valid UTF-16 including null terminator; byte slice covers exact buffer.
    let bytes = unsafe {
        std::slice::from_raw_parts(wide_val.as_ptr() as *const u8, wide_val.len() * 2)
    };
    // SAFETY: `key` is valid with `KEY_WRITE` and `wide_name` is null-terminated UTF-16.
    let err = unsafe { RegSetValueExW(key, PCWSTR(wide_name.as_ptr()), 0, REG_SZ, Some(bytes)) };
    if err == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(IfeoError::Registry {
            op: "RegSetValueExW(REG_SZ)",
            path: ctx.to_string(),
            code: err.0,
        })
    }
}

fn set_dword(key: HKEY, name: &str, value: u32, ctx: &str) -> Result<(), IfeoError> {
    let wide_name = to_wide_null(name);
    let bytes = value.to_le_bytes();
    // SAFETY: `key` is valid with `KEY_WRITE` and `bytes` is a 4-byte LE DWORD.
    let err = unsafe { RegSetValueExW(key, PCWSTR(wide_name.as_ptr()), 0, REG_DWORD, Some(&bytes)) };
    if err == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(IfeoError::Registry {
            op: "RegSetValueExW(REG_DWORD)",
            path: ctx.to_string(),
            code: err.0,
        })
    }
}

fn delete_value_if_exists(key: HKEY, name: &str) -> WIN32_ERROR {
    let wide = to_wide_null(name);
    // SAFETY: `key` is valid with `KEY_WRITE` and `wide` is null-terminated UTF-16.
    unsafe { RegDeleteValueW(key, PCWSTR(wide.as_ptr())) }
}

fn enum_subkeys(key: HKEY) -> Vec<String> {
    let mut out = Vec::new();
    let mut index = 0u32;
    loop {
        let mut name_buf = [0u16; 260];
        let mut name_len = name_buf.len() as u32;
        // SAFETY: `name_buf` is a writable 260-wchar buffer and `name_len` holds its capacity.
        let err = unsafe {
            RegEnumKeyExW(
                key,
                index,
                PWSTR(name_buf.as_mut_ptr()),
                &mut name_len,
                None,
                PWSTR::null(),
                None,
                None,
            )
        };
        if err == ERROR_NO_MORE_ITEMS || err != ERROR_SUCCESS {
            break;
        }
        out.push(String::from_utf16_lossy(&name_buf[..name_len as usize]));
        index += 1;
    }
    out
}

/// Installs a reversible `MeshManaged=1` IFEO `Debugger` redirect for `exe_name`.
/// Refuses to overwrite a pre-existing non-Mesh `Debugger` value.
pub fn install_ifeo_entry(
    root: &IfeoRoot,
    exe_name: &str,
    launcher_path: &str,
) -> Result<(), IfeoError> {
    let hive = root.hive.as_hkey();
    for base in &root.subkeys {
        let path = format!("{base}\\{exe_name}");
        let key = create_key(hive, &path, KEY_READ | KEY_WRITE)?;
        let existing_dbg = query_string(key.0, VALUE_DEBUGGER);
        let managed = query_dword(key.0, VALUE_MESH_MANAGED).unwrap_or(0);
        if existing_dbg.is_some() && managed != 1 {
            return Err(IfeoError::UnmanagedDebuggerPresent {
                exe: exe_name.to_string(),
            });
        }
        set_string(key.0, VALUE_DEBUGGER, launcher_path, &path)?;
        set_dword(key.0, VALUE_MESH_MANAGED, 1, &path)?;
        debug!(path, launcher_path, "installed MeshManaged=1 IFEO entry");
    }
    Ok(())
}

/// Removes `Debugger` and `MeshManaged` for `exe_name` ONLY if `MeshManaged == 1`.
/// Returns `Ok(true)` if any Mesh-managed entry was removed.
pub fn remove_ifeo_entry(root: &IfeoRoot, exe_name: &str) -> Result<bool, IfeoError> {
    let hive = root.hive.as_hkey();
    let mut removed_any = false;
    for base in &root.subkeys {
        let path = format!("{base}\\{exe_name}");
        let Some(key) = open_key(hive, &path, KEY_READ | KEY_WRITE)? else {
            continue;
        };
        if query_dword(key.0, VALUE_MESH_MANAGED) != Some(1) {
            continue;
        }
        let _ = delete_value_if_exists(key.0, VALUE_DEBUGGER);
        let _ = delete_value_if_exists(key.0, VALUE_MESH_MANAGED);
        drop(key);
        let wide = to_wide_null(&path);
        // SAFETY: `hive` is valid and `wide` is null-terminated; `RegDeleteKeyW` deletes only if empty.
        let _ = unsafe { RegDeleteKeyW(hive, PCWSTR(wide.as_ptr())) };
        removed_any = true;
    }
    Ok(removed_any)
}

/// Startup reconciliation (§6.2):
/// - If `!joined_to_room`, removes ALL `MeshManaged=1` IFEO entries.
/// - If `joined_to_room`, removes stale `MeshManaged=1` entries not in `desired_managed_exes`.
pub fn reconcile_ifeo_on_startup(
    root: &IfeoRoot,
    joined_to_room: bool,
    desired_managed_exes: &[String],
) -> Result<ReconcileReport, IfeoError> {
    let hive = root.hive.as_hkey();
    let mut report = ReconcileReport::default();

    for base in &root.subkeys {
        let Some(base_key) = open_key(hive, base, KEY_READ)? else {
            continue;
        };
        let subkeys = enum_subkeys(base_key.0);
        drop(base_key);

        for exe in subkeys {
            let full = format!("{base}\\{exe}");
            let Some(k) = open_key(hive, &full, KEY_READ)? else {
                continue;
            };
            let is_managed = query_dword(k.0, VALUE_MESH_MANAGED) == Some(1);
            drop(k);
            if !is_managed {
                continue;
            }
            let should_keep = joined_to_room
                && desired_managed_exes
                    .iter()
                    .any(|d| d.eq_ignore_ascii_case(&exe));
            if should_keep {
                if !report.kept_exes.contains(&exe) {
                    report.kept_exes.push(exe);
                }
            } else if remove_single_subkey_if_managed(hive, &full)?
                && !report.removed_exes.contains(&exe)
            {
                report.removed_exes.push(exe);
            }
        }
    }
    if !report.removed_exes.is_empty() {
        info!(count = report.removed_exes.len(), "reconciled stale MeshManaged IFEO keys");
    }
    Ok(report)
}

/// Panic / deactivate cleanup (§6.2, §6.9): removes ALL `MeshManaged=1` IFEO entries.
pub fn clear_all_mesh_managed_ifeo(root: &IfeoRoot) -> Result<usize, IfeoError> {
    let report = reconcile_ifeo_on_startup(root, false, &[])?;
    Ok(report.removed_exes.len())
}

fn remove_single_subkey_if_managed(hive: HKEY, full_path: &str) -> Result<bool, IfeoError> {
    let Some(key) = open_key(hive, full_path, KEY_READ | KEY_WRITE)? else {
        return Ok(false);
    };
    if query_dword(key.0, VALUE_MESH_MANAGED) != Some(1) {
        return Ok(false);
    }
    let _ = delete_value_if_exists(key.0, VALUE_DEBUGGER);
    let _ = delete_value_if_exists(key.0, VALUE_MESH_MANAGED);
    drop(key);
    let wide = to_wide_null(full_path);
    // SAFETY: `hive` is valid and `wide` is null-terminated; deletes empty subkey only.
    let _ = unsafe { RegDeleteKeyW(hive, PCWSTR(wide.as_ptr())) };
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestRegistrySandbox {
        base_subkey: String,
        root: IfeoRoot,
    }

    impl TestRegistrySandbox {
        fn new(suffix: &str) -> Self {
            let base = format!(
                r"Software\MeshComputeWinplatTest\{}_{}",
                std::process::id(),
                suffix
            );
            let root = IfeoRoot::custom_test_hkcu(base.clone());
            Self {
                base_subkey: base,
                root,
            }
        }
    }

    impl Drop for TestRegistrySandbox {
        fn drop(&mut self) {
            // Clean up all test subkeys inside HKCU.
            if let Ok(Some(base_key)) = open_key(HKEY_CURRENT_USER, &self.base_subkey, KEY_READ) {
                let subs = enum_subkeys(base_key.0);
                drop(base_key);
                for s in subs {
                    let path = format!("{}\\{s}", self.base_subkey);
                    let w = to_wide_null(&path);
                    // SAFETY: Test-only cleanup of isolated HKCU subkey.
                    unsafe {
                        let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(w.as_ptr()));
                    }
                }
            }
            let w = to_wide_null(&self.base_subkey);
            // SAFETY: Test-only cleanup of isolated HKCU root subkey.
            unsafe {
                let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(w.as_ptr()));
            }
        }
    }

    #[test]
    fn install_reconcile_and_panic_clear_in_hkcu_sandbox() {
        let sb = TestRegistrySandbox::new("ifeo_lifecycle");
        let launcher = r"C:\Program Files\Mesh-Compute\mesh-launch.exe";

        install_ifeo_entry(&sb.root, "ffmpeg.exe", launcher).expect("install ffmpeg");
        install_ifeo_entry(&sb.root, "blender.exe", launcher).expect("install blender");

        // Verify values were written.
        let key_path = format!("{}\\ffmpeg.exe", sb.base_subkey);
        let k = open_key(HKEY_CURRENT_USER, &key_path, KEY_READ)
            .expect("open")
            .expect("exists");
        assert_eq!(query_string(k.0, VALUE_DEBUGGER).as_deref(), Some(launcher));
        assert_eq!(query_dword(k.0, VALUE_MESH_MANAGED), Some(1));
        drop(k);

        // Create an unmanaged third-party Debugger entry and ensure Mesh never overwrites or removes it.
        let unmanaged_path = format!("{}\\custom_app.exe", sb.base_subkey);
        let uk = create_key(HKEY_CURRENT_USER, &unmanaged_path, KEY_READ | KEY_WRITE)
            .expect("create unmanaged");
        set_string(uk.0, VALUE_DEBUGGER, r"C:\tools\windbg.exe", &unmanaged_path)
            .expect("set unmanaged debugger");
        drop(uk);

        let err = install_ifeo_entry(&sb.root, "custom_app.exe", launcher).unwrap_err();
        assert!(matches!(err, IfeoError::UnmanagedDebuggerPresent { .. }));

        // Startup reconcile when joined: keep ffmpeg, remove stale blender.
        let rep = reconcile_ifeo_on_startup(&sb.root, true, &["ffmpeg.exe".to_string()])
            .expect("reconcile joined");
        assert_eq!(rep.kept_exes, vec!["ffmpeg.exe".to_string()]);
        assert_eq!(rep.removed_exes, vec!["blender.exe".to_string()]);

        // Panic cleanup removes remaining MeshManaged=1 entries, preserves unmanaged custom_app.exe.
        let cleared = clear_all_mesh_managed_ifeo(&sb.root).expect("panic clear");
        assert_eq!(cleared, 1);

        let uk_after = open_key(HKEY_CURRENT_USER, &unmanaged_path, KEY_READ)
            .expect("open unmanaged")
            .expect("unmanaged preserved");
        assert_eq!(
            query_string(uk_after.0, VALUE_DEBUGGER).as_deref(),
            Some(r"C:\tools\windbg.exe")
        );
    }
}
