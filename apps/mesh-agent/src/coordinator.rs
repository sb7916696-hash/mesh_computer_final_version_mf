//! HTTP client for the room coordinator, plus the registration/heartbeat
//! supervisor the resident agent runs in the background.
//!
//! Owned by the agent-core workstream. The agent always dials out; it never
//! listens for coordinator traffic. All state changes go through the same REST
//! endpoints the browser worker used, so the coordinator needs no second
//! protocol to support native agents.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use mesh_types::{AdmissionDecision, NodeCapabilities, TaskRequirements};
use serde_json::{json, Value};
use tokio::sync::{watch, RwLock};

#[derive(Clone)]
pub struct Coordinator {
    pub base: String,
    pub node_id: String,
    http: reqwest::Client,
    /// Same coordinator, with a transfer-sized timeout. Kept separate so a slow
    /// artifact cannot extend the deadline of a heartbeat or a submit.
    transfer: reqwest::Client,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SubmitRequest {
    pub name: String,
    pub workload_type: String,
    pub priority: String,
    pub payload: Value,
    pub estimated_ms: Option<u64>,
    pub timeout_ms: Option<u64>,
    /// Declared resource requirement. Absent means the coordinator's defaults,
    /// which are deliberately small so any healthy node is eligible.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requirements: Option<TaskRequirements>,
    /// Output globs, recorded on the task so the desktop app can explain what
    /// the origin expects back. The worker filters uploads by `payload.outputs`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub output_paths: Vec<String>,
    /// The admission decision this origin reached before handing the work over.
    /// Recorded so the reason survives a restart.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub admission_decision: Option<AdmissionDecision>,
    /// Ask the coordinator not to place the task yet, so the origin can upload
    /// its inputs first.
    ///
    /// A coordinator that predates this field ignores it and schedules at
    /// submit; [`Coordinator::schedule`] then reports that the route is absent
    /// and the agent continues with the upload-immediately order.
    pub schedule: bool,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct SubmitResponse {
    pub task_id: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub plan_reason: Option<String>,
    /// Device the coordinator placed the task on, when it placed it already.
    #[serde(default)]
    pub assigned_node_id: Option<String>,
    #[serde(default)]
    pub assigned_node_name: Option<String>,
}

/// One file the worker produced, as the coordinator hashed it.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct ManifestEntry {
    /// Work-directory-relative name; also the origin's workspace-relative name.
    pub name: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct Manifest {
    #[serde(default)]
    pub task_id: String,
    #[serde(default)]
    pub origin_node_id: String,
    #[serde(default)]
    pub outputs: Vec<ManifestEntry>,
}

/// The subset of a coordinator task the origin needs while it waits.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct TaskSnapshot {
    pub task_id: String,
    pub state: String,
    #[serde(default)]
    pub progress: f32,
    #[serde(default)]
    pub assigned_node_id: Option<String>,
    #[serde(default)]
    pub assigned_node_name: Option<String>,
    #[serde(default)]
    pub plan_reason: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub result: Option<Value>,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default)]
    pub input_bytes: u64,
    #[serde(default)]
    pub output_bytes: u64,
}

impl TaskSnapshot {
    pub fn is_terminal(&self) -> bool {
        matches!(self.state.as_str(), "COMPLETED" | "FAILED" | "CANCELLED")
    }

    /// Device to name in the notification: the assigned node, or the plan
    /// reason when nothing was assigned.
    pub fn device(&self) -> Option<String> {
        self.assigned_node_name
            .clone()
            .or_else(|| self.assigned_node_id.clone())
    }
}

/// A coordinator call that failed. `status` is carried separately because the
/// agent distinguishes "this coordinator does not know the route" (safe to work
/// around) from "the coordinator rejected the work" (not safe to retry).
#[derive(Debug, thiserror::Error)]
pub enum CoordinatorError {
    #[error("coordinator request failed: {0}")]
    Transport(#[from] reqwest::Error),
    #[error("coordinator returned HTTP {status}: {message}")]
    Status { status: u16, message: String },
    #[error("coordinator response was not valid JSON: {0}")]
    Decode(#[from] serde_json::Error),
}

impl CoordinatorError {
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Status { status, .. } => Some(*status),
            _ => None,
        }
    }
}

impl Coordinator {
    pub fn new(base: impl Into<String>, node_id: impl Into<String>) -> Self {
        Self {
            base: base.into().trim_end_matches('/').to_string(),
            node_id: node_id.into(),
            // Control calls are small and must fail fast so a dead coordinator
            // does not hold a task for a minute.
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .unwrap_or_default(),
            // File bodies are not small: a scene or a video frame set can take
            // minutes on a slow link, and a transfer timeout would abort a
            // restore that is making progress.
            transfer: reqwest::Client::builder()
                .timeout(Duration::from_secs(600))
                .build()
                .unwrap_or_default(),
        }
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    async fn decode<T: serde::de::DeserializeOwned>(
        &self,
        response: reqwest::Response,
    ) -> Result<T, CoordinatorError> {
        let status = response.status().as_u16();
        let body = response.bytes().await?;
        if !(200..300).contains(&status) {
            return Err(CoordinatorError::Status {
                status,
                message: error_message(&body),
            });
        }
        Ok(serde_json::from_slice(&body)?)
    }

    async fn send_json(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<Value, CoordinatorError> {
        let response = request.send().await?;
        self.decode(response).await
    }

    pub async fn register(
        &self,
        display_name: &str,
        capabilities: &NodeCapabilities,
    ) -> Result<Value> {
        let body = json!({
            "node_id": self.node_id,
            "display_name": display_name,
            "role": "HYBRID",
            "public_key": "",
            "session": session(),
            "capabilities": capabilities,
        });
        let response = self
            .http
            .post(format!("{}/api/v1/worker/register", self.base))
            .json(&body)
            .send()
            .await?
            .error_for_status()?;
        Ok(response.json().await?)
    }

    pub async fn heartbeat(&self, capabilities: &NodeCapabilities) -> Result<bool> {
        let body = json!({
            "node_id": self.node_id,
            "rtt_ms": 0.0,
            "capabilities": capabilities,
        });
        let value: Value = self
            .http
            .post(format!("{}/api/v1/worker/heartbeat", self.base))
            .json(&body)
            .send()
            .await?
            .json()
            .await?;
        Ok(value.get("ok").and_then(Value::as_bool).unwrap_or(false))
    }

    pub async fn submit(&self, request: &SubmitRequest) -> Result<SubmitResponse, CoordinatorError> {
        let mut body = serde_json::to_value(request)?;
        if let Some(obj) = body.as_object_mut() {
            obj.insert("submitted_by".into(), json!(self.node_id));
        }
        let response = self
            .http
            .post(format!("{}/api/v1/tasks", self.base))
            .json(&body)
            .send()
            .await?;
        self.decode(response).await
    }

    /// Ask the coordinator to place a task that was submitted with
    /// `schedule: false`.
    ///
    /// `Ok(false)` means the coordinator has no such route (an older build that
    /// placed the task at submit). That is not an error: the upload has already
    /// happened, and the only consequence is the documented race where a worker
    /// can claim before the last input lands.
    pub async fn schedule(&self, task_id: &str) -> Result<bool, CoordinatorError> {
        let response = self
            .http
            .post(format!("{}/api/v1/tasks/{task_id}/schedule", self.base))
            .json(&json!({}))
            .send()
            .await?;
        let status = response.status().as_u16();
        if status == 404 || status == 405 || status == 501 {
            return Ok(false);
        }
        let body = response.bytes().await?;
        if !(200..300).contains(&status) {
            // A rejected placement is real: an unknown task or one that is no
            // longer pending must not be reported as scheduled.
            return Err(CoordinatorError::Status {
                status,
                message: error_message(&body),
            });
        }
        Ok(true)
    }

    pub async fn task(&self, task_id: &str) -> Result<Value, CoordinatorError> {
        let response = self
            .http
            .get(format!("{}/api/v1/tasks/{task_id}", self.base))
            .send()
            .await?;
        self.decode(response).await
    }

    /// One task, in the shape the offload supervisor reads.
    pub async fn task_snapshot(&self, task_id: &str) -> Result<TaskSnapshot, CoordinatorError> {
        let response = self
            .http
            .get(format!("{}/api/v1/tasks/{task_id}", self.base))
            .send()
            .await?;
        self.decode(response).await
    }

    pub async fn cancel(&self, task_id: &str) -> Result<(), CoordinatorError> {
        let response = self
            .http
            .post(format!("{}/api/v1/tasks/{task_id}/cancel", self.base))
            .send()
            .await?;
        let status = response.status().as_u16();
        let body = response.bytes().await?;
        if !(200..300).contains(&status) {
            return Err(CoordinatorError::Status {
                status,
                message: error_message(&body),
            });
        }
        Ok(())
    }

    /// Hashes the coordinator computed over the files the worker uploaded.
    pub async fn manifest(&self, task_id: &str) -> Result<Manifest, CoordinatorError> {
        let response = self
            .http
            .get(format!("{}/api/v1/tasks/{task_id}/manifest", self.base))
            .send()
            .await?;
        self.decode(response).await
    }

    /// Create or replace one input artifact. The body is the file itself.
    pub async fn artifact_put(
        &self,
        task_id: &str,
        name: &str,
        bytes: Vec<u8>,
    ) -> Result<(), CoordinatorError> {
        let response = self
            .transfer
            .put(format!(
                "{}/api/v1/tasks/{task_id}/artifacts/in/{}",
                self.base,
                encode_artifact(name)
            ))
            .body(bytes)
            .send()
            .await?;
        let status = response.status().as_u16();
        let body = response.bytes().await?;
        if !(200..300).contains(&status) {
            return Err(CoordinatorError::Status {
                status,
                message: error_message(&body),
            });
        }
        Ok(())
    }

    /// Pull one output artifact's bytes. The caller verifies them against the
    /// manifest hash before the file is allowed anywhere near a user path.
    pub async fn artifact_get(
        &self,
        task_id: &str,
        name: &str,
    ) -> Result<Vec<u8>, CoordinatorError> {
        let response = self
            .transfer
            .get(format!(
                "{}/api/v1/tasks/{task_id}/artifacts/out/{}",
                self.base,
                encode_artifact(name)
            ))
            .send()
            .await?;
        let status = response.status().as_u16();
        let body = response.bytes().await?;
        if !(200..300).contains(&status) {
            return Err(CoordinatorError::Status {
                status,
                message: error_message(&body),
            });
        }
        Ok(body.to_vec())
    }

    /// Tell the coordinator what landed on the origin, and where.
    /// Initiate a PAKE pairing handshake with the coordinator (`POST /api/v1/pairing/pake/start`).
    pub async fn pake_start(
        &self,
        hello: &mesh_net::pake::PakeClientHello,
    ) -> Result<Value, CoordinatorError> {
        let req = self
            .http
            .post(format!("{}/api/v1/pairing/pake/start", self.base))
            .json(hello);
        self.send_json(req).await
    }

    /// Complete a PAKE pairing handshake (`POST /api/v1/pairing/pake/finish`).
    pub async fn pake_finish(
        &self,
        confirm: &mesh_net::pake::PakeClientConfirm,
    ) -> Result<Value, CoordinatorError> {
        let req = self
            .http
            .post(format!("{}/api/v1/pairing/pake/finish", self.base))
            .json(confirm);
        self.send_json(req).await
    }

    pub async fn restored(
        &self,
        task_id: &str,
        state: &str,
        files: &[(String, String, u64)],
    ) -> Result<(), CoordinatorError> {
        let files: Vec<Value> = files
            .iter()
            .map(|(relative, sha256, size)| {
                json!({ "relative": relative, "sha256": sha256, "size": size })
            })
            .collect();
        let response = self
            .http
            .post(format!("{}/api/v1/tasks/{task_id}/restored", self.base))
            .json(&json!({ "state": state, "files": files }))
            .send()
            .await?;
        let status = response.status().as_u16();
        let body = response.bytes().await?;
        if !(200..300).contains(&status) {
            return Err(CoordinatorError::Status {
                status,
                message: error_message(&body),
            });
        }
        Ok(())
    }
}

/// Percent-encode an artifact name for the `*name` route segment.
///
/// Same rule as the daemon's `transfer::encode_path`: keep `/` so nested names
/// stay readable, escape everything a URL cannot carry (spaces, `#`, `?`).
fn encode_artifact(name: &str) -> String {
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

/// Reduce a coordinator error body to one readable line.
///
/// The daemon answers `{"error": "..."}`; anything else (an HTML error page, a
/// proxy notice) is passed through trimmed so the message is never empty.
fn error_message(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    if let Ok(value) = serde_json::from_str::<Value>(text.trim()) {
        if let Some(message) = value
            .get("error")
            .or_else(|| value.get("message"))
            .and_then(Value::as_str)
        {
            return message.trim().to_string();
        }
    }
    let line = text.trim().lines().next().unwrap_or("").trim();
    if line.is_empty() {
        "(no detail)".to_string()
    } else {
        line.to_string()
    }
}


/// This start of Mesh, so that the room can tell a restart, which loses the
/// jobs running here, from Wi-Fi that was away for a moment.
fn session() -> &'static str {
    static SESSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    SESSION.get_or_init(|| uuid::Uuid::new_v4().simple().to_string())
}

/// How often the supervisor proves the node is still alive.
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);

/// What this machine offers for models: the `llm` runtime, and the llama.cpp
/// RPC device another node places layers on.
///
/// Every heartbeat replaces the capabilities the coordinator holds, so leaving
/// these out erased them five seconds after they were first reported and no
/// layer split could ever find a second device.
fn with_model_offer(mut caps: NodeCapabilities) -> NodeCapabilities {
    if !caps.runtimes.iter().any(|r| r.eq_ignore_ascii_case("llm")) {
        caps.runtimes.push("llm".to_string());
    }
    if crate::worker::RESTING.load(Ordering::Relaxed) {
        caps.runtimes.push(mesh_daemon::router::RESTING.to_string());
    }
    caps.rpc_endpoint = mesh_daemon::rpc_device::endpoint();
    for label in mesh_daemon::router::installed_tool_labels() {
        if !caps.runtimes.contains(label) {
            caps.runtimes.push(label.clone());
        }
    }
    caps
}

/// Keep this node registered for as long as the agent runs.
///
/// Registration is retried until it succeeds, then a heartbeat every
/// [`HEARTBEAT_INTERVAL`] keeps the lease. A coordinator that answers
/// `{"ok": false}` has forgotten us (restart, expiry, eviction), so the loop
/// registers again instead of heartbeating into the void.
pub async fn supervise(
    coordinator: Coordinator,
    display_name: String,
    capabilities: Arc<RwLock<NodeCapabilities>>,
    registered: Arc<AtomicBool>,
    mut shutdown: watch::Receiver<bool>,
) {
    // Starting the device waits for its socket, so keep it off the runtime.
    let _ = tokio::task::spawn_blocking(mesh_daemon::rpc_device::start).await;

    let mut heartbeat = tokio::time::interval(HEARTBEAT_INTERVAL);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The first tick completes immediately; registration happens before it.
    let node_id = coordinator.node_id.clone();
    let base = coordinator.base.clone();

    loop {
        // --- registration ------------------------------------------------
        let caps = with_model_offer(capabilities.read().await.clone());
        match coordinator.register(&display_name, &caps).await {
            Ok(response) => {
                registered.store(true, Ordering::Relaxed);
                let registered_id = response.get("node_id").and_then(Value::as_str);
                tracing::info!(
                    node = %node_id,
                    coordinator = %base,
                    registered_id = ?registered_id,
                    "registered with coordinator"
                );
                break;
            }
            Err(e) => {
                registered.store(false, Ordering::Relaxed);
                tracing::warn!(node = %node_id, coordinator = %base, "registration failed: {e}; retrying");
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(HEARTBEAT_INTERVAL) => {}
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    tracing::info!(node = %node_id, "registration abandoned at shutdown");
                    return;
                }
            }
        }
    }

    // --- heartbeat --------------------------------------------------------
    loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                let caps = with_model_offer(capabilities.read().await.clone());
                beat(&coordinator, &display_name, &caps, &registered).await;
            }
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    tracing::info!(node = %node_id, "coordinator supervisor stopped");
                    return;
                }
            }
        }
    }
}

/// One heartbeat, and what it says about our place in the room.
async fn beat(coordinator: &Coordinator, display_name: &str, caps: &NodeCapabilities, registered: &AtomicBool) {
    let node_id = &coordinator.node_id;
    match coordinator.heartbeat(caps).await {
        // Also after a failed one: the room keeps our place while Wi-Fi is away
        // for a moment, and nothing would leave this laptop otherwise.
        Ok(true) => registered.store(true, Ordering::Relaxed),
        Ok(false) => {
            registered.store(false, Ordering::Relaxed);
            tracing::warn!(node = %node_id, "coordinator lost our registration; re-registering");
            match coordinator.register(display_name, caps).await {
                Ok(_) => {
                    registered.store(true, Ordering::Relaxed);
                    tracing::info!(node = %node_id, "re-registered with coordinator");
                }
                Err(e) => tracing::warn!(node = %node_id, "re-registration failed: {e}"),
            }
        }
        Err(e) => {
            registered.store(false, Ordering::Relaxed);
            tracing::warn!(node = %node_id, "heartbeat failed: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A laptop that joined could send nothing more after Wi-Fi dropped once.
    #[tokio::test]
    async fn a_dropped_heartbeat_is_forgotten_when_the_next_arrives() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let room = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let coordinator = Coordinator::new(format!("http://{}", room.local_addr().unwrap()), "node-1");
        let registered = AtomicBool::new(true);
        let caps = NodeCapabilities::default();

        drop(room);
        beat(&coordinator, "me", &caps, &registered).await;
        assert!(!registered.load(Ordering::Relaxed));

        let room = tokio::net::TcpListener::bind(coordinator.base().trim_start_matches("http://")).await.unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = room.accept().await.unwrap();
            let mut asked = vec![0u8; 64 * 1024];
            let _ = stream.read(&mut asked).await;
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}")
                .await
                .unwrap();
        });
        beat(&coordinator, "me", &caps, &registered).await;
        assert!(registered.load(Ordering::Relaxed));
    }

    #[test]
    fn base_url_is_normalized_once() {
        let coordinator = Coordinator::new("http://127.0.0.1:8080/", "node-1");
        assert_eq!(coordinator.base(), "http://127.0.0.1:8080");
        assert_eq!(coordinator.node_id, "node-1");
    }

    #[test]
    fn submit_request_serializes_the_documented_fields() {
        let request = SubmitRequest {
            name: "job".into(),
            workload_type: "native".into(),
            priority: "normal".into(),
            payload: json!({"program": "echo"}),
            estimated_ms: None,
            timeout_ms: Some(1000),
            requirements: None,
            output_paths: Vec::new(),
            admission_decision: None,
            schedule: true,
        };
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(value["name"], json!("job"));
        assert_eq!(value["timeout_ms"], json!(1000));
        assert!(value["estimated_ms"].is_null());
        // Omitted optionals stay out of the body instead of becoming nulls the
        // coordinator would have to interpret.
        assert!(value.get("requirements").is_none());
        assert!(value.get("output_paths").is_none());
        assert!(value.get("admission_decision").is_none());
        assert_eq!(value["schedule"], json!(true));
    }

    #[test]
    fn a_two_phase_submit_asks_for_no_placement() {
        let request = SubmitRequest {
            name: "job".into(),
            workload_type: "native".into(),
            priority: "normal".into(),
            payload: json!({}),
            estimated_ms: None,
            timeout_ms: None,
            requirements: Some(TaskRequirements {
                cpu_millis: 500,
                memory_bytes: 64 * 1024 * 1024,
                vram_bytes: 0,
                storage_bytes: 0,
                gpu_required: false,
                gpu_backend: None,
                os_requirements: Vec::new(),
                arch_requirements: Vec::new(),
                runtime_id: None,
                timeout_ms: None,
            }),
            output_paths: vec!["**".into()],
            admission_decision: None,
            schedule: false,
        };
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(value["schedule"], json!(false));
        assert_eq!(value["requirements"]["cpu_millis"], json!(500));
        assert_eq!(value["output_paths"], json!(["**"]));
    }

    #[test]
    fn artifact_names_keep_slashes_and_escape_spaces() {
        assert_eq!(encode_artifact("frames/frame 01.png"), "frames/frame%2001.png");
        assert_eq!(encode_artifact(r"frames\a b#c.png"), "frames/a%20b%23c.png");
        assert_eq!(encode_artifact("scene.blend"), "scene.blend");
    }

    #[test]
    fn an_error_body_reduces_to_the_message_it_carries() {
        assert_eq!(
            error_message(br#"{"error":"this network is in single mode"}"#),
            "this network is in single mode"
        );
        assert_eq!(error_message(b"<html>bad gateway</html>"), "<html>bad gateway</html>");
        assert_eq!(error_message(b"   "), "(no detail)");
    }

    #[test]
    fn a_snapshot_reports_terminal_states_and_the_device() {
        let running: TaskSnapshot = serde_json::from_value(json!({
            "task_id": "task-1",
            "state": "RUNNING",
            "assigned_node_id": "node-2",
            "assigned_node_name": "Studio-PC",
        }))
        .unwrap();
        assert!(!running.is_terminal());
        assert_eq!(running.device().as_deref(), Some("Studio-PC"));

        let failed: TaskSnapshot = serde_json::from_value(json!({
            "task_id": "task-2",
            "state": "FAILED",
        }))
        .unwrap();
        assert!(failed.is_terminal());
        assert_eq!(failed.device(), None);
        assert_eq!(failed.progress, 0.0);
    }
}
