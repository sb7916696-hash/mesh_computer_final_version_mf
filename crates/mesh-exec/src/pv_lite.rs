//! PV-Lite environment virtualization (Section 12.2, Phases 2–4, no injection):
//! - Path mapping (`from_prefix -> to_prefix` argument, cwd, and env rewriting)
//! - Sensitive path exclusion (`*.pem`, `.ssh`, `.env`, credential stores)
//! - Access manifest builder (excluding Windows system DLLs)
//! - `CaptureWrites(cwd)` output enumerator & atomic `--no-clobber` conflict policy

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use mesh_types::v2::{CommandSpec, PathMapRule};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::ExecError;

/// Reason a path was automatically excluded from an input/output manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SensitiveExclusionReason {
    SshKey,
    PemOrKeyMaterial,
    EnvFile,
    BrowserProfileOrCookies,
    CredentialStore,
    CloudCredentials,
}

/// Warning recorded when a sensitive path is automatically excluded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExcludedPathWarning {
    pub path: String,
    pub reason: SensitiveExclusionReason,
    pub message: String,
}

/// Check if `path` matches sensitive credential/secret locations unless explicitly declared.
pub fn check_sensitive_path(
    path: &Path,
    explicitly_declared: &[PathBuf],
) -> Option<SensitiveExclusionReason> {
    if explicitly_declared.iter().any(|d| paths_match(d, path)) {
        return None;
    }

    let normalized = normalize_slashes(&path.to_string_lossy()).to_ascii_lowercase();
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    // `.env` files unless explicitly declared
    if file_name == ".env" || file_name.starts_with(".env.") {
        return Some(SensitiveExclusionReason::EnvFile);
    }

    // Key / certificate material
    for ext in [".pem", ".key", ".pfx", ".p12", ".jks", ".kdbx"] {
        if file_name.ends_with(ext) {
            return Some(SensitiveExclusionReason::PemOrKeyMaterial);
        }
    }

    // SSH keys & directory
    if normalized.contains("/.ssh/")
        || normalized.ends_with("/.ssh")
        || file_name.starts_with("id_rsa")
        || file_name.starts_with("id_ed25519")
        || file_name.starts_with("id_ecdsa")
        || file_name == "authorized_keys"
    {
        return Some(SensitiveExclusionReason::SshKey);
    }

    // Cloud/CLI credential directories
    for marker in ["/.aws/", "/.kube/", "/.gnupg/", "/.azure/", "/.docker/"] {
        if normalized.contains(marker) {
            return Some(SensitiveExclusionReason::CloudCredentials);
        }
    }

    // Windows credential stores / SAM / vaults
    for cred_marker in [
        "/microsoft/credentials/",
        "/microsoft/vault/",
        "/microsoft/protect/",
        "/config/sam",
        "ntds.dit",
    ] {
        if normalized.contains(cred_marker) {
            return Some(SensitiveExclusionReason::CredentialStore);
        }
    }

    // Browser profile / cookies / login databases
    for browser_marker in [
        "/google/chrome/user data/",
        "/microsoft/edge/user data/",
        "/mozilla/firefox/profiles/",
    ] {
        if normalized.contains(browser_marker) {
            return Some(SensitiveExclusionReason::BrowserProfileOrCookies);
        }
    }
    if matches!(
        file_name.as_str(),
        "login data" | "cookies" | "cookies.sqlite" | "logins.json" | "key4.db"
    ) {
        return Some(SensitiveExclusionReason::BrowserProfileOrCookies);
    }

    None
}

/// Returns `true` if `path` resides under the Windows OS directory (`C:\Windows\*`)
/// and must never be redistributed across workers.
pub fn is_windows_system_path(path: &Path) -> bool {
    let norm = normalize_slashes(&path.to_string_lossy()).to_ascii_lowercase();
    norm.starts_with("c:/windows/")
        || norm == "c:/windows"
        || norm.contains(":/windows/system32/")
        || norm.contains(":/windows/syswow64/")
        || norm.contains(":/windows/winsxs/")
}

fn normalize_slashes(s: &str) -> String {
    s.replace('\\', "/")
}

fn paths_match(a: &Path, b: &Path) -> bool {
    normalize_slashes(&a.to_string_lossy())
        .eq_ignore_ascii_case(&normalize_slashes(&b.to_string_lossy()))
}

/// Build default `PathMapRule` entries mapping the initiator's `origin_cwd`
/// into `jail_work_dir`, followed by any caller-supplied rules.
pub fn build_path_map(
    origin_cwd: &str,
    jail_work_dir: &Path,
    extra_rules: &[PathMapRule],
) -> Vec<PathMapRule> {
    let mut rules = Vec::with_capacity(extra_rules.len() + 1);
    if !origin_cwd.is_empty() {
        rules.push(PathMapRule {
            from_prefix: origin_cwd.to_string(),
            to_prefix: jail_work_dir.to_string_lossy().to_string(),
        });
    }
    rules.extend(extra_rules.iter().cloned());
    // Longest prefix first so specific subdirectories win over drive roots.
    rules.sort_by_key(|a| std::cmp::Reverse(a.from_prefix.len()));
    rules
}

/// Rewrite a single path string using `rules` (`from_prefix -> to_prefix`).
///
/// Comparison is slash-agnostic (`/` vs `\`) and case-insensitive on Windows
/// prefixes, preserving the target prefix's separator style for any suffix.
pub fn rewrite_path_str(input: &str, rules: &[PathMapRule]) -> String {
    let norm_in = normalize_slashes(input);
    for rule in rules {
        if rule.from_prefix.is_empty() {
            continue;
        }
        let norm_from = normalize_slashes(&rule.from_prefix)
            .trim_end_matches('/')
            .to_string();
        if norm_from.is_empty() {
            continue;
        }
        if norm_in.len() >= norm_from.len() {
            let (prefix, rest) = norm_in.split_at(norm_from.len());
            if prefix.eq_ignore_ascii_case(&norm_from)
                && (rest.is_empty() || rest.starts_with('/'))
            {
                let to_clean = rule.to_prefix.trim_end_matches(['\\', '/']);
                let sep = if rule.to_prefix.contains('\\') || !rule.to_prefix.contains('/') {
                    '\\'
                } else {
                    '/'
                };
                if rest.is_empty() {
                    return to_clean.to_string();
                }
                let trimmed_rest = rest.trim_start_matches('/');
                let converted_rest = if sep == '\\' {
                    trimmed_rest.replace('/', "\\")
                } else {
                    trimmed_rest.to_string()
                };
                return format!("{to_clean}{sep}{converted_rest}");
            }
        }
    }
    input.to_string()
}

/// Rewrite a CLI argument that may be a bare path, `--flag=PATH`, `-IPATH`, or `@PATH`.
pub fn rewrite_arg(arg: &str, rules: &[PathMapRule]) -> String {
    if let Some((flag, val)) = arg.split_once('=') {
        let rewritten = rewrite_path_str(val, rules);
        return format!("{flag}={rewritten}");
    }
    if let Some(rest) = arg.strip_prefix('@') {
        return format!("@{}", rewrite_path_str(rest, rules));
    }
    for prefix in ["-I", "-L", "/I", "/Fo", "/Fe", "/Fd"] {
        if let Some(rest) = arg.strip_prefix(prefix) {
            if !rest.is_empty() {
                let rewritten = rewrite_path_str(rest, rules);
                if rewritten != rest {
                    return format!("{prefix}{rewritten}");
                }
            }
        }
    }
    rewrite_path_str(arg, rules)
}

/// Rewrite `argv`, `env`, and `cwd` in a `CommandSpec` using `rules`.
pub fn rewrite_command(cmd: &CommandSpec, rules: &[PathMapRule]) -> CommandSpec {
    let mut effective_rules = Vec::with_capacity(rules.len() + cmd.path_map.len());
    effective_rules.extend(rules.iter().cloned());
    effective_rules.extend(cmd.path_map.iter().cloned());
    effective_rules.sort_by_key(|a| std::cmp::Reverse(a.from_prefix.len()));

    let argv = cmd
        .argv
        .iter()
        .map(|a| rewrite_arg(a, &effective_rules))
        .collect();
    let env = cmd
        .env
        .iter()
        .map(|(k, v)| (k.clone(), rewrite_path_str(v, &effective_rules)))
        .collect();
    let cwd = if cmd.cwd.is_empty() {
        String::new()
    } else {
        rewrite_path_str(&cmd.cwd, &effective_rules)
    };

    CommandSpec {
        argv,
        env,
        cwd,
        path_map: effective_rules,
    }
}

/// Check if an executable is on the deny list of tools sensitive to path relocation.
pub fn is_absolute_path_sensitive_tool(exe_name: &str, deny_list: &[String]) -> bool {
    let base = Path::new(exe_name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(exe_name);
    deny_list
        .iter()
        .any(|d| d.eq_ignore_ascii_case(base) || d.eq_ignore_ascii_case(exe_name))
}

/// Learned/declared PV-Lite access manifest for a task.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AccessManifest {
    pub exe_path: PathBuf,
    pub read_files: Vec<PathBuf>,
    pub written_files: Vec<PathBuf>,
    pub dll_closure: Vec<PathBuf>,
    pub cwd: PathBuf,
    pub env_vars_read: Vec<String>,
    pub excluded_sensitive: Vec<ExcludedPathWarning>,
}

/// Builder for `AccessManifest` enforcing system-DLL and sensitive-path exclusions.
#[derive(Debug, Default)]
pub struct AccessManifestBuilder {
    exe_path: PathBuf,
    cwd: PathBuf,
    explicitly_declared: Vec<PathBuf>,
    read_files: BTreeSet<PathBuf>,
    written_files: BTreeSet<PathBuf>,
    dll_closure: BTreeSet<PathBuf>,
    env_vars_read: BTreeSet<String>,
    excluded_sensitive: Vec<ExcludedPathWarning>,
}

impl AccessManifestBuilder {
    pub fn new(exe_path: impl Into<PathBuf>, cwd: impl Into<PathBuf>) -> Self {
        Self {
            exe_path: exe_path.into(),
            cwd: cwd.into(),
            ..Default::default()
        }
    }

    /// Explicitly allow a sensitive path (e.g., an explicitly declared `.env`).
    pub fn allow_declared_sensitive(&mut self, path: impl Into<PathBuf>) {
        self.explicitly_declared.push(path.into());
    }

    pub fn add_read_file(&mut self, path: impl Into<PathBuf>) {
        let p = path.into();
        if is_windows_system_path(&p) {
            return;
        }
        if let Some(reason) = check_sensitive_path(&p, &self.explicitly_declared) {
            self.record_exclusion(&p, reason);
            return;
        }
        self.read_files.insert(p);
    }

    pub fn add_written_file(&mut self, path: impl Into<PathBuf>) {
        let p = path.into();
        if let Some(reason) = check_sensitive_path(&p, &self.explicitly_declared) {
            self.record_exclusion(&p, reason);
            return;
        }
        self.written_files.insert(p);
    }

    pub fn add_dll(&mut self, path: impl Into<PathBuf>) {
        let p = path.into();
        if is_windows_system_path(&p) {
            return;
        }
        if let Some(reason) = check_sensitive_path(&p, &self.explicitly_declared) {
            self.record_exclusion(&p, reason);
            return;
        }
        self.dll_closure.insert(p);
    }

    pub fn add_env_var(&mut self, name: impl Into<String>) {
        self.env_vars_read.insert(name.into());
    }

    fn record_exclusion(&mut self, path: &Path, reason: SensitiveExclusionReason) {
        let msg = format!(
            "excluded sensitive path '{}' from manifest ({reason:?})",
            path.display()
        );
        warn!(path = %path.display(), ?reason, "automatic sensitive path exclusion");
        self.excluded_sensitive.push(ExcludedPathWarning {
            path: path.to_string_lossy().to_string(),
            reason,
            message: msg,
        });
    }

    pub fn build(self) -> AccessManifest {
        AccessManifest {
            exe_path: self.exe_path,
            read_files: self.read_files.into_iter().collect(),
            written_files: self.written_files.into_iter().collect(),
            dll_closure: self.dll_closure.into_iter().collect(),
            cwd: self.cwd,
            env_vars_read: self.env_vars_read.into_iter().collect(),
            excluded_sensitive: self.excluded_sensitive,
        }
    }
}

/// Snapshot of a single file prior to task execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileSnapshotEntry {
    pub size: u64,
    pub modified_ns: u128,
    pub hash_hex: String,
}

/// Directory snapshot keyed by path relative to `cwd`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OutputSnapshot {
    pub entries: BTreeMap<PathBuf, FileSnapshotEntry>,
}

/// Captured created/modified file under `cwd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapturedOutput {
    pub relative_path: PathBuf,
    pub full_path: PathBuf,
    pub size_bytes: u64,
    pub digest_hex: String,
}

/// Capture a pre-execution snapshot of `cwd` for `CaptureWrites(cwd)` diffing.
pub fn capture_snapshot(cwd: &Path) -> Result<OutputSnapshot, ExecError> {
    let mut entries = BTreeMap::new();
    if !cwd.exists() {
        return Ok(OutputSnapshot { entries });
    }
    walk_dir_files(cwd, cwd, &mut |rel, full| {
        if check_sensitive_path(full, &[]).is_some() {
            return Ok(());
        }
        let bytes = std::fs::read(full)?;
        let meta = std::fs::metadata(full)?;
        let modified_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let hash_hex = blake3::hash(&bytes).to_hex().to_string();
        entries.insert(
            rel.to_path_buf(),
            FileSnapshotEntry {
                size: meta.len(),
                modified_ns,
                hash_hex,
            },
        );
        Ok(())
    })?;
    Ok(OutputSnapshot { entries })
}

/// Enumerate all files created or modified under `cwd` relative to `baseline`.
///
/// If `baseline` is `None`, every non-sensitive file under `cwd` is returned.
pub fn capture_writes(
    cwd: &Path,
    baseline: Option<&OutputSnapshot>,
) -> Result<Vec<CapturedOutput>, ExecError> {
    let mut outputs = Vec::new();
    if !cwd.exists() {
        return Ok(outputs);
    }
    walk_dir_files(cwd, cwd, &mut |rel, full| {
        if let Some(reason) = check_sensitive_path(full, &[]) {
            warn!(path = %full.display(), ?reason, "excluding sensitive file from captured writes");
            return Ok(());
        }
        let bytes = std::fs::read(full)?;
        let digest_hex = blake3::hash(&bytes).to_hex().to_string();
        let size_bytes = bytes.len() as u64;

        let changed = match baseline.and_then(|b| b.entries.get(rel)) {
            None => true,
            Some(prev) => prev.hash_hex != digest_hex || prev.size != size_bytes,
        };

        if changed {
            outputs.push(CapturedOutput {
                relative_path: rel.to_path_buf(),
                full_path: full.to_path_buf(),
                size_bytes,
                digest_hex,
            });
        }
        Ok(())
    })?;
    Ok(outputs)
}

fn walk_dir_files<F>(root: &Path, dir: &Path, visitor: &mut F) -> Result<(), ExecError>
where
    F: FnMut(&Path, &Path) -> Result<(), ExecError>,
{
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .collect();
    entries.sort();

    for path in entries {
        if path.is_dir() {
            walk_dir_files(root, &path, visitor)?;
        } else if path.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| ExecError::InvalidPath(e.to_string()))?;
            visitor(rel, &path)?;
        }
    }
    Ok(())
}

/// Conflict policy when restoring outputs onto the initiator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ConflictPolicy {
    /// Default `--no-clobber`: never overwrite an existing file at destination.
    #[default]
    NoClobber,
    /// Overwrite destination files atomically.
    Overwrite,
    /// Rename incoming output with `.mesh_out_<n>` suffix on conflict.
    RenameWithSuffix,
}

/// Summary of applying staged outputs into `target_dir`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyReport {
    pub written: Vec<PathBuf>,
    pub skipped_conflicts: Vec<PathBuf>,
    pub renamed: Vec<(PathBuf, PathBuf)>,
}

/// Verify relative path stays inside `target_dir` without `..` or root prefixes.
pub fn validate_relative_output_path(rel: &Path) -> Result<(), ExecError> {
    if rel.is_absolute() {
        return Err(ExecError::InvalidPath(format!(
            "output path must be relative: {}",
            rel.display()
        )));
    }
    for comp in rel.components() {
        match comp {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ExecError::InvalidPath(format!(
                    "output path contains forbidden traversal component: {}",
                    rel.display()
                )));
            }
            Component::CurDir | Component::Normal(_) => {}
        }
    }
    Ok(())
}

/// Atomically materialize verified outputs `(relative_path, bytes, expected_blake3_hex)`
/// into `target_dir` enforcing `policy` (default `--no-clobber`).
pub fn apply_outputs_atomically(
    outputs: &[(PathBuf, Vec<u8>, String)],
    target_dir: &Path,
    policy: ConflictPolicy,
) -> Result<ApplyReport, ExecError> {
    std::fs::create_dir_all(target_dir)?;
    let mut report = ApplyReport::default();

    for (rel, data, expected_digest) in outputs {
        validate_relative_output_path(rel)?;
        let actual_digest = blake3::hash(data).to_hex().to_string();
        if !expected_digest.is_empty() && actual_digest != *expected_digest {
            return Err(ExecError::Cas(format!(
                "BLAKE3 mismatch for '{}': expected {expected_digest}, got {actual_digest}",
                rel.display()
            )));
        }

        let dest = target_dir.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let final_dest = if dest.exists() {
            match policy {
                ConflictPolicy::NoClobber => {
                    report.skipped_conflicts.push(rel.clone());
                    continue;
                }
                ConflictPolicy::Overwrite => dest.clone(),
                ConflictPolicy::RenameWithSuffix => {
                    let renamed = next_non_colliding_path(&dest);
                    let rel_renamed = renamed
                        .strip_prefix(target_dir)
                        .unwrap_or(&renamed)
                        .to_path_buf();
                    report.renamed.push((rel.clone(), rel_renamed));
                    renamed
                }
            }
        } else {
            dest.clone()
        };

        let tmp_name = format!(
            ".mesh_tmp_{}_{}",
            std::process::id(),
            final_dest
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("output")
        );
        let tmp_path = final_dest
            .parent()
            .unwrap_or(target_dir)
            .join(tmp_name);
        std::fs::write(&tmp_path, data)?;
        if final_dest.exists() && policy == ConflictPolicy::Overwrite {
            std::fs::remove_file(&final_dest)?;
        }
        std::fs::rename(&tmp_path, &final_dest)?;
        report.written.push(final_dest);
    }

    Ok(report)
}

fn next_non_colliding_path(dest: &Path) -> PathBuf {
    let stem = dest
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("output");
    let ext = dest.extension().and_then(|s| s.to_str());
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    for idx in 1..10_000u32 {
        let name = match ext {
            Some(e) => format!("{stem}.mesh_{idx}.{e}"),
            None => format!("{stem}.mesh_{idx}"),
        };
        let cand = parent.join(name);
        if !cand.exists() {
            return cand;
        }
    }
    parent.join(format!("{stem}.mesh_overflow"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_mapping_rewrites_args_env_and_cwd() {
        let rules = build_path_map(
            "C:\\Users\\Alice\\proj",
            Path::new("D:\\mesh\\tasks\\t1\\work"),
            &[],
        );
        let mut env = BTreeMap::new();
        env.insert(
            "PROJECT_DATA".to_string(),
            "C:\\Users\\Alice\\proj\\assets".to_string(),
        );
        let cmd = CommandSpec {
            argv: vec![
                "tool.exe".into(),
                "--input=c:/users/alice/proj/in/a.txt".into(),
                "-IC:\\Users\\Alice\\proj\\include".into(),
                "@C:\\Users\\Alice\\proj\\args.rsp".into(),
            ],
            env,
            cwd: "C:\\Users\\Alice\\proj".into(),
            path_map: vec![],
        };
        let rewritten = rewrite_command(&cmd, &rules);
        assert_eq!(rewritten.cwd, "D:\\mesh\\tasks\\t1\\work");
        assert_eq!(
            rewritten.argv[1],
            "--input=D:\\mesh\\tasks\\t1\\work\\in\\a.txt"
        );
        assert_eq!(rewritten.argv[2], "-ID:\\mesh\\tasks\\t1\\work\\include");
        assert_eq!(rewritten.argv[3], "@D:\\mesh\\tasks\\t1\\work\\args.rsp");
        assert_eq!(
            rewritten.env.get("PROJECT_DATA").unwrap(),
            "D:\\mesh\\tasks\\t1\\work\\assets"
        );
    }

    #[test]
    fn sensitive_path_exclusions_and_explicit_env_override() {
        assert_eq!(
            check_sensitive_path(Path::new("C:\\Users\\a\\.ssh\\id_ed25519"), &[]),
            Some(SensitiveExclusionReason::SshKey)
        );
        assert_eq!(
            check_sensitive_path(Path::new("C:\\proj\\cert.pem"), &[]),
            Some(SensitiveExclusionReason::PemOrKeyMaterial)
        );
        let env_path = PathBuf::from("C:\\proj\\.env");
        assert_eq!(
            check_sensitive_path(&env_path, &[]),
            Some(SensitiveExclusionReason::EnvFile)
        );
        assert_eq!(
            check_sensitive_path(&env_path, std::slice::from_ref(&env_path)),
            None
        );

        let mut builder = AccessManifestBuilder::new("C:\\proj\\app.exe", "C:\\proj");
        builder.add_dll("C:\\Windows\\System32\\kernel32.dll");
        builder.add_dll("C:\\proj\\custom.dll");
        builder.add_read_file("C:\\Users\\a\\.ssh\\id_rsa");
        builder.add_read_file("C:\\proj\\input.dat");
        let manifest = builder.build();
        assert_eq!(manifest.dll_closure, vec![PathBuf::from("C:\\proj\\custom.dll")]);
        assert_eq!(manifest.read_files, vec![PathBuf::from("C:\\proj\\input.dat")]);
        assert_eq!(manifest.excluded_sensitive.len(), 1);
    }

    #[test]
    fn capture_writes_and_atomic_no_clobber_restore() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("existing.txt"), b"original").unwrap();
        std::fs::write(work.join(".env"), b"SECRET=1").unwrap();

        let baseline = capture_snapshot(&work).unwrap();
        std::fs::write(work.join("existing.txt"), b"modified").unwrap();
        std::fs::write(work.join("new_out.txt"), b"hello").unwrap();

        let writes = capture_writes(&work, Some(&baseline)).unwrap();
        let rels: Vec<_> = writes.iter().map(|w| w.relative_path.clone()).collect();
        assert_eq!(
            rels,
            vec![PathBuf::from("existing.txt"), PathBuf::from("new_out.txt")]
        );

        // Apply onto destination where `existing.txt` already exists -> NoClobber skips it.
        let dest = dir.path().join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("existing.txt"), b"local_changed").unwrap();

        let payload: Vec<(PathBuf, Vec<u8>, String)> = writes
            .iter()
            .map(|w| {
                let data = std::fs::read(&w.full_path).unwrap();
                (w.relative_path.clone(), data, w.digest_hex.clone())
            })
            .collect();

        let report = apply_outputs_atomically(&payload, &dest, ConflictPolicy::NoClobber).unwrap();
        assert_eq!(report.skipped_conflicts, vec![PathBuf::from("existing.txt")]);
        assert_eq!(std::fs::read(dest.join("existing.txt")).unwrap(), b"local_changed");
        assert_eq!(std::fs::read(dest.join("new_out.txt")).unwrap(), b"hello");
    }
}
