//! Two ways of acting before work starts, instead of stopping it afterwards.
//!
//! 1. `mesh-launch.exe`, registered by Windows for chosen programs, asks here
//!    over a named pipe whether to run locally or on a peer.
//! 2. llama.cpp reads `LLAMA_ARG_RPC`, so while the switch is on that variable
//!    names the peers and any llama.cpp run splits its layers with them.

use std::path::{Path, PathBuf};
use std::time::Duration;

use mesh_types::AdmissionOutcome;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, watch};

use crate::app_rules::AppRule;
use crate::control::{evaluate_decision, ControlState};
use crate::{auto_offload, offload};

pub const PIPE: &str = r"\\.\pipe\mesh-agent";
/// Exit code meaning "no device could take it, run it here after all".
pub const RUN_LOCAL: i32 = -999;

/// Frame: 4 bytes of big-endian length, then JSON. Matches `mesh-launch`.
async fn send<W: AsyncWriteExt + Unpin>(pipe: &mut W, value: &Value) -> std::io::Result<()> {
    let body = serde_json::to_vec(value)?;
    pipe.write_all(&(body.len() as u32).to_be_bytes()).await?;
    pipe.write_all(&body).await?;
    pipe.flush().await
}

async fn receive<R: AsyncReadExt + Unpin>(pipe: &mut R) -> std::io::Result<Value> {
    let mut length = [0u8; 4];
    pipe.read_exact(&mut length).await?;
    let length = u32::from_be_bytes(length) as usize;
    if length > 1024 * 1024 {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut body = vec![0; length];
    pipe.read_exact(&mut body).await?;
    Ok(serde_json::from_slice(&body)?)
}

fn decision(action: &str) -> Value {
    json!({ "action": action, "job_name": null, "memory_limit_bytes": null, "remote_task_id": null })
}

#[cfg(windows)]
pub async fn serve_pipe(state: ControlState) {
    use tokio::net::windows::named_pipe::ServerOptions;
    if !state.config.auto_offload.enabled {
        return;
    }
    // One owner, so no other process can answer for this agent.
    let mut server = match ServerOptions::new().first_pipe_instance(true).create(PIPE) {
        Ok(server) => server,
        Err(error) => {
            tracing::warn!(%error, "launch decisions unavailable");
            return;
        }
    };
    loop {
        if server.connect().await.is_err() {
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        }
        let Ok(next) = ServerOptions::new().create(PIPE) else {
            return;
        };
        let pipe = std::mem::replace(&mut server, next);
        tokio::spawn(answer(state.clone(), pipe));
    }
}

#[cfg(not(windows))]
pub async fn serve_pipe(_state: ControlState) {}

/// Decide one launch and, if it goes to a peer, carry it through.
#[cfg(windows)]
async fn answer(state: ControlState, mut pipe: tokio::net::windows::named_pipe::NamedPipeServer) {
    let Ok(request) = receive(&mut pipe).await else {
        return;
    };
    let Some(job) = plan(&state, &request).await else {
        let _ = send(&mut pipe, &decision("LOCAL")).await;
        // Keep the pipe until the shim has read the answer.
        let _ = tokio::time::timeout(Duration::from_secs(2), pipe.read_u8()).await;
        return;
    };
    // A shim that gave up waiting has already run it here.
    if send(&mut pipe, &decision("REMOTE")).await.is_err() {
        return;
    }
    let (tx, mut rx) = mpsc::channel::<axum::body::Bytes>(32);
    let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let (_cancel, cancel_rx) = watch::channel(false);
    let report = offload::execute(job, tx, cancel_rx, state.runtime.outbox()).await;
    let _ = drain.await;
    for (kind, text) in [("stdout", &report.stdout), ("stderr", &report.stderr)] {
        for chunk in text.as_deref().unwrap_or_default().as_bytes().chunks(32 * 1024) {
            let _ = send(&mut pipe, &json!({ "type": kind, "data": chunk })).await;
        }
    }
    let never_ran = !report.succeeded()
        && (report.device.is_none()
            || report.stderr.as_deref().is_some_and(|e| e.contains("cannot start")));
    let code = match (report.succeeded(), never_ran) {
        (true, _) => 0,
        (_, true) => RUN_LOCAL,
        _ => 1,
    };
    let _ = send(&mut pipe, &json!({ "type": "exit", "code": code })).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), pipe.read_u8()).await;
}

/// The offload to run, or `None` to run the program here.
async fn plan(state: &ControlState, request: &Value) -> Option<offload::OffloadJob> {
    let exe = PathBuf::from(request["exe_path"].as_str()?);
    let exe_name = exe.file_name()?.to_string_lossy().to_ascii_lowercase();
    let cwd = PathBuf::from(request["cwd"].as_str()?);
    let mut command = vec![exe_name.clone()];
    command.extend(
        request["args"]
            .as_array()?
            .iter()
            .filter_map(|a| a.as_str().map(str::to_string)),
    );
    let rule = state.apps.rule(&exe_name);
    let coordinator = state.coordinator.clone()?;
    if rule == AppRule::Never
        || !state.config.auto_offload.enabled
        || state.runtime.safety_state().observe_only
        || !state.runtime.registered()
        || auto_offload::is_internal_runtime_context(&command, Some(Path::new(&cwd)))
    {
        return None;
    }
    let capabilities = state.runtime.capabilities().await;
    let policy = state.policy.read().await.clone();
    let expected = state.apps.expected_memory(&exe_name);
    let available = capabilities.memory.available_bytes;
    let busy = available <= policy.reserve_memory_bytes
        || expected > available.saturating_sub(policy.reserve_memory_bytes)
        || auto_offload::is_cpu_under_pressure(
            capabilities.cpu.utilization_percent,
            policy.reserve_cpu_percent,
        );
    if !busy {
        return None;
    }
    let run = auto_offload::run_request(&exe, &command, Some(&cwd), expected, rule == AppRule::Allow)?;
    let now = chrono::Utc::now().timestamp_millis();
    let id = format!("launch-{}", uuid::Uuid::new_v4().simple());
    let (prepared, decided, ..) = evaluate_decision(state, &id, &run, now, false).await;
    if decided.outcome != AdmissionOutcome::Offload {
        return None;
    }
    let plan = offload::prepare(&state.config, &id, &run, &prepared, &decided).ok()?;
    Some(offload::OffloadJob {
        coordinator,
        config: state.config.clone(),
        task_id: id,
        cwd,
        plan,
        decision: decided,
    })
}

// --- llama.cpp room split ----------------------------------------------------

fn switch_file(state: &ControlState) -> PathBuf {
    state.config.data_dir.join("llama_split")
}

pub fn llama_split_on(state: &ControlState) -> bool {
    switch_file(state).is_file()
}

pub fn set_llama_split(state: &ControlState, on: bool) -> std::io::Result<()> {
    if on {
        std::fs::create_dir_all(&state.config.data_dir)?;
        std::fs::write(switch_file(state), b"on")
    } else {
        match std::fs::remove_file(switch_file(state)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

/// The peers' RPC addresses, comma separated; empty when there is no peer.
pub fn peer_rpc_list(nodes: &Value, own_node: &str) -> String {
    nodes
        .as_array()
        .map(|list| {
            list.iter()
                .filter(|n| n["node_id"] != own_node && n["status"] == "online")
                .filter_map(|n| n["rpc_endpoint"].as_str())
                // Only plain host:port ever reaches the environment.
                .filter(|e| e.chars().all(|c| c.is_ascii_alphanumeric() || ".:-".contains(c)))
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default()
}

fn write_variable(value: &str) {
    let value = if value.is_empty() {
        "$null".to_string()
    } else {
        format!("'{value}'")
    };
    let script =
        format!("[Environment]::SetEnvironmentVariable('LLAMA_ARG_RPC', {value}, 'User')");
    let mut command = std::process::Command::new("powershell");
    command.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    if let Err(error) = command.status() {
        tracing::warn!(%error, "could not set LLAMA_ARG_RPC");
    }
}

/// Keep the variable matching the room. It is removed whenever the switch is
/// off or no peer is there, or llama.cpp would fail to start.
pub async fn keep_llama_split(state: ControlState) {
    // `None` until first written, so a value left by a killed app is cleared.
    let mut written: Option<String> = None;
    let marker = state.config.data_dir.join("llama_split_set");
    loop {
        let mut wanted = String::new();
        if llama_split_on(&state) {
            if let Some(coordinator) = &state.coordinator {
                let url = format!("{}/api/v1/nodes", coordinator.base().trim_end_matches('/'));
                if let Ok(response) = reqwest::get(url).await {
                    let nodes: Value = response.json().await.unwrap_or(Value::Null);
                    wanted = peer_rpc_list(&nodes, &state.identity.node_id);
                }
            }
        }
        // Never touch a variable the user set themselves.
        if written.as_deref() != Some(wanted.as_str()) && (!wanted.is_empty() || marker.is_file()) {
            let value = wanted.clone();
            let _ = tokio::task::spawn_blocking(move || write_variable(&value)).await;
            if wanted.is_empty() {
                let _ = std::fs::remove_file(&marker);
            } else {
                let _ = std::fs::write(&marker, b"set");
            }
            written = Some(wanted);
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_online_peers_are_named_for_the_split() {
        let nodes = json!([
            {"node_id": "me", "status": "online", "rpc_endpoint": "10.0.0.1:50052"},
            {"node_id": "a", "status": "online", "rpc_endpoint": "10.0.0.2:50052"},
            {"node_id": "b", "status": "offline", "rpc_endpoint": "10.0.0.3:50052"},
            {"node_id": "c", "status": "online", "rpc_endpoint": "x'; rm"},
        ]);
        assert_eq!(peer_rpc_list(&nodes, "me"), "10.0.0.2:50052");
        assert_eq!(peer_rpc_list(&Value::Null, "me"), "");
    }
}
