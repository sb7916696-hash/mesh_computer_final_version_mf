//! Task artifacts: the files a task consumes and the files it produces.
//!
//! A task result used to be JSON only, which is enough for a hash or a model
//! answer but loses everything a renderer produces (frames) and everything a
//! training run produces (weights, logs, metrics files). This store is the
//! transfer half of the fabric:
//!
//! * **in** — `payload.inputs` names files that live on the submitting machine.
//!   The coordinator copies them into `<artifact_root>/<task_id>/in/`, and the
//!   worker that claims the task downloads them into its own work directory.
//! * **out** — `payload.outputs` is a list of glob patterns relative to that
//!   work directory. After the task finishes, the worker uploads every match and
//!   the coordinator keeps it under `<artifact_root>/<task_id>/out/`.
//!
//! Paths are validated component by component so a task cannot escape its own
//! directory with `..` or an absolute path.

use std::path::{Component, Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use serde::Serialize;

/// Refuse individual artifacts larger than this. Real renders and checkpoints
/// are big, but a task must not be able to fill the coordinator's disk.
pub const MAX_ARTIFACT_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct ArtifactInfo {
    /// Path relative to the task's artifact directory, always `/`-separated.
    pub name: String,
    pub bytes: u64,
    /// `in` for a staged input, `out` for a produced file.
    pub role: String,
    pub url: String,
}

#[derive(Debug, Clone)]
pub struct ArtifactStore {
    root: PathBuf,
}

impl ArtifactStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        // Created eagerly so the first upload does not have to race the mkdir.
        let _ = std::fs::create_dir_all(&root);
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn task_dir(&self, task_id: &str, role: &str) -> PathBuf {
        self.root.join(safe_component(task_id)).join(role)
    }

    /// Store bytes for a task. `name` may contain `/`; each component is
    /// validated, so `../x` and `C:/x` are rejected instead of followed.
    pub fn put(&self, task_id: &str, role: &str, name: &str, bytes: &[u8]) -> Result<ArtifactInfo> {
        if bytes.len() as u64 > MAX_ARTIFACT_BYTES {
            return Err(anyhow!(
                "artifact {name} is {} bytes, limit is {MAX_ARTIFACT_BYTES}",
                bytes.len()
            ));
        }
        let rel = safe_relative(name)?;
        let target = self.task_dir(task_id, role).join(&rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        std::fs::write(&target, bytes)
            .with_context(|| format!("writing {}", target.display()))?;
        Ok(ArtifactInfo {
            name: rel,
            bytes: bytes.len() as u64,
            role: role.to_string(),
            url: format!("/api/v1/tasks/{task_id}/artifacts/{role}/{}", name),
        })
    }

    /// Copy a file from the coordinator's own filesystem into the store. Used
    /// when work enters through the inbox or an API call that names local paths.
    pub fn stage_file(&self, task_id: &str, name: &str, source: &Path) -> Result<ArtifactInfo> {
        let meta = std::fs::metadata(source)
            .with_context(|| format!("reading {}", source.display()))?;
        if meta.len() > MAX_ARTIFACT_BYTES {
            return Err(anyhow!(
                "input {} is {} bytes, limit is {MAX_ARTIFACT_BYTES}",
                source.display(),
                meta.len()
            ));
        }
        let bytes =
            std::fs::read(source).with_context(|| format!("reading {}", source.display()))?;
        self.put(task_id, "in", name, &bytes)
    }

    pub fn read(&self, task_id: &str, role: &str, name: &str) -> Result<Vec<u8>> {
        let rel = safe_relative(name)?;
        let path = self.task_dir(task_id, role).join(&rel);
        std::fs::read(&path).with_context(|| format!("reading {}", path.display()))
    }

    pub fn list(&self, task_id: &str) -> Vec<ArtifactInfo> {
        let mut out = Vec::new();
        for role in ["in", "out"] {
            let root = self.task_dir(task_id, role);
            walk(&root, &root, &mut |rel, bytes| {
                out.push(ArtifactInfo {
                    name: rel.to_string(),
                    bytes,
                    role: role.to_string(),
                    url: format!("/api/v1/tasks/{task_id}/artifacts/{role}/{rel}"),
                });
            });
        }
        out.sort_by(|a, b| (a.role.as_str(), a.name.as_str()).cmp(&(b.role.as_str(), b.name.as_str())));
        out
    }

    pub fn exists(&self, task_id: &str, role: &str, name: &str) -> bool {
        safe_relative(name)
            .map(|rel| self.task_dir(task_id, role).join(rel).is_file())
            .unwrap_or(false)
    }
}

/// One path component that cannot walk upwards or change drive.
fn safe_component(raw: &str) -> String {
    raw.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '_' })
        .collect()
}

/// Accept only a relative path made of normal components.
fn safe_relative(name: &str) -> Result<String> {
    let normalised = name.replace('\\', "/");
    let candidate = Path::new(&normalised);
    if candidate.is_absolute() {
        return Err(anyhow!("artifact name must be relative: {name}"));
    }
    let mut parts = Vec::new();
    for component in candidate.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy().to_string()),
            Component::CurDir => {}
            _ => return Err(anyhow!("artifact name must not contain `..`: {name}")),
        }
    }
    if parts.is_empty() {
        return Err(anyhow!("artifact name is empty"));
    }
    Ok(parts.join("/"))
}

fn walk(root: &Path, dir: &Path, out: &mut impl FnMut(&str, u64)) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            walk(root, &path, out);
        } else if meta.is_file() {
            if let Ok(rel) = path.strip_prefix(root) {
                out(&rel.to_string_lossy().replace('\\', "/"), meta.len());
            }
        }
    }
}

/// Match a relative path against a small glob: `*` and `?` stay inside one
/// path segment, `**` crosses segments. Enough for `frames/*.png` and
/// `**/*.ckpt`, without pulling a dependency in for it.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let normalised_pattern = pattern.replace('\\', "/");
    let normalised_path = path.replace('\\', "/");
    let pat: Vec<&str> = normalised_pattern.split('/').collect();
    let parts: Vec<&str> = normalised_path.split('/').collect();
    match_segments(&pat, &parts)
}

fn match_segments(pat: &[&str], parts: &[&str]) -> bool {
    match pat.split_first() {
        None => parts.is_empty(),
        Some((&"**", rest)) => {
            for skip in 0..=parts.len() {
                if match_segments(rest, &parts[skip..]) {
                    return true;
                }
            }
            false
        }
        Some((segment, rest)) => match parts.split_first() {
            Some((part, tail)) => match_segment(segment, part) && match_segments(rest, tail),
            None => false,
        },
    }
}

fn match_segment(pattern: &str, text: &str) -> bool {
    fn go(p: &[u8], t: &[u8]) -> bool {
        match p.split_first() {
            None => t.is_empty(),
            Some((&b'*', rest)) => {
                for skip in 0..=t.len() {
                    if go(rest, &t[skip..]) {
                        return true;
                    }
                }
                false
            }
            Some((&b'?', rest)) => !t.is_empty() && go(rest, &t[1..]),
            Some((&c, rest)) => t.first() == Some(&c) && go(rest, &t[1..]),
        }
    }
    go(pattern.as_bytes(), text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store() -> (ArtifactStore, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "mesh-artifacts-{}-{}",
            std::process::id(),
            ulid::Ulid::new()
        ));
        (ArtifactStore::new(&dir), dir)
    }

    #[test]
    fn put_and_read_roundtrip() {
        let (store, dir) = temp_store();
        let info = store
            .put("task-1", "out", "frames/frame_0001.png", b"png-bytes")
            .unwrap();
        assert_eq!(info.name, "frames/frame_0001.png");
        assert_eq!(info.bytes, 9);
        assert_eq!(store.read("task-1", "out", "frames/frame_0001.png").unwrap(), b"png-bytes");
        assert_eq!(store.list("task-1").len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn traversal_is_rejected() {
        let (store, dir) = temp_store();
        assert!(store.put("task-1", "out", "../escape.txt", b"x").is_err());
        assert!(store.put("task-1", "out", "C:/windows/x.txt", b"x").is_err());
        assert!(store.put("task-1", "out", "a/../../b.txt", b"x").is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn globs_match_like_a_renderer_expects() {
        assert!(glob_match("frames/*.png", "frames/frame_0001.png"));
        assert!(!glob_match("frames/*.png", "frames/sub/frame_0001.png"));
        assert!(glob_match("**/*.png", "a/b/c/frame_0001.png"));
        assert!(glob_match("*.json", "metrics.json"));
        assert!(glob_match("frame_????.png", "frame_0007.png"));
        assert!(!glob_match("frame_????.png", "frame_00007.png"));
    }

    #[test]
    fn oversized_artifact_is_refused() {
        let (store, dir) = temp_store();
        let huge = vec![0u8; (MAX_ARTIFACT_BYTES + 1) as usize];
        assert!(store.put("t", "out", "big.bin", &huge).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
