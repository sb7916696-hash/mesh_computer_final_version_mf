//! Auto-discovery of installed applications and tools on Windows (§6.10).
//!
//! Scans Start Menu `.lnk` shortcuts, `PATH` executables, Steam `libraryfolders.vdf`
//! + `appmanifest_*.acf`, Epic Games `.item` manifests, and GOG Galaxy registry/manifests.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::debug;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE,
    KEY_READ, REG_SZ, REG_VALUE_TYPE,
};

use crate::{from_wide_slice, to_wide_null};

#[derive(Debug, Error)]
pub enum InventoryError {
    #[error("I/O error scanning inventory: {0}")]
    Io(#[from] std::io::Error),
}

/// Source where an application was discovered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InventorySource {
    StartMenu,
    PathTool,
    Steam,
    Epic,
    Gog,
}

/// Discovered application or tool entry published by the node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledApp {
    pub name: String,
    pub exe_name: String,
    pub exe_path: PathBuf,
    pub install_dir: Option<PathBuf>,
    pub source: InventorySource,
    pub app_id: Option<String>,
}

/// Discovers installed apps across all standard Windows locations (Start Menu,
/// `PATH`, Steam, Epic, and GOG). Failures on individual missing stores are ignored.
pub fn discover_installed_apps() -> Vec<InstalledApp> {
    let mut apps = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for dir in default_start_menu_dirs() {
        for app in scan_start_menu_dir(&dir) {
            push_unique(&mut apps, &mut seen, app);
        }
    }

    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            for app in scan_path_dir(&dir) {
                push_unique(&mut apps, &mut seen, app);
            }
        }
    }

    for vdf in default_steam_vdf_paths() {
        if vdf.is_file() {
            for app in scan_steam_from_vdf(&vdf) {
                push_unique(&mut apps, &mut seen, app);
            }
        }
    }

    for epic_dir in default_epic_manifest_dirs() {
        if epic_dir.is_dir() {
            for app in scan_epic_manifests_dir(&epic_dir) {
                push_unique(&mut apps, &mut seen, app);
            }
        }
    }

    for app in scan_gog_registry() {
        push_unique(&mut apps, &mut seen, app);
    }

    debug!(count = apps.len(), "auto-discovered installed apps");
    apps
}

fn push_unique(apps: &mut Vec<InstalledApp>, seen: &mut HashSet<String>, app: InstalledApp) {
    let key = format!(
        "{:?}:{}",
        app.source,
        app.exe_path.to_string_lossy().to_ascii_lowercase()
    );
    if seen.insert(key) {
        apps.push(app);
    }
}

fn default_start_menu_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(pd) = std::env::var("ProgramData") {
        dirs.push(PathBuf::from(pd).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    if let Ok(ad) = std::env::var("APPDATA") {
        dirs.push(PathBuf::from(ad).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    dirs
}

fn default_steam_vdf_paths() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for env_key in ["ProgramFiles(x86)", "ProgramFiles"] {
        if let Ok(base) = std::env::var(env_key) {
            out.push(PathBuf::from(base).join(r"Steam\steamapps\libraryfolders.vdf"));
        }
    }
    out
}

fn default_epic_manifest_dirs() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(pd) = std::env::var("ProgramData") {
        out.push(PathBuf::from(pd).join(r"Epic\EpicGamesLauncher\Data\Manifests"));
    }
    out
}

/// Recursively scans a Start Menu `Programs` directory for `.lnk` shortcuts.
pub fn scan_start_menu_dir(root: &Path) -> Vec<InstalledApp> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
            {
                if let Ok(bytes) = std::fs::read(&path) {
                    if let Some(target) = parse_lnk_target(&bytes) {
                        let target_path = PathBuf::from(&target);
                        if target_path
                            .extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
                        {
                            let name = path
                                .file_stem()
                                .map(|s| s.to_string_lossy().to_string())
                                .unwrap_or_else(|| target.clone());
                            let exe_name = target_path
                                .file_name()
                                .map(|s| s.to_string_lossy().to_string())
                                .unwrap_or_default();
                            out.push(InstalledApp {
                                name,
                                exe_name,
                                install_dir: target_path.parent().map(Path::to_path_buf),
                                exe_path: target_path,
                                source: InventorySource::StartMenu,
                                app_id: None,
                            });
                        }
                    }
                }
            }
        }
    }
    out
}

/// Scans a single `PATH` directory (non-recursively) for `.exe` tools.
pub fn scan_path_dir(dir: &Path) -> Vec<InstalledApp> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
        {
            let exe_name = path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            let name = path
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| exe_name.clone());
            out.push(InstalledApp {
                name,
                exe_name,
                exe_path: path,
                install_dir: Some(dir.to_path_buf()),
                source: InventorySource::PathTool,
                app_id: None,
            });
        }
    }
    out
}

/// Pure-Rust MS-SHLLINK (`.lnk`) local base path extractor (zero COM / zero subprocesses).
/// Supports ShellLinkHeader (76 bytes) + optional LinkTargetIDList + LinkInfo LocalBasePath(Unicode).
pub fn parse_lnk_target(data: &[u8]) -> Option<String> {
    if data.len() < 76 {
        return None;
    }
    // HeaderSize == 0x4C (76)
    let header_size = u32::from_le_bytes(data[0..4].try_into().ok()?);
    if header_size != 0x4C {
        return None;
    }
    let link_flags = u32::from_le_bytes(data[0x14..0x18].try_into().ok()?);
    let has_link_target_id_list = (link_flags & 0x01) != 0;
    let has_link_info = (link_flags & 0x02) != 0;

    let mut offset = 76usize;
    if has_link_target_id_list {
        if offset + 2 > data.len() {
            return None;
        }
        let id_list_size = u16::from_le_bytes(data[offset..offset + 2].try_into().ok()?) as usize;
        offset = offset.checked_add(2 + id_list_size)?;
    }

    if has_link_info && offset + 28 <= data.len() {
        let link_info_size = u32::from_le_bytes(data[offset..offset + 4].try_into().ok()?) as usize;
        let link_info_hdr_size =
            u32::from_le_bytes(data[offset + 4..offset + 8].try_into().ok()?) as usize;
        let link_info_flags = u32::from_le_bytes(data[offset + 8..offset + 12].try_into().ok()?);
        let volume_id_and_local_base_path = (link_info_flags & 0x01) != 0;
        if volume_id_and_local_base_path && offset + link_info_size <= data.len() {
            // Prefer Unicode LocalBasePathOffsetUnicode at offset+28 when HeaderSize >= 0x24
            if link_info_hdr_size >= 0x24 && offset + 32 <= data.len() {
                let unicode_off =
                    u32::from_le_bytes(data[offset + 28..offset + 32].try_into().ok()?) as usize;
                if unicode_off > 0 && offset + unicode_off < offset + link_info_size {
                    if let Some(s) = read_utf16_z(&data[offset + unicode_off..offset + link_info_size])
                    {
                        if !s.is_empty() {
                            return Some(s);
                        }
                    }
                }
            }
            let local_base_off =
                u32::from_le_bytes(data[offset + 16..offset + 20].try_into().ok()?) as usize;
            if local_base_off > 0 && offset + local_base_off < offset + link_info_size {
                if let Some(s) = read_ascii_z(&data[offset + local_base_off..offset + link_info_size])
                {
                    if !s.is_empty() {
                        return Some(s);
                    }
                }
            }
        }
    }
    None
}

fn read_ascii_z(slice: &[u8]) -> Option<String> {
    let end = slice.iter().position(|&b| b == 0)?;
    Some(String::from_utf8_lossy(&slice[..end]).to_string())
}

fn read_utf16_z(slice: &[u8]) -> Option<String> {
    let mut units = Vec::new();
    let mut i = 0usize;
    while i + 1 < slice.len() {
        let u = u16::from_le_bytes([slice[i], slice[i + 1]]);
        if u == 0 {
            return Some(String::from_utf16_lossy(&units));
        }
        units.push(u);
        i += 2;
    }
    None
}

/// Parses Steam `libraryfolders.vdf` text and returns all library root paths.
pub fn parse_steam_libraryfolders_vdf(vdf_content: &str) -> Vec<PathBuf> {
    let mut libs = Vec::new();
    for line in vdf_content.lines() {
        let tokens = extract_vdf_quoted_tokens(line);
        if tokens.len() >= 2 && tokens[0].eq_ignore_ascii_case("path") {
            let unescaped = tokens[1].replace("\\\\", "\\");
            if !unescaped.is_empty() {
                libs.push(PathBuf::from(unescaped));
            }
        }
    }
    libs
}

/// Parsed fields from a Steam `appmanifest_<appid>.acf` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteamManifest {
    pub app_id: String,
    pub name: String,
    pub install_dir: String,
}

/// Parses a Steam `appmanifest_*.acf` file.
pub fn parse_steam_appmanifest_acf(acf_content: &str) -> Option<SteamManifest> {
    let mut app_id = None;
    let mut name = None;
    let mut install_dir = None;

    for line in acf_content.lines() {
        let tokens = extract_vdf_quoted_tokens(line);
        if tokens.len() >= 2 {
            if tokens[0].eq_ignore_ascii_case("appid") {
                app_id = Some(tokens[1].clone());
            } else if tokens[0].eq_ignore_ascii_case("name") {
                name = Some(tokens[1].clone());
            } else if tokens[0].eq_ignore_ascii_case("installdir") {
                install_dir = Some(tokens[1].clone());
            }
        }
    }

    Some(SteamManifest {
        app_id: app_id?,
        name: name?,
        install_dir: install_dir?,
    })
}

fn extract_vdf_quoted_tokens(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut escaped = false;
    for ch in line.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && in_quotes {
            current.push(ch);
            escaped = true;
            continue;
        }
        if ch == '"' {
            if in_quotes {
                tokens.push(std::mem::take(&mut current));
                in_quotes = false;
            } else {
                in_quotes = true;
            }
        } else if in_quotes {
            current.push(ch);
        }
    }
    tokens
}

/// Scans Steam libraries listed in `vdf_path` and discovers installed Steam titles.
pub fn scan_steam_from_vdf(vdf_path: &Path) -> Vec<InstalledApp> {
    let Ok(vdf_text) = std::fs::read_to_string(vdf_path) else {
        return Vec::new();
    };
    let mut libs = parse_steam_libraryfolders_vdf(&vdf_text);
    if libs.is_empty() {
        if let Some(steam_root) = vdf_path.parent().and_then(Path::parent) {
            libs.push(steam_root.to_path_buf());
        }
    }

    let mut out = Vec::new();
    for lib in libs {
        let steamapps = lib.join("steamapps");
        let Ok(entries) = std::fs::read_dir(&steamapps) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            let is_acf = p
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("appmanifest_") && n.ends_with(".acf"));
            if !is_acf {
                continue;
            }
            let Ok(acf_text) = std::fs::read_to_string(&p) else {
                continue;
            };
            let Some(manifest) = parse_steam_appmanifest_acf(&acf_text) else {
                continue;
            };
            let game_dir = steamapps.join("common").join(&manifest.install_dir);
            let exe_path = find_primary_exe_in_dir(&game_dir).unwrap_or_else(|| game_dir.clone());
            let exe_name = exe_path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            out.push(InstalledApp {
                name: manifest.name,
                exe_name,
                exe_path,
                install_dir: Some(game_dir),
                source: InventorySource::Steam,
                app_id: Some(manifest.app_id),
            });
        }
    }
    out
}

#[derive(Debug, Deserialize)]
struct EpicItemManifest {
    #[serde(rename = "DisplayName")]
    display_name: Option<String>,
    #[serde(rename = "InstallLocation")]
    install_location: Option<String>,
    #[serde(rename = "LaunchExecutable")]
    launch_executable: Option<String>,
    #[serde(rename = "AppName")]
    app_name: Option<String>,
}

/// Parses an Epic Games Launcher `.item` JSON manifest.
pub fn parse_epic_item_manifest(json_str: &str) -> Option<InstalledApp> {
    let parsed: EpicItemManifest = serde_json::from_str(json_str).ok()?;
    let name = parsed.display_name?;
    let install_loc = parsed.install_location?;
    let launch_exe = parsed.launch_executable.unwrap_or_default();
    let install_dir = PathBuf::from(&install_loc);
    let exe_path = if launch_exe.is_empty() {
        install_dir.clone()
    } else {
        install_dir.join(&launch_exe)
    };
    let exe_name = exe_path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();

    Some(InstalledApp {
        name,
        exe_name,
        exe_path,
        install_dir: Some(install_dir),
        source: InventorySource::Epic,
        app_id: parsed.app_name,
    })
}

/// Scans an Epic `.item` manifests directory.
pub fn scan_epic_manifests_dir(dir: &Path) -> Vec<InstalledApp> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("item"))
        {
            if let Ok(raw) = std::fs::read_to_string(&p) {
                if let Some(app) = parse_epic_item_manifest(&raw) {
                    out.push(app);
                }
            }
        }
    }
    out
}

/// Scans GOG Galaxy installed games from `HKLM\SOFTWARE\WOW6432Node\GOG.com\Games\*`.
pub fn scan_gog_registry() -> Vec<InstalledApp> {
    let mut out = Vec::new();
    for base in [
        r"SOFTWARE\WOW6432Node\GOG.com\Games",
        r"SOFTWARE\GOG.com\Games",
    ] {
        let wide_base = to_wide_null(base);
        let mut hbase = HKEY::default();
        // SAFETY: `HKEY_LOCAL_MACHINE` is a predefined root key and `wide_base` is null-terminated.
        if unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(wide_base.as_ptr()), 0, KEY_READ, &mut hbase) }.0
            != 0
        {
            continue;
        }
        let mut idx = 0u32;
        loop {
            let mut sub_buf = [0u16; 260];
            let mut sub_len = sub_buf.len() as u32;
            // SAFETY: `hbase` is open and `sub_buf` is a writable 260-wchar buffer.
            let err = unsafe {
                RegEnumKeyExW(
                    hbase,
                    idx,
                    PWSTR(sub_buf.as_mut_ptr()),
                    &mut sub_len,
                    None,
                    PWSTR::null(),
                    None,
                    None,
                )
            };
            if err.0 != 0 {
                break;
            }
            let sub_name = String::from_utf16_lossy(&sub_buf[..sub_len as usize]);
            let full = format!("{base}\\{sub_name}");
            let wide_full = to_wide_null(&full);
            let mut hgame = HKEY::default();
            // SAFETY: `wide_full` is null-terminated; opens read-only subkey.
            if unsafe {
                RegOpenKeyExW(
                    HKEY_LOCAL_MACHINE,
                    PCWSTR(wide_full.as_ptr()),
                    0,
                    KEY_READ,
                    &mut hgame,
                )
            }
            .0 == 0
            {
                let name = query_reg_sz(hgame, "gameName");
                let exe = query_reg_sz(hgame, "exe");
                let path = query_reg_sz(hgame, "path");
                // SAFETY: `hgame` was opened by `RegOpenKeyExW`.
                unsafe {
                    let _ = RegCloseKey(hgame);
                }
                if let (Some(name), Some(exe_str)) = (name, exe) {
                    let exe_path = PathBuf::from(&exe_str);
                    let exe_name = exe_path
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default();
                    out.push(InstalledApp {
                        name,
                        exe_name,
                        exe_path,
                        install_dir: path.map(PathBuf::from),
                        source: InventorySource::Gog,
                        app_id: Some(sub_name),
                    });
                }
            }
            idx += 1;
        }
        // SAFETY: `hbase` was opened by `RegOpenKeyExW`.
        unsafe {
            let _ = RegCloseKey(hbase);
        }
    }
    out
}

fn query_reg_sz(hkey: HKEY, name: &str) -> Option<String> {
    let wide = to_wide_null(name);
    let mut ty = REG_VALUE_TYPE::default();
    let mut bytes = 0u32;
    // SAFETY: Sizing query with `None` data pointer returns required byte length.
    if unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(wide.as_ptr()),
            None,
            Some(&mut ty),
            None,
            Some(&mut bytes),
        )
    }
    .0 != 0
        || ty != REG_SZ
        || bytes == 0
    {
        return None;
    }
    let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
    let mut actual = (buf.len() * 2) as u32;
    // SAFETY: `buf` provides `actual` writable bytes for `RegQueryValueExW`.
    if unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(wide.as_ptr()),
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut actual),
        )
    }
    .0 == 0
    {
        Some(from_wide_slice(&buf))
    } else {
        None
    }
}

fn find_primary_exe_in_dir(dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file()
            && p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
        {
            candidates.push(p);
        }
    }
    candidates.sort();
    candidates.into_iter().next()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_synthetic_lnk(target_ascii: &str) -> Vec<u8> {
        let mut buf = vec![0u8; 76];
        buf[0..4].copy_from_slice(&0x4Cu32.to_le_bytes()); // HeaderSize
        buf[0x14..0x18].copy_from_slice(&0x02u32.to_le_bytes()); // HasLinkInfo
        let local_base_offset = 0x1Cu32;
        let mut path_bytes = target_ascii.as_bytes().to_vec();
        path_bytes.push(0);
        let link_info_size = local_base_offset + path_bytes.len() as u32;
        let mut link_info = vec![0u8; local_base_offset as usize];
        link_info[0..4].copy_from_slice(&link_info_size.to_le_bytes());
        link_info[4..8].copy_from_slice(&0x1Cu32.to_le_bytes()); // HeaderSize
        link_info[8..12].copy_from_slice(&0x01u32.to_le_bytes()); // VolumeIDAndLocalBasePath
        link_info[16..20].copy_from_slice(&local_base_offset.to_le_bytes());
        link_info.extend_from_slice(&path_bytes);
        buf.extend_from_slice(&link_info);
        buf
    }

    #[test]
    fn parse_synthetic_lnk_and_scan_start_menu() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let lnk_bytes = build_synthetic_lnk(r"C:\Tools\blender.exe");
        assert_eq!(
            parse_lnk_target(&lnk_bytes).as_deref(),
            Some(r"C:\Tools\blender.exe")
        );

        let lnk_path = tmp.path().join("Blender.lnk");
        std::fs::write(&lnk_path, &lnk_bytes).expect("write lnk");
        let apps = scan_start_menu_dir(tmp.path());
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].name, "Blender");
        assert_eq!(apps[0].exe_name, "blender.exe");
        assert_eq!(apps[0].source, InventorySource::StartMenu);
    }

    #[test]
    fn parse_steam_vdf_acf_and_epic_item() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let lib_dir = tmp.path().join("SteamLib");
        let common_game = lib_dir.join("steamapps").join("common").join("Factorio");
        std::fs::create_dir_all(&common_game).expect("create game dir");
        std::fs::write(common_game.join("factorio.exe"), b"MZ").expect("write dummy exe");

        let vdf_path = lib_dir.join("steamapps").join("libraryfolders.vdf");
        let escaped_lib = lib_dir.to_string_lossy().replace('\\', "\\\\");
        let vdf = format!(
            "\"libraryfolders\"\n{{\n  \"0\"\n  {{\n    \"path\" \"{escaped_lib}\"\n  }}\n}}\n"
        );
        std::fs::write(&vdf_path, vdf).expect("write vdf");

        let acf = "\"AppState\"\n{\n  \"appid\" \"427520\"\n  \"name\" \"Factorio\"\n  \"installdir\" \"Factorio\"\n}\n";
        std::fs::write(
            lib_dir.join("steamapps").join("appmanifest_427520.acf"),
            acf,
        )
        .expect("write acf");

        let steam_apps = scan_steam_from_vdf(&vdf_path);
        assert_eq!(steam_apps.len(), 1);
        assert_eq!(steam_apps[0].name, "Factorio");
        assert_eq!(steam_apps[0].exe_name, "factorio.exe");
        assert_eq!(steam_apps[0].app_id.as_deref(), Some("427520"));

        let epic_dir = tmp.path().join("Epic");
        std::fs::create_dir_all(&epic_dir).expect("create epic");
        let epic_json = r#"{
            "DisplayName": "Unreal Engine 5",
            "InstallLocation": "C:\\Games\\UE_5.4",
            "LaunchExecutable": "Engine/Binaries/Win64/UnrealEditor.exe",
            "AppName": "UE_5.4"
        }"#;
        std::fs::write(epic_dir.join("ue5.item"), epic_json).expect("write item");

        let epic_apps = scan_epic_manifests_dir(&epic_dir);
        assert_eq!(epic_apps.len(), 1);
        assert_eq!(epic_apps[0].name, "Unreal Engine 5");
        assert_eq!(epic_apps[0].exe_name, "UnrealEditor.exe");
        assert_eq!(epic_apps[0].source, InventorySource::Epic);
    }

    #[test]
    fn live_host_discovery_smoke() {
        let apps = discover_installed_apps();
        // On Windows, PATH always contains at least cmd.exe / system tools.
        assert!(!apps.is_empty());
    }
}
