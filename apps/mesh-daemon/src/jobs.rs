//! Automatic job intake.
//!
//! There is no manual "submit task" form anywhere in the product. Work enters
//! the cluster from sources the app watches on its own:
//!
//! * `inbox/`  - a job descriptor (`*.json`) or a prompt (`*.prompt`, `*.txt`)
//!   dropped by any local tool, script or the user's editor. The file is moved
//!   to `done/` or `failed/` after it is accepted, so nothing runs twice.
//! * `llm/`    - prompts queued for the local model, executed on whichever
//!   device actually serves the model.
//!
//! Every accepted job goes through the normal capability-aware scheduler, which
//! picks the device that can run it and offloads it over the LAN.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::watch;

use crate::state::{AppState, SubmitTaskRequest};

const SCAN_INTERVAL_MS: u64 = 2_000;

/// One accepted job, in the form any local tool can write.
#[derive(Debug, Deserialize)]
struct JobFile {
    #[serde(default)]
    name: Option<String>,
    #[serde(default, alias = "workload")]
    workload_type: Option<String>,
    #[serde(default)]
    payload: Option<Value>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    priority: Option<String>,
    #[serde(default)]
    timeout_ms: Option<u64>,
    #[serde(default)]
    requirements: Option<Value>,
    /// Fan-out: one override object per shard. A render job sends one frame
    /// range per shard, a training job sends one data slice per shard.
    #[serde(default)]
    shards: Option<Vec<Value>>,
}

#[derive(Default)]
struct Stats {
    generated: u64,
    failed: u64,
    last_error: Option<String>,
    last_job: Option<String>,
    seen: HashMap<String, u64>,
}

fn inner() -> &'static Mutex<Stats> {
    static STATS: std::sync::OnceLock<Mutex<Stats>> = std::sync::OnceLock::new();
    STATS.get_or_init(|| Mutex::new(Stats::default()))
}

pub fn inbox_dir() -> PathBuf {
    crate::llm::config_dir().join("inbox")
}

pub fn done_dir() -> PathBuf {
    inbox_dir().join("done")
}

pub fn failed_dir() -> PathBuf {
    inbox_dir().join("failed")
}

/// The sources view exposed at `GET /api/v1/jobs/sources`.
pub fn sources() -> Value {
    let stats = inner().lock().unwrap_or_else(|e| e.into_inner());
    json!({
        "sources": [
            {
                "id": "inbox",
                "name": "Inbox folder",
                "kind": "watch-folder",
                "path": inbox_dir().display().to_string(),
                "enabled": true,
                "accepts": ["*.json (job descriptor)", "*.prompt (LLM prompt)", "*.txt (LLM prompt)"],
                "processed": stats.generated,
                "failed": stats.failed,
                "last_job": stats.last_job,
                "last_error": stats.last_error,
            }
        ],
        "generated": stats.generated,
        "detail": "drop a file in the inbox folder; it is submitted and moved to done/ automatically"
    })
}

/// Create the inbox directories so the feature is usable without setup.
pub fn ensure_dirs() {
    for dir in [inbox_dir(), done_dir(), failed_dir()] {
        if let Err(e) = std::fs::create_dir_all(&dir) {
            tracing::warn!("could not create job inbox {}: {e}", dir.display());
        }
    }
}

fn fingerprint(path: &Path) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.to_string_lossy().hash(&mut hasher);
    if let Ok(meta) = std::fs::metadata(path) {
        meta.len().hash(&mut hasher);
        if let Ok(modified) = meta.modified() {
            if let Ok(dur) = modified.duration_since(std::time::UNIX_EPOCH) {
                dur.as_millis().hash(&mut hasher);
            }
        }
    }
    hasher.finish()
}

fn move_to(dir: &Path, path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let name = path
        .file_name()
        .map(|n| n.to_owned())
        .unwrap_or_else(|| "job".into());
    let target = dir.join(name);
    if target.exists() {
        std::fs::remove_file(&target)?;
    }
    std::fs::rename(path, target)
}

fn record_success(name: &str) {
    let mut stats = inner().lock().unwrap_or_else(|e| e.into_inner());
    stats.generated += 1;
    stats.last_job = Some(name.to_string());
}

fn record_failure(name: &str, error: String) {
    let mut stats = inner().lock().unwrap_or_else(|e| e.into_inner());
    stats.failed += 1;
    stats.last_error = Some(format!("{name}: {error}"));
    drop(stats);
    crate::events::notice(
        "job.failed",
        &format!("Job source rejected {name}"),
        &error,
    );
}

/// Turn one file into a task request.
fn request_from_file(path: &Path) -> anyhow::Result<(Vec<SubmitTaskRequest>, String)> {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "job".into());
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let raw = std::fs::read_to_string(path)?;

    // Prompt files: an LLM job, with the model chosen by the coordinator.
    if ext == "prompt" || ext == "txt" {
        let prompt = raw.trim();
        if prompt.is_empty() {
            anyhow::bail!("prompt file is empty");
        }
        let payload = json!({ "prompt": prompt });
        let req: SubmitTaskRequest = serde_json::from_value(json!({
            "name": stem,
            "workload_type": "llm",
            "payload": payload,
            "priority": "normal",
        }))?;
        return Ok((vec![req], format!("llm prompt ({stem})")));
    }

    if ext != "json" && ext != "job" {
        anyhow::bail!("unsupported file type .{ext}; use .json, .job, .prompt or .txt");
    }

    let job: JobFile = serde_json::from_str(&raw)?;
    let workload = job
        .workload_type
        .clone()
        .unwrap_or_else(|| if job.prompt.is_some() { "llm".into() } else { "native".into() });

    let mut payload = job.payload.clone().unwrap_or_else(|| json!({}));
    if let Some(prompt) = &job.prompt {
        payload["prompt"] = Value::String(prompt.clone());
    }
    if let Some(model) = &job.model {
        payload["model"] = Value::String(model.clone());
    }

    let mut body = json!({
        "name": job.name.clone().unwrap_or_else(|| stem.clone()),
        "workload_type": workload,
        "payload": payload,
        "priority": job.priority.clone().unwrap_or_else(|| "normal".into()),
    });
    if let Some(timeout) = job.timeout_ms {
        body["timeout_ms"] = json!(timeout);
    }
    if let Some(reqs) = &job.requirements {
        body["requirements"] = reqs.clone();
    }

    let base: SubmitTaskRequest = serde_json::from_value(body)?;

    if let Some(shards) = job.shards.as_ref().filter(|s| !s.is_empty()) {
        if shards.len() > 512 {
            anyhow::bail!("a job may fan out to at most 512 shards");
        }
        let template = base.payload.clone().unwrap_or_else(|| json!({}));
        let mut requests = Vec::with_capacity(shards.len());
        for (index, shard) in shards.iter().enumerate() {
            let mut payload = template.clone();
            if let (Some(dst), Some(src)) = (payload.as_object_mut(), shard.as_object()) {
                for (key, value) in src {
                    dst.insert(key.clone(), value.clone());
                }
            }
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("shard_index".into(), json!(index));
                obj.insert("shard_count".into(), json!(shards.len()));
            }
            let mut req = base.clone();
            req.payload = Some(payload);
            req.name = Some(format!("{} [{}]", base.name.clone().unwrap_or_else(|| stem.clone()), index + 1));
            requests.push(req);
        }
        return Ok((requests, format!("{stem} ({} shards)", shards.len())));
    }

    Ok((vec![base], stem))
}

/// Scan the inbox once. Returns how many jobs were accepted.
pub fn scan_once(state: &AppState) -> usize {
    ensure_dirs();
    let dir = inbox_dir();
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) => {
            tracing::warn!("inbox not readable: {e}");
            return 0;
        }
    };

    let mut accepted = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let key = path.to_string_lossy().to_string();
        let print = fingerprint(&path);
        {
            let stats = inner().lock().unwrap_or_else(|e| e.into_inner());
            if stats.seen.get(&key) == Some(&print) {
                continue;
            }
        }

        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| key.clone());

        match request_from_file(&path) {
            Ok((requests, label)) => {
                let mut queued = 0;
                let mut first_task: Option<String> = None;
                let mut failure: Option<String> = None;
                for req in requests {
                    match state.submit_task(req) {
                        Ok(resp) => {
                            queued += 1;
                            accepted += 1;
                            if first_task.is_none() {
                                first_task = Some(resp.task_id);
                            }
                        }
                        Err(e) => {
                            failure = Some(e.to_string());
                            break;
                        }
                    }
                }

                if let Some(message) = failure {
                    // Partial fan-out is refused as a whole: the file moves to
                    // `failed/` so it is not re-submitted behind the user's back.
                    let _ = move_to(&failed_dir(), &path);
                    record_failure(&name, message);
                } else {
                    {
                        let mut stats = inner().lock().unwrap_or_else(|e| e.into_inner());
                        stats.seen.insert(key.clone(), print);
                    }
                    let _ = move_to(&done_dir(), &path);
                    record_success(&label);
                    crate::events::notice(
                        "job.accepted",
                        &format!("Queued {label} from the inbox"),
                        &format!("{queued} task(s) accepted, first {}", first_task.unwrap_or_default()),
                    );
                }
            }
            Err(e) => {
                let message = e.to_string();
                let _ = move_to(&failed_dir(), &path);
                record_failure(&name, message);
            }
        }
    }
    accepted
}

/// Watch the inbox forever.
pub fn spawn(state: std::sync::Arc<AppState>, mut shutdown: watch::Receiver<bool>) {
    ensure_dirs();
    tokio::spawn(async move {
        let mut interval =
            tokio::time::interval(std::time::Duration::from_millis(SCAN_INTERVAL_MS));
        loop {
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
                _ = interval.tick() => {
                    let _ = scan_once(&state);
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_file_becomes_llm_job() {
        let dir = std::env::temp_dir().join("mesh-jobs-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("hello.prompt");
        std::fs::write(&path, "Summarise this").unwrap();
        let (requests, label) = request_from_file(&path).unwrap();
        assert_eq!(requests.len(), 1);
        let req = &requests[0];
        assert_eq!(req.workload_type.as_deref(), Some("llm"));
        assert_eq!(
            req.payload.as_ref().unwrap().get("prompt").unwrap(),
            "Summarise this"
        );
        assert!(label.contains("llm"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn json_descriptor_keeps_payload() {
        let dir = std::env::temp_dir().join("mesh-jobs-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("add.json");
        std::fs::write(
            &path,
            r#"{"name":"add","workload_type":"native","payload":{"program":"cmd","args":["/c","echo","hi"]},"priority":"high"}"#,
        )
        .unwrap();
        let (requests, label) = request_from_file(&path).unwrap();
        let req = &requests[0];
        assert_eq!(req.name.as_deref(), Some("add"));
        assert_eq!(req.priority.as_deref(), Some("high"));
        assert_eq!(label, "add");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn shards_fan_out_into_one_request_each() {
        let dir = std::env::temp_dir().join("mesh-jobs-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("frames.json");
        std::fs::write(
            &path,
            r#"{"name":"frames","workload_type":"render","payload":{"scene":"scene.blend","start":1,"end":8},
                "shards":[{"frames":[1,2,3,4]},{"frames":[5,6,7,8]}]}"#,
        )
        .unwrap();
        let (requests, label) = request_from_file(&path).unwrap();
        assert_eq!(requests.len(), 2);
        assert!(label.contains("2 shards"));
        for (index, req) in requests.iter().enumerate() {
            let payload = req.payload.as_ref().unwrap();
            assert_eq!(payload["shard_index"], index);
            assert_eq!(payload["shard_count"], 2);
            // Template keys survive the merge.
            assert_eq!(payload["scene"], "scene.blend");
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn unknown_extension_is_rejected() {
        let dir = std::env::temp_dir().join("mesh-jobs-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bad.exe");
        std::fs::write(&path, "x").unwrap();
        assert!(request_from_file(&path).is_err());
        let _ = std::fs::remove_file(&path);
    }
}
