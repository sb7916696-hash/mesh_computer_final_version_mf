//! "Run on another laptop", asked for by the user: a folder and a command are
//! sent to a peer and the files it makes come back. Because the whole folder
//! travels, a tool kept in it runs on a laptop that never had it installed.
//! With a port, the program is a website or API: the peer serves it and this
//! laptop forwards `127.0.0.1:port` to it.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use mesh_types::AdmissionOutcome;
use serde::{Deserialize, Serialize};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};

use crate::control::{evaluate_decision, ControlState, RunRequest};
use crate::offload;

#[derive(Debug, Clone, Deserialize)]
pub struct RemoteRequest {
    pub folder: String,
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub port: Option<u16>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RemoteJob {
    pub id: String,
    pub command: String,
    pub state: String,
    pub device: Option<String>,
    pub port: Option<u16>,
    pub output: String,
}

type Jobs = Mutex<HashMap<String, (RemoteJob, watch::Sender<bool>)>>;

fn jobs() -> &'static Jobs {
    static JOBS: std::sync::OnceLock<Jobs> = std::sync::OnceLock::new();
    JOBS.get_or_init(Default::default)
}

fn update(id: &str, change: impl FnOnce(&mut RemoteJob)) {
    if let Some((job, _)) = jobs().lock().unwrap_or_else(|e| e.into_inner()).get_mut(id) {
        change(job);
    }
}

pub fn list() -> Vec<RemoteJob> {
    let guard = jobs().lock().unwrap_or_else(|e| e.into_inner());
    let mut list: Vec<RemoteJob> = guard.values().map(|(j, _)| j.clone()).collect();
    list.sort_by(|a, b| b.id.cmp(&a.id));
    list
}

pub fn stop(id: &str) -> bool {
    let guard = jobs().lock().unwrap_or_else(|e| e.into_inner());
    guard.get(id).is_some_and(|(_, cancel)| cancel.send(true).is_ok())
}

/// A program kept inside the folder is named relative to it, so the peer runs
/// the copy that was sent instead of looking for its own.
pub fn program_name(folder: &std::path::Path, program: &str) -> String {
    let trimmed = program.trim().trim_start_matches(".\\").trim_start_matches("./");
    for candidate in [trimmed.to_string(), format!("{trimmed}.exe")] {
        if folder.join(&candidate).is_file() {
            return format!("./{}", candidate.replace('\\', "/"));
        }
    }
    program.trim().to_string()
}

pub async fn start(state: ControlState, request: RemoteRequest) -> anyhow::Result<RemoteJob> {
    let folder = PathBuf::from(request.folder.trim().trim_matches('"'));
    anyhow::ensure!(folder.is_dir(), "that folder does not exist");
    anyhow::ensure!(folder.parent().is_some(), "choose a project folder, not a whole drive");
    anyhow::ensure!(!request.program.trim().is_empty(), "enter the program to run");
    let coordinator = state
        .coordinator
        .clone()
        .ok_or_else(|| anyhow::anyhow!("join or create a room first"))?;

    // Bind first: a taken port must fail now, not after the files have gone.
    let listener = match request.port {
        Some(port) => Some(
            TcpListener::bind(("127.0.0.1", port))
                .await
                .map_err(|e| anyhow::anyhow!("port {port} is not free here: {e}"))?,
        ),
        None => None,
    };

    let now = chrono::Utc::now().timestamp_millis();
    let id = format!("remote-{now}");
    let run = RunRequest {
        program: program_name(&folder, &request.program),
        args: request.args.clone(),
        cwd: folder.to_string_lossy().to_string(),
        timeout_ms: Some(24 * 60 * 60 * 1000),
        ..Default::default()
    };
    let (prepared, mut decision, ..) = evaluate_decision(&state, &id, &run, now, false).await;
    // The user asked for another laptop, so local headroom does not decide.
    decision.outcome = AdmissionOutcome::Offload;
    decision.reason = "asked to run on another laptop".into();
    let mut plan = offload::prepare(&state.config, &id, &run, &prepared, &decision)?;

    plan.submit.payload["remote_only"] = true.into();

    let job = RemoteJob {
        id: id.clone(),
        command: format!("{} {}", request.program, request.args.join(" ")),
        state: "starting".into(),
        device: None,
        port: request.port,
        output: String::new(),
    };
    let (cancel, cancel_rx) = watch::channel(false);
    jobs()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id.clone(), (job.clone(), cancel));

    let offload = offload::OffloadJob {
        coordinator: coordinator.clone(),
        config: state.config.clone(),
        task_id: id.clone(),
        cwd: folder,
        plan,
        decision,
    };
    let outbox = state.runtime.outbox();
    let base = coordinator.base().to_string();
    tokio::spawn(async move {
        let (tx, mut rx) = mpsc::channel::<axum::body::Bytes>(32);
        let job_id = id.clone();
        let port = request.port;
        let watcher = tokio::spawn(async move {
            let mut listener = listener;
            let mut proxy = None;
            while let Some(line) = rx.recv().await {
                let Ok(event) = serde_json::from_slice::<serde_json::Value>(&line) else {
                    continue;
                };
                if let Some(device) = event["device"].as_str() {
                    update(&job_id, |j| j.device = Some(device.to_string()));
                }
                if let Some(state) = event["state"].as_str() {
                    let state = state.to_ascii_lowercase();
                    if state == "running" && listener.is_some() {
                        let device = list()
                            .into_iter()
                            .find(|j| j.id == job_id)
                            .and_then(|j| j.device);
                        if let (Some(host), Some(port)) = (peer_host(&base, device).await, port) {
                            if let Some(listener) = listener.take() {
                                proxy = Some(tokio::spawn(forward(listener, host, port)));
                            }
                        }
                    }
                    update(&job_id, |j| j.state = state);
                }
            }
            proxy
        });
        let report = offload::execute(offload, tx, cancel_rx, outbox).await;
        if let Ok(Some(proxy)) = watcher.await {
            proxy.abort();
        }
        update(&id, |j| {
            j.state = report.state.to_string();
            j.output = [report.stdout.as_deref(), report.stderr.as_deref()]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join("\n");
        });
    });
    Ok(job)
}

/// The address of the device named `name`.
async fn peer_host(base: &str, name: Option<String>) -> Option<String> {
    let name = name?;
    let url = format!("{}/api/v1/nodes", base.trim_end_matches('/'));
    let nodes: serde_json::Value = reqwest::get(url).await.ok()?.json().await.ok()?;
    let node = nodes
        .as_array()?
        .iter()
        .find(|n| n["display_name"] == name.as_str() || n["node_id"] == name.as_str())?;
    node["rpc_endpoint"]
        .as_str()
        .and_then(|e| e.rsplit_once(':'))
        .map(|(host, _)| host.to_string())
        .or_else(|| node["hostname"].as_str().map(str::to_string))
}

async fn forward(listener: TcpListener, host: String, port: u16) {
    while let Ok((mut inbound, _)) = listener.accept().await {
        let host = host.clone();
        tokio::spawn(async move {
            if let Ok(mut outbound) = TcpStream::connect((host.as_str(), port)).await {
                let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
            }
        });
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tool_in_the_folder_is_run_from_the_copy_sent() {
        let dir = std::env::temp_dir().join(format!("mesh-tool-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("tool.exe"), b"x").unwrap();
        assert_eq!(program_name(&dir, "tool"), "./tool.exe");
        assert_eq!(program_name(&dir, "python"), "python");
        std::fs::remove_dir_all(&dir).ok();
    }
}
