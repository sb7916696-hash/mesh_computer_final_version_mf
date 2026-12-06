//! Bazel RE-style directory Merkle tree builder (`FileNode`, `DirNode` hashed
//! with BLAKE3) with automatic exclusion of sensitive paths and Windows system
//! directories (`C:\Windows\System32`).

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use mesh_types::v2::DigestHex;
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::store::{BlobKind, CasStore};
use crate::CasError;

/// Leaf file entry in a Bazel RE-style directory Merkle tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileNode {
    pub name: String,
    pub digest: DigestHex,
    pub size: u64,
    pub is_executable: bool,
}

/// Child directory reference in a [`DirNode`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildDirNode {
    pub name: String,
    pub digest: DigestHex,
}

/// Directory node hashed deterministically with BLAKE3 over its sorted children.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DirNode {
    pub files: Vec<FileNode>,
    pub directories: Vec<ChildDirNode>,
}

impl DirNode {
    /// Compute canonical deterministic BLAKE3 digest for this directory node.
    pub fn digest_hex(&self) -> DigestHex {
        let mut sorted = self.clone();
        sorted.files.sort_by(|a, b| a.name.cmp(&b.name));
        sorted.directories.sort_by(|a, b| a.name.cmp(&b.name));

        let mut hasher = blake3::Hasher::new();
        hasher.update(b"mesh-merkle-dir-v2|");
        hasher.update(&(sorted.files.len() as u32).to_be_bytes());
        for f in &sorted.files {
            update_lp(&mut hasher, f.name.as_bytes());
            update_lp(&mut hasher, f.digest.as_bytes());
            hasher.update(&f.size.to_be_bytes());
            hasher.update(&[u8::from(f.is_executable)]);
        }
        hasher.update(&(sorted.directories.len() as u32).to_be_bytes());
        for d in &sorted.directories {
            update_lp(&mut hasher, d.name.as_bytes());
            update_lp(&mut hasher, d.digest.as_bytes());
        }
        hasher.finalize().to_hex().to_string()
    }
}

/// Policy controlling automatic exclusion of sensitive and system paths.
#[derive(Debug, Clone, Default)]
pub struct ExclusionPolicy {
    /// When `false` (default), sensitive paths (`id_rsa`, `.ssh`, `.env`,
    /// browser profiles, credential stores) are excluded unless explicitly opted in.
    pub include_sensitive: bool,
    /// Specific sensitive path substrings/names explicitly opted in by the caller.
    pub opt_in_paths: Vec<String>,
    /// Additional user-configured exclusion patterns (substring/component match).
    pub extra_exclusions: Vec<String>,
}

impl ExclusionPolicy {
    /// Determine whether `path` should be excluded, returning an optional human
    /// reason if excluded.
    pub fn check_exclusion(&self, path: &Path) -> Option<String> {
        let normalized = normalize_path(path);

        // Always exclude Windows system directories (never redistribute).
        if is_windows_system_path(&normalized) {
            return Some("system directory C:\\Windows\\System32 is always excluded".into());
        }

        // User extra exclusions.
        for pattern in &self.extra_exclusions {
            let pat_norm = pattern.replace('\\', "/").to_ascii_lowercase();
            if !pat_norm.is_empty() && normalized.contains(&pat_norm) {
                return Some(format!("matched extra exclusion `{pattern}`"));
            }
        }

        if self.include_sensitive {
            return None;
        }

        // Check explicit opt-ins before applying sensitive exclusions.
        for opt in &self.opt_in_paths {
            let opt_norm = opt.replace('\\', "/").to_ascii_lowercase();
            if !opt_norm.is_empty() && normalized.contains(&opt_norm) {
                return None;
            }
        }

        if let Some(reason) = match_sensitive_path(path, &normalized) {
            return Some(reason.to_string());
        }

        None
    }
}

/// Result of building a Merkle tree from a directory on disk.
#[derive(Debug, Clone)]
pub struct MerkleTree {
    pub root_digest: DigestHex,
    pub directories: HashMap<DigestHex, DirNode>,
    pub file_paths: HashMap<DigestHex, PathBuf>,
    pub excluded_paths: Vec<(PathBuf, String)>,
    pub total_file_bytes: u64,
}

/// Builder for Bazel RE-style directory Merkle trees.
pub struct MerkleTreeBuilder;

impl MerkleTreeBuilder {
    /// Build a Merkle tree from `root_dir`, optionally persisting file and
    /// directory blobs into `store`.
    pub fn build(
        root_dir: &Path,
        store: Option<&CasStore>,
        policy: &ExclusionPolicy,
    ) -> Result<MerkleTree, CasError> {
        if let Some(reason) = policy.check_exclusion(root_dir) {
            warn!(path = %root_dir.display(), reason = %reason, "excluded Merkle root path");
            return Err(CasError::ExcludedPath(format!(
                "{}: {reason}",
                root_dir.display()
            )));
        }

        let mut directories = HashMap::new();
        let mut file_paths = HashMap::new();
        let mut excluded_paths = Vec::new();
        let mut total_file_bytes = 0u64;

        let root_digest = visit_dir(
            root_dir,
            store,
            policy,
            &mut directories,
            &mut file_paths,
            &mut excluded_paths,
            &mut total_file_bytes,
        )?;

        Ok(MerkleTree {
            root_digest,
            directories,
            file_paths,
            excluded_paths,
            total_file_bytes,
        })
    }
}

fn visit_dir(
    dir: &Path,
    store: Option<&CasStore>,
    policy: &ExclusionPolicy,
    directories: &mut HashMap<DigestHex, DirNode>,
    file_paths: &mut HashMap<DigestHex, PathBuf>,
    excluded_paths: &mut Vec<(PathBuf, String)>,
    total_file_bytes: &mut u64,
) -> Result<DigestHex, CasError> {
    let mut ordered: BTreeMap<String, PathBuf> = BTreeMap::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        ordered.insert(name, entry.path());
    }

    let mut files = Vec::new();
    let mut subdirs = Vec::new();

    for (name, path) in ordered {
        if let Some(reason) = policy.check_exclusion(&path) {
            warn!(path = %path.display(), reason = %reason, "automatically excluded sensitive/system path from Merkle tree");
            excluded_paths.push((path, reason));
            continue;
        }

        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            // Skip symlinks to avoid escaping input root.
            continue;
        }

        if meta.is_dir() {
            let child_digest = visit_dir(
                &path,
                store,
                policy,
                directories,
                file_paths,
                excluded_paths,
                total_file_bytes,
            )?;
            subdirs.push(ChildDirNode {
                name,
                digest: child_digest,
            });
        } else if meta.is_file() {
            let size = meta.len();
            let digest = if let Some(cas) = store {
                cas.put_file(&path, BlobKind::Regular)?
            } else {
                hash_file_blake3(&path)?
            };
            let is_executable = is_executable_file(&name, &meta);
            *total_file_bytes = total_file_bytes.saturating_add(size);
            file_paths.insert(digest.clone(), path);
            files.push(FileNode {
                name,
                digest,
                size,
                is_executable,
            });
        }
    }

    let node = DirNode {
        files,
        directories: subdirs,
    };
    let digest = node.digest_hex();
    if let Some(cas) = store {
        let serialized = serde_json::to_vec(&node)?;
        let _ = cas.put_bytes(&serialized, BlobKind::Regular)?;
    }
    directories.insert(digest.clone(), node);
    Ok(digest)
}

fn hash_file_blake3(path: &Path) -> Result<DigestHex, CasError> {
    use std::io::Read;
    let mut f = fs::File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

fn is_executable_file(name: &str, _meta: &fs::Metadata) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".exe")
        || lower.ends_with(".bat")
        || lower.ends_with(".cmd")
        || lower.ends_with(".ps1")
        || lower.ends_with(".sh")
}

fn normalize_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase()
}

fn is_windows_system_path(normalized: &str) -> bool {
    let trimmed = normalized.trim_start_matches("//?/");
    trimmed == "c:/windows/system32"
        || trimmed.starts_with("c:/windows/system32/")
        || trimmed == "/windows/system32"
        || trimmed.starts_with("/windows/system32/")
}

fn match_sensitive_path(path: &Path, normalized: &str) -> Option<&'static str> {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    // SSH keys & config
    if matches!(
        file_name.as_str(),
        ".ssh"
            | "id_rsa"
            | "id_rsa.pub"
            | "id_ed25519"
            | "id_ed25519.pub"
            | "id_ecdsa"
            | "id_dsa"
            | "authorized_keys"
            | "known_hosts"
    ) || normalized.contains("/.ssh/")
    {
        return Some("SSH key or .ssh directory");
    }

    // .env files
    if file_name == ".env" || file_name.starts_with(".env.") {
        return Some(".env secret file");
    }

    // Browser profiles
    let browser_markers = [
        "/google/chrome/user data",
        "/microsoft/edge/user data",
        "/mozilla/firefox/profiles",
        "/bravesoftware/brave-browser/user data",
        "/appdata/local/google/chrome",
        "/appdata/local/microsoft/edge",
        "/appdata/roaming/mozilla/firefox",
        "/user data/default",
    ];
    if browser_markers.iter().any(|m| normalized.contains(m))
        || matches!(
            file_name.as_str(),
            "login data" | "cookies" | "key4.db" | "logins.json"
        )
    {
        return Some("browser profile / credential database");
    }

    // Credential stores
    let cred_markers = [
        "/.aws",
        "/.azure",
        "/.kube",
        "/.gnupg",
        "/.docker/config.json",
        "/windows/credentials",
        "/appdata/local/microsoft/credentials",
        "/appdata/roaming/microsoft/credentials",
        "/appdata/roaming/microsoft/vault",
    ];
    if cred_markers.iter().any(|m| normalized.contains(m))
        || matches!(
            file_name.as_str(),
            ".netrc" | "_netrc" | ".git-credentials" | ".npmrc" | ".pypirc" | "credentials.json"
        )
    {
        return Some("credential store");
    }

    None
}

fn update_lp(hasher: &mut blake3::Hasher, bytes: &[u8]) {
    hasher.update(&(bytes.len() as u32).to_be_bytes());
    hasher.update(bytes);
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn merkle_tree_is_deterministic_and_excludes_sensitive_and_system32() {
        let dir = tempdir().unwrap();
        let root = dir.path();

        fs::write(root.join("main.py"), b"print('hello')").unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/util.py"), b"x = 1").unwrap();

        // Sensitive files & dirs that must be excluded by default.
        fs::create_dir_all(root.join(".ssh")).unwrap();
        fs::write(root.join(".ssh/id_rsa"), b"PRIVATE KEY").unwrap();
        fs::write(root.join(".env"), b"SECRET=1234").unwrap();
        fs::write(root.join(".env.production"), b"SECRET=prod").unwrap();
        fs::create_dir_all(root.join("Google/Chrome/User Data/Default")).unwrap();
        fs::write(
            root.join("Google/Chrome/User Data/Default/Login Data"),
            b"sqlite",
        )
        .unwrap();
        fs::create_dir_all(root.join(".aws")).unwrap();
        fs::write(root.join(".aws/credentials"), b"aws_secret").unwrap();

        let cas_dir = tempdir().unwrap();
        let store = CasStore::open(cas_dir.path()).unwrap();

        let tree1 =
            MerkleTreeBuilder::build(root, Some(&store), &ExclusionPolicy::default()).unwrap();
        let tree2 =
            MerkleTreeBuilder::build(root, None, &ExclusionPolicy::default()).unwrap();

        assert_eq!(tree1.root_digest, tree2.root_digest);
        assert_eq!(tree1.file_paths.len(), 2);
        assert!(!tree1.excluded_paths.is_empty());

        // Verify System32 is always excluded, even if include_sensitive is true.
        let permissive = ExclusionPolicy {
            include_sensitive: true,
            ..Default::default()
        };
        assert!(permissive
            .check_exclusion(Path::new(r"C:\Windows\System32\kernel32.dll"))
            .is_some());
        assert!(permissive
            .check_exclusion(Path::new(r"c:\windows\system32"))
            .is_some());

        // Verify explicit opt-in allows `.env` if caller requests it.
        let opt_in = ExclusionPolicy {
            include_sensitive: false,
            opt_in_paths: vec![".env".to_string()],
            extra_exclusions: Vec::new(),
        };
        let tree_opt_in = MerkleTreeBuilder::build(root, None, &opt_in).unwrap();
        assert_ne!(tree_opt_in.root_digest, tree1.root_digest);
        assert!(tree_opt_in.file_paths.len() > tree1.file_paths.len());
    }
}
