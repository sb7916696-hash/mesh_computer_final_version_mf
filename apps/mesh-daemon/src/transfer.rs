//! Moving a task's files between the coordinator and this worker.
//!
//! The coordinator stores inputs for a task; this worker pulls them into a
//! private directory, runs the job there, then pushes back everything the job
//! produced. The directory is the only place a job may write, which is what
//! makes `payload.outputs` globs meaningful and keeps one task's files away from
//! the next task's.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};

/// Percent-encode one artifact path for use in a URL. Artifact names may contain
/// spaces (a real `.blend` file often does) but never `..`.
pub fn encode_path(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for byte in name.replace('\\', "/").bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Names listed in `payload.inputs`, which the coordinator has already validated.
pub fn input_names(payload: &Value) -> Vec<String> {
    payload
        .get("inputs")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Glob patterns listed in `payload.outputs`.
pub fn output_globs(payload: &Value) -> Vec<String> {
    payload
        .get("outputs")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Create (or recreate) the private directory for one task.
pub fn prepare_work_dir(task_id: &str) -> Result<PathBuf> {
    let safe: String = task_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let dir = std::env::temp_dir().join("mesh-tasks").join(safe);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir)
}

/// Pull every input of the task into `dir`.
///
/// A missing input is a failure, not a warning: running a render without its
/// scene file would produce a misleading success.
pub async fn download_inputs(
    http: &reqwest::Client,
    base: &str,
    task_id: &str,
    payload: &Value,
    dir: &Path,
) -> Result<Vec<Value>> {
    let mut staged = Vec::new();
    for name in input_names(payload) {
        let url = format!(
            "{base}/api/v1/tasks/{task_id}/artifacts/in/{}",
            encode_path(&name)
        );
        let response = http
            .get(&url)
            .send()
            .await
            .with_context(|| format!("requesting input {name}"))?;
        if !response.status().is_success() {
            return Err(anyhow!(
                "coordinator has no input `{name}` for this task (HTTP {})",
                response.status()
            ));
        }
        let bytes = response
            .bytes()
            .await
            .with_context(|| format!("reading input {name}"))?;
        let target = safe_join(dir, &name)?;
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&target, &bytes)
            .with_context(|| format!("writing {}", target.display()))?;
        staged.push(json!({ "name": name, "bytes": bytes.len() }));
    }
    Ok(staged)
}

/// Push back every file matching `payload.outputs`.
pub async fn upload_outputs(
    http: &reqwest::Client,
    base: &str,
    task_id: &str,
    payload: &Value,
    dir: &Path,
) -> Vec<Value> {
    let globs = output_globs(payload);
    if globs.is_empty() {
        return Vec::new();
    }
    let mut uploaded = Vec::new();
    for (name, path) in collect_outputs(dir, &globs) {
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                uploaded.push(json!({ "name": name, "error": e.to_string() }));
                continue;
            }
        };
        let url = format!(
            "{base}/api/v1/tasks/{task_id}/artifacts/out/{}",
            encode_path(&name)
        );
        match http.put(&url).body(bytes.clone()).send().await {
            Ok(r) if r.status().is_success() => uploaded.push(json!({
                "name": name,
                "bytes": bytes.len(),
                "url": format!("/api/v1/tasks/{task_id}/artifacts/out/{name}"),
            })),
            Ok(r) => uploaded.push(json!({
                "name": name,
                "error": format!("upload rejected with HTTP {}", r.status()),
            })),
            Err(e) => uploaded.push(json!({ "name": name, "error": e.to_string() })),
        }
    }
    uploaded
}

/// Files in `dir` matching any of `globs`, as `(relative name, path)`.
pub fn collect_outputs(dir: &Path, globs: &[String]) -> Vec<(String, PathBuf)> {
    let mut files = Vec::new();
    walk(dir, dir, &mut files);
    let mut matched: Vec<(String, PathBuf)> = files
        .into_iter()
        .filter(|(name, _)| globs.iter().any(|g| crate::artifacts::glob_match(g, name)))
        .collect();
    matched.sort_by(|a, b| a.0.cmp(&b.0));
    matched
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            walk(root, &path, out);
        } else if meta.is_file() {
            if let Ok(rel) = path.strip_prefix(root) {
                out.push((rel.to_string_lossy().replace('\\', "/"), path));
            }
        }
    }
}

/// Join an artifact name onto the task directory, refusing anything that would
/// leave it.
fn safe_join(dir: &Path, name: &str) -> Result<PathBuf> {
    let normalised = name.replace('\\', "/");
    let candidate = Path::new(&normalised);
    if candidate.is_absolute() {
        return Err(anyhow!("input name must be relative: {name}"));
    }
    for component in candidate.components() {
        if !matches!(component, std::path::Component::Normal(_)) {
            return Err(anyhow!("input name must not contain `..`: {name}"));
        }
    }
    Ok(dir.join(normalised))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoding_keeps_slashes_and_escapes_spaces() {
        assert_eq!(encode_path("frames/frame 01.png"), "frames/frame%2001.png");
        assert_eq!(encode_path("scene.blend"), "scene.blend");
    }

    #[test]
    fn outputs_are_collected_by_glob() {
        let dir = std::env::temp_dir().join(format!("mesh-transfer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("frames")).unwrap();
        std::fs::write(dir.join("frames/frame_1.png"), b"a").unwrap();
        std::fs::write(dir.join("frames/frame_2.png"), b"b").unwrap();
        std::fs::write(dir.join("frames/notes.txt"), b"c").unwrap();

        let found = collect_outputs(&dir, &["frames/*.png".to_string()]);
        assert_eq!(found.len(), 2);
        assert!(found.iter().all(|(name, _)| name.ends_with(".png")));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn traversal_in_input_names_is_refused() {
        let dir = std::env::temp_dir();
        assert!(safe_join(&dir, "../escape").is_err());
        assert!(safe_join(&dir, "C:/windows/x").is_err());
        assert!(safe_join(&dir, "frames/ok.png").is_ok());
    }
}
