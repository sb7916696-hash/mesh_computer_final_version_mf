//! Shared application state for the Mesh-Compute control plane.
//!
//! Every entry point (REST, gRPC, in-process desktop IPC) talks to a single
//! [`AppState`]. The state owns the SQLite store, the live node registry, the
//! live task queue and the scheduling engine. Nothing here is mocked: nodes are
//! real registrations, tasks are real rows in SQLite, and scheduling decisions
//! use the pure algorithm crate.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use anyhow::{Context, Result};
use mesh_algorithms::Scheduler;
use mesh_store::{NodeRecord, Store};
use mesh_types::{
    AdmissionDecision, ClusterId, GovernanceMode, NodeCandidate, NodeCapabilities, NodeId,
    PriorityClass, ResourceVector, SchedulingContext, TaskId, TaskProfile, TaskRequirements,
    TrustState, WorkloadType,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const PROTOCOL_VERSION: i64 = 1;

/// How long a worker lease stays valid. `claim_next` records one per claim so
/// an operator can see which device holds a task, and so a lease that outlives
/// its process is visibly stale.
const LEASE_DURATION_MS: i64 = 120_000;

/// How recently a worker must have asked for work to be considered schedulable.
/// Agents poll once a second, so this tolerates several missed polls without
/// declaring a healthy worker dead.
const POLL_LIVENESS_MS: i64 = 15_000;

/// A task that was placed on a device which then stopped polling is handed back
/// to the queue instead of waiting forever for a worker that will never claim
/// it. Kept well above the poll liveness window so a brief stall is not
/// mistaken for an abandoned assignment.
const ASSIGNED_STALL_MS: i64 = 45_000;

/// How long a dissolved room keeps reporting closed. Joined devices poll the
/// coordinator every few seconds; the window has to outlast a missed poll, and
/// a device that was asleep through it still has the closed status persisted
/// in metadata to find on its next fetch.
const DISSOLVE_VISIBLE_MS: i64 = 5 * 60 * 1000;

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn new_id(prefix: &str) -> String {
    format!("{}-{}", prefix, uuid::Uuid::new_v4().simple())
}

/// A room always has one coordinator and any number of workers, so the default
/// is MULTIPLE. SINGLE (administrator-only submission) is still accepted for a
/// deliberate locked-down room, but it must never be the default: under SINGLE a
/// worker cannot submit its own work, so nothing can be offloaded back to the
/// host.
fn default_network_mode() -> String {
    "MULTIPLE".to_string()
}

/// Normalise a user supplied network type.
fn normalize_network_mode(raw: Option<&str>) -> String {
    match raw.unwrap_or("MULTIPLE").trim().to_uppercase().as_str() {
        "SINGLE" | "ADMIN" | "ONE" => "SINGLE".to_string(),
        _ => "MULTIPLE".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Views (serialised straight to the desktop UI)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClusterView {
    pub cluster_id: String,
    pub room_name: String,
    pub coordinator_node_id: String,
    pub governance: String,
    /// "SINGLE" = only the administrator may submit work, "MULTIPLE" = every
    /// device in the network may submit while also executing.
    #[serde(default = "default_network_mode")]
    pub network_mode: String,
    pub protocol_version: i64,
    pub status: String,
    pub created_at_ms: i64,
    /// Start of the current room's task ledger. Creating or joining a room
    /// resets this, so the ledger of a new room begins at zero even though the
    /// rows of earlier rooms still exist in the database.
    #[serde(default)]
    pub ledger_epoch_ms: i64,
    pub version: String,
    pub node_count: usize,
    pub online_nodes: usize,
    pub task_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeView {
    pub node_id: String,
    pub display_name: String,
    pub role: String,
    pub status: String,
    pub trust_state: String,
    pub os_name: String,
    pub os_version: String,
    pub architecture: String,
    pub hostname: String,
    pub cpu_model: String,
    pub cpu_cores: u32,
    pub cpu_utilization: f32,
    pub memory_total_bytes: u64,
    pub memory_available_bytes: u64,
    pub gpu_model: String,
    pub vram_total_bytes: u64,
    pub storage_available_bytes: u64,
    pub runtimes: Vec<String>,
    /// `host:port` of this node's llama.cpp RPC device, when it offers one.
    /// This is what makes the node a target for part of a split model.
    pub rpc_endpoint: Option<String>,
    pub queue_depth: u32,
    pub rtt_ms: f32,
    pub last_seen_ms: i64,
    pub registered_at_ms: i64,
}

impl NodeView {
    fn from_entry(e: &NodeEntry) -> Self {
        let gpu = e.capabilities.gpus.first();
        Self {
            node_id: e.node_id.clone(),
            display_name: e.display_name.clone(),
            role: e.role.clone(),
            status: e.status.clone(),
            trust_state: e.trust_state.clone(),
            os_name: e.os_name.clone(),
            os_version: e.os_version.clone(),
            architecture: e.architecture.clone(),
            hostname: e.hostname.clone(),
            cpu_model: e.capabilities.cpu.model.clone(),
            cpu_cores: e.capabilities.cpu.logical_cores,
            cpu_utilization: e.capabilities.cpu.utilization_percent,
            memory_total_bytes: e.capabilities.memory.total_bytes,
            memory_available_bytes: e.capabilities.memory.available_bytes,
            gpu_model: gpu.map(|g| g.model.clone()).unwrap_or_default(),
            vram_total_bytes: gpu.map(|g| g.total_vram_bytes).unwrap_or(0),
            storage_available_bytes: e.capabilities.storage.available_bytes,
            runtimes: e.capabilities.runtimes.clone(),
            rpc_endpoint: e.capabilities.rpc_endpoint.clone(),
            queue_depth: e.queue_depth,
            rtt_ms: e.rtt_ms,
            last_seen_ms: e.last_seen_ms,
            registered_at_ms: e.registered_at_ms,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskView {
    pub task_id: String,
    pub name: String,
    pub workload_type: String,
    pub state: String,
    pub priority: u8,
    pub progress: f32,
    pub created_at_ms: i64,
    pub started_at_ms: Option<i64>,
    pub completed_at_ms: Option<i64>,
    pub assigned_node_id: Option<String>,
    pub assigned_node_name: Option<String>,
    /// Device that sent this work. The result belongs to it: a worker that
    /// submits from the network sees its own tasks and their output, not just
    /// the administrator.
    pub submitted_by: String,
    pub submitted_by_name: Option<String>,
    pub estimated_ms: Option<u64>,
    pub plan_reason: Option<String>,
    /// How the task travels, chosen by the mechanism router.
    /// The router's verdict: the kind of job and any tool it needs.
    pub route: String,
    pub mechanism: Option<String>,
    pub payload: Value,
    pub result: Option<Value>,
    pub error: Option<String>,
    /// How many times a worker has started executing this task.
    pub attempts: u32,
    /// Node that owns this task's result. It is not the same concept as
    /// `submitted_by`: the submitter is who asked for the work, the origin is
    /// what the result belongs to.
    pub origin_node_id: String,
    /// The admission decision the origin recorded before the work left it.
    pub admission: Option<AdmissionDecision>,
    /// The execution attempt currently owning the task, if any.
    pub attempt_id: Option<String>,
    /// The lease authorising that attempt, if any.
    pub lease_id: Option<String>,
    /// Monotonic per-task fence. A completion carrying an older token is
    /// refused, so a restarted worker cannot finish work it no longer owns.
    pub fencing_token: u64,
    /// `none`, `pending`, `restored` or `failed`.
    pub restore_state: String,
    pub input_transfer_state: String,
    pub output_transfer_state: String,
    pub input_bytes: u64,
    pub output_bytes: u64,
    /// Files the origin expects back from this task.
    pub output_paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetricsView {
    pub uptime_ms: i64,
    pub nodes_total: usize,
    pub nodes_online: usize,
    pub tasks_total: usize,
    pub tasks_pending: usize,
    pub tasks_running: usize,
    pub tasks_completed: usize,
    pub tasks_failed: usize,
    pub avg_cpu_utilization: f32,
    pub total_memory_bytes: u64,
    pub available_memory_bytes: u64,
    pub total_vram_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessModelView {
    pub id: String,
    pub name: String,
    pub service: String,
    pub endpoint: String,
    pub quantization: Option<String>,
    pub context_limit: Option<u64>,
    pub size_bytes: Option<u64>,
}

// ---------------------------------------------------------------------------
// Internal records
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct NodeEntry {
    pub node_id: String,
    pub display_name: String,
    pub role: String,
    pub os_name: String,
    pub os_version: String,
    pub architecture: String,
    pub hostname: String,
    pub trust_state: String,
    pub status: String,
    pub last_seen_ms: i64,
    pub registered_at_ms: i64,
    pub capabilities: NodeCapabilities,
    pub queue_depth: u32,
    pub rtt_ms: f32,
    /// Last time this node asked for work. The scheduler only places tasks on
    /// devices that are actually polling, so a laptop whose donation gate is
    /// blocking (on battery, throttled, paused) never receives an assignment it
    /// would silently never run.
    pub last_poll_ms: i64,
}

#[derive(Debug, Clone)]
pub struct TaskEntry {
    pub task_id: String,
    pub name: String,
    pub workload_type: String,
    pub state: String,
    pub priority: u8,
    pub progress: f32,
    pub created_at_ms: i64,
    pub started_at_ms: Option<i64>,
    pub completed_at_ms: Option<i64>,
    pub assigned_node_id: Option<String>,
    pub assigned_node_name: Option<String>,
    /// Device that submitted the work and therefore owns the output.
    pub submitter_node_id: String,
    pub submitter_node_name: Option<String>,
    pub estimated_ms: Option<u64>,
    pub plan_reason: Option<String>,
    /// How this task travels: `local`, `remote_single`, `distributed`,
    /// `layer_split` or `remote_session`. Chosen by the mechanism router from
    /// the workload's shape, not from where the scheduler happened to place it.
    pub mechanism: Option<String>,
    pub payload: Value,
    pub result: Option<Value>,
    pub error: Option<String>,
    /// How many times a worker has started executing this task.
    pub attempts: u32,
    pub requirements: TaskRequirements,
    pub timeout_ms: u64,
    /// Node that owns the result. Today it is seeded from the resolved
    /// submitter; the two are kept apart because the long-term model allows a
    /// task to be submitted on behalf of, or re-homed to, another device.
    pub origin_node_id: String,
    /// Admission decision the origin made before handing the work over.
    pub admission: Option<AdmissionDecision>,
    pub attempt_id: Option<String>,
    pub lease_id: Option<String>,
    /// Monotonic per-task fence, incremented on every claim.
    pub fencing_token: u64,
    pub restore_state: String,
    pub input_transfer_state: String,
    pub output_transfer_state: String,
    pub input_bytes: u64,
    pub output_bytes: u64,
    pub output_paths: Vec<String>,
}

/// The task list is readable by the whole room; the token that opens the
/// owner's files is only for the device running the job.
fn without_token(payload: &Value) -> Value {
    let mut payload = payload.clone();
    if let Some(guest) = payload.get_mut("guest").and_then(Value::as_object_mut) {
        guest.remove("token");
    }
    payload
}

impl TaskEntry {
    fn view(&self) -> TaskView {
        TaskView {
            task_id: self.task_id.clone(),
            name: self.name.clone(),
            workload_type: self.workload_type.clone(),
            state: self.state.clone(),
            priority: self.priority,
            progress: self.progress,
            created_at_ms: self.created_at_ms,
            started_at_ms: self.started_at_ms,
            completed_at_ms: self.completed_at_ms,
            assigned_node_id: self.assigned_node_id.clone(),
            assigned_node_name: self.assigned_node_name.clone(),
            plan_reason: self.plan_reason.clone(),
            route: crate::router::route_job(&self.workload_type, &self.payload).describe(),
            mechanism: self.mechanism.clone(),
            submitted_by: self.submitter_node_id.clone(),
            submitted_by_name: self.submitter_node_name.clone(),
            estimated_ms: self.estimated_ms,
            payload: without_token(&self.payload),
            result: self.result.clone(),
            error: self.error.clone(),
            attempts: self.attempts,
            origin_node_id: self.origin_node_id.clone(),
            admission: self.admission.clone(),
            attempt_id: self.attempt_id.clone(),
            lease_id: self.lease_id.clone(),
            fencing_token: self.fencing_token,
            restore_state: self.restore_state.clone(),
            input_transfer_state: self.input_transfer_state.clone(),
            output_transfer_state: self.output_transfer_state.clone(),
            input_bytes: self.input_bytes,
            output_bytes: self.output_bytes,
            output_paths: self.output_paths.clone(),
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self.state.as_str(), "COMPLETED" | "FAILED" | "CANCELLED")
    }
}

// ---------------------------------------------------------------------------
// Requests / responses
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct SubmitTaskRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub workload_type: Option<String>,
    #[serde(default)]
    pub priority: Option<String>,
    #[serde(default)]
    pub payload: Option<Value>,
    #[serde(default)]
    pub requirements: Option<TaskRequirements>,
    #[serde(default)]
    pub estimated_ms: Option<u64>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Node id of the device that submitted the work. A worker sets this so the
    /// coordinator can enforce the network mode and record the origin.
    #[serde(default)]
    pub submitted_by: Option<String>,
    /// Admission decision the origin reached before submitting. Recorded with
    /// the task so the reason it was offloaded survives a restart.
    #[serde(default)]
    pub admission_decision: Option<AdmissionDecision>,
    /// Files the origin expects back, relative to the worker's work directory.
    #[serde(default)]
    pub output_paths: Option<Vec<String>>,
    /// Whether the coordinator should place the task as soon as it is stored.
    ///
    /// An origin that has to upload its inputs first sends `false`, then calls
    /// `POST /api/v1/tasks/:id/schedule` once the bytes are in the store. Any
    /// other value keeps the single-request behaviour.
    #[serde(default)]
    pub schedule: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SubmitTaskResponse {
    pub task_id: String,
    pub state: String,
    pub assigned_node_id: Option<String>,
    pub assigned_node_name: Option<String>,
    pub plan_reason: Option<String>,
    /// The device the coordinator recorded as the owner of this task's output.
    /// It is the resolved value, not the caller's claim.
    pub submitted_by: String,
    pub submitted_by_name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RegisterNodeRequest {
    #[serde(default)]
    pub node_id: Option<String>,
    pub display_name: String,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub capabilities: Option<NodeCapabilities>,
    #[serde(default)]
    pub public_key: Option<String>,
    /// New each time Mesh starts there. Older versions do not send it.
    #[serde(default)]
    pub session: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RegisterNodeResponse {
    pub node_id: String,
    pub accepted: bool,
    pub cluster_id: String,
    pub lease_duration_ms: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HeartbeatRequest {
    pub node_id: String,
    #[serde(default)]
    pub rtt_ms: f32,
    #[serde(default)]
    pub capabilities: Option<NodeCapabilities>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HeartbeatResponse {
    pub ok: bool,
    pub server_time_ms: i64,
    pub lease_duration_ms: i64,
    /// The room's state as the coordinator sees it. `closed` means the host
    /// dissolved the network: the worker must leave rather than treat the lost
    /// registration as something to repair by re-registering.
    pub cluster_status: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskAssignment {
    pub task_id: String,
    pub name: String,
    pub workload_type: String,
    pub payload: Value,
    pub timeout_ms: u64,
    pub priority: u8,
    /// Fence for this claim. The worker must send it back on completion; an
    /// older token is refused because the task has since been re-issued.
    pub fencing_token: u64,
    pub attempt_id: String,
    pub lease_id: String,
    /// Node the result belongs to.
    pub origin_node_id: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CompleteTaskRequest {
    pub node_id: String,
    pub task_id: String,
    pub success: bool,
    #[serde(default)]
    pub result: Option<Value>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    /// Fence from the assignment. Optional so older agents keep working, but
    /// when present it must not be older than the task's current token.
    #[serde(default)]
    pub fencing_token: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProgressRequest {
    pub task_id: String,
    pub progress: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct PairingCodeView {
    pub code: String,
    pub expires_at_ms: i64,
    pub attempts_remaining: u32,
}

// ---------------------------------------------------------------------------
// Network onboarding (create / join)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct CreateNetworkRequest {
    pub room_name: String,
    #[serde(default)]
    pub admin_name: Option<String>,
    #[serde(default)]
    pub admin_node_id: Option<String>,
    /// "SINGLE" or "MULTIPLE"; defaults to MULTIPLE so a worker can submit work.
    #[serde(default)]
    pub network_mode: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct JoinNetworkRequest {
    pub code: String,
    pub display_name: String,
    #[serde(default)]
    pub node_id: Option<String>,
    #[serde(default)]
    pub capabilities: Option<NodeCapabilities>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NetworkSession {
    pub cluster: ClusterView,
    /// "ADMIN" when this host owns the network, "MEMBER" when it joined one.
    pub role: String,
    pub local_node_id: String,
    pub is_admin: bool,
    /// Network type selected when the network was created.
    pub network_mode: String,
    /// Only present for the admin host.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pairing_code: Option<PairingCodeView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct JoinNetworkResponse {
    pub accepted: bool,
    pub cluster: ClusterView,
    pub node_id: String,
    pub role: String,
    pub lease_duration_ms: i64,
}

// ---------------------------------------------------------------------------
// AppState
// ---------------------------------------------------------------------------

pub struct AppState {
    pub store: Mutex<Store>,
    pub cluster: RwLock<ClusterView>,
    pub nodes: RwLock<HashMap<String, NodeEntry>>,
    pub tasks: RwLock<HashMap<String, TaskEntry>>,
    pub pairing: Mutex<mesh_security::PairingManager>,
    /// The most recently issued pairing code, retained so the admin host can
    /// display it again after creation.
    pub last_pairing_code: Mutex<Option<PairingCodeView>>,
    pub scheduler: Scheduler,
    pub local_node_id: String,
    /// Node IDs on the coordinator host that represent the local administrator
    /// (for example the resident `mesh-agent` running on the host machine).
    pub admin_node_ids: RwLock<Vec<String>>,
    /// "SINGLE" (only the administrator submits) or "MULTIPLE" (every device
    /// submits and executes). Persisted in `schema_metadata`.
    pub network_mode: RwLock<String>,
    /// Files staged in for, and collected out of, every task.
    pub artifacts: crate::artifacts::ArtifactStore,
    pub started_at_ms: i64,
    /// The REST port this coordinator actually bound. Used by the LLM gateway to
    /// call back into its own task API; it is learned after binding, so it is
    /// set at start-up rather than in the constructor.
    pub http_port: std::sync::atomic::AtomicU16,
    /// When the host last dissolved its room, in milliseconds. While this is
    /// recent the cluster reports itself as `closed`, which is how a joined
    /// device learns that the host ended the network and disconnects instead of
    /// polling a room that no longer exists. Zero means no recent dissolve.
    pub dissolved_at_ms: std::sync::atomic::AtomicI64,
    /// When the current room's ledger started. Tasks created earlier belong to
    /// a previous room and are hidden from every member.
    pub ledger_epoch_ms: std::sync::atomic::AtomicI64,
    /// When each device joined the current room. A device sees only tasks
    /// created at or after its own join time.
    pub joined_at: RwLock<HashMap<String, i64>>,
    /// The last known start of Mesh on each device.
    sessions: Mutex<HashMap<String, String>>,
    /// Games that can be streamed from this host, plus the live session.
    pub stream: crate::stream::StreamManager,
}

impl AppState {
    pub fn open(config: &mesh_config::MeshConfig, db_path: &Path) -> Result<Arc<Self>> {
        let store = Store::open(db_path)
            .with_context(|| format!("opening sqlite at {}", db_path.display()))?;
        store
            .migrate(include_str!("../../../migrations/001_initial_schema.sql"))
            .context("running migrations")?;
        ensure_task_columns(&store)?;
        migrate_origin_agent(&store)?;
        // Task files live next to the database, so a backup of the data
        // directory carries the rendered frames and checkpoints with it.
        let artifacts_root = match db_path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p.join("artifacts"),
            _ => PathBuf::from("artifacts"),
        };
        let state = Self::from_store(store, config, artifacts_root)?;
        if let Some(agent_id) = read_host_agent_node_id() {
            state.register_admin_node(&agent_id);
        }
        Ok(state)
    }

    pub fn open_in_memory(config: &mesh_config::MeshConfig) -> Result<Arc<Self>> {
        let store = Store::open_in_memory()?;
        store.migrate(include_str!("../../../migrations/001_initial_schema.sql"))?;
        ensure_task_columns(&store)?;
        migrate_origin_agent(&store)?;
        let artifacts_root = std::env::temp_dir().join(format!("mesh-artifacts-mem-{}", new_id("t")));
        Self::from_store(store, config, artifacts_root)
    }

    fn from_store(
        store: Store,
        config: &mesh_config::MeshConfig,
        artifacts_root: std::path::PathBuf,
    ) -> Result<Arc<Self>> {
        let now = now_ms();

        // Stable cluster id / local node id are persisted in schema_metadata so
        // restarts keep identity.
        let cluster_id = read_or_insert_meta(&store, "cluster_id", &new_id("cluster"))?;
        let local_node_id = read_or_insert_meta(&store, "local_node_id", &new_id("node"))?;
        let room_name = read_or_insert_meta(&store, "room_name", "Mesh Room")?;
        let network_mode = read_or_insert_meta(&store, "network_mode", default_network_mode().as_str())?;

        store
            .execute(
                "INSERT OR IGNORE INTO clusters (cluster_id, room_name, owner_node_id, \
                 governance_mode, protocol_version, status, created_at_ms, updated_at_ms) \
                 VALUES (?1, ?2, ?3, 'MASTER_SLAVE', ?4, 'active', ?5, ?6)",
                &[
                    &cluster_id,
                    &room_name,
                    &local_node_id,
                    &PROTOCOL_VERSION,
                    &now,
                    &now,
                ],
            )
            .context("inserting cluster row")?;

        // Real hardware sample for this host.
        let mut telemetry = mesh_telemetry::TelemetryCollector::new();
        let caps = telemetry.sample();

        let role = match config.node.role.to_uppercase().as_str() {
            "COORDINATOR" => "COORDINATOR",
            "WORKER" => "WORKER",
            _ => "HYBRID",
        };

        let mut nodes = HashMap::new();
        nodes.insert(
            local_node_id.clone(),
            NodeEntry {
                node_id: local_node_id.clone(),
                display_name: config.node.display_name.clone(),
                role: role.to_string(),
                os_name: caps.platform.os_name.clone(),
                os_version: caps.platform.os_version.clone(),
                architecture: caps.platform.architecture.clone(),
                hostname: caps.platform.hostname.clone(),
                trust_state: "trusted".into(),
                status: "online".into(),
                last_seen_ms: now,
                registered_at_ms: now,
                capabilities: caps.clone(),
                queue_depth: 0,
                rtt_ms: 0.0,
                // The coordinator host is always eligible to run its own work.
                last_poll_ms: now,
            },
        );

        persist_node(
            &store,
            &cluster_id,
            &NodeEntry {
                node_id: local_node_id.clone(),
                display_name: config.node.display_name.clone(),
                role: role.to_string(),
                os_name: caps.platform.os_name.clone(),
                os_version: caps.platform.os_version.clone(),
                architecture: caps.platform.architecture.clone(),
                hostname: caps.platform.hostname.clone(),
                trust_state: "trusted".into(),
                status: "online".into(),
                last_seen_ms: now,
                registered_at_ms: now,
                capabilities: caps.clone(),
                queue_depth: 0,
                rtt_ms: 0.0,
                last_poll_ms: now,
            },
        )?;

        let saved_admin_agent = read_meta_opt(&store, "admin_agent_node_id");
        let dissolved_at_ms = read_meta_opt(&store, "dissolved_at_ms")
            .and_then(|v| v.trim().parse::<i64>().ok())
            .unwrap_or(0);
        // The ledger epoch survives restarts: resuming the same room keeps its
        // history, while creating a new room resets it to that moment.
        //
        // When no room has ever been created the key is absent. Defaulting to
        // `now` there was wrong: the default "Mesh Room" keeps its history, but
        // a restart moved the epoch forward and every earlier task vanished from
        // the list while remaining in the database. Unknown means "before
        // anything", so nothing is hidden until a room is deliberately created.
        let ledger_epoch_ms = read_meta_opt(&store, "ledger_epoch_ms")
            .and_then(|v| v.trim().parse::<i64>().ok())
            .unwrap_or(0);
        let joined_at = nodes
            .iter()
            .map(|(id, n)| (id.clone(), n.registered_at_ms))
            .collect::<HashMap<String, i64>>();
        // The stream library and its session live beside the database.
        let stream_data_dir = artifacts_root
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| artifacts_root.clone());
        let initial_status = if room_name == "Mesh Room" { "standalone" } else { "running" };
        let state = Arc::new(Self {
            store: Mutex::new(store),
            cluster: RwLock::new(ClusterView {
                cluster_id,
                room_name,
                coordinator_node_id: local_node_id.clone(),
                governance: "MASTER_SLAVE".into(),
                network_mode: network_mode.clone(),
                protocol_version: PROTOCOL_VERSION,
                // A coordinator that has no named room of its own is standalone.
                // Reporting `running` here made a restarted host look like it
                // was still hosting a room it had already left.
                status: initial_status.into(),
                created_at_ms: now,
                ledger_epoch_ms,
                version: VERSION.into(),
                node_count: 1,
                online_nodes: 1,
                task_count: 0,
            }),
            nodes: RwLock::new(nodes),
            tasks: RwLock::new(HashMap::new()),
            pairing: Mutex::new(mesh_security::PairingManager::new()),
            last_pairing_code: Mutex::new(None),
            scheduler: Scheduler::new(),
            local_node_id: local_node_id.clone(),
            admin_node_ids: RwLock::new({
                let mut ids = vec![local_node_id];
                if let Some(saved_admin) = saved_admin_agent {
                    if !saved_admin.trim().is_empty() && !ids.contains(&saved_admin) {
                        ids.push(saved_admin);
                    }
                }
                ids
            }),
            network_mode: RwLock::new(network_mode),
            artifacts: crate::artifacts::ArtifactStore::new(artifacts_root),
            started_at_ms: now,
            // Overwritten once the REST listener has a real port.
            http_port: std::sync::atomic::AtomicU16::new(0),
            dissolved_at_ms: std::sync::atomic::AtomicI64::new(dissolved_at_ms),
            ledger_epoch_ms: std::sync::atomic::AtomicI64::new(ledger_epoch_ms),
            joined_at: RwLock::new(joined_at),
            sessions: Mutex::default(),
            stream: crate::stream::StreamManager::new_with_autoscan(&stream_data_dir),
        });

        state.load_tasks_from_db()?;
        state.refresh_cluster_counts();
        Ok(state)
    }

    // -- cluster ------------------------------------------------------------

    pub fn is_admin_node(&self, node_id: &str) -> bool {
        let trimmed = node_id.trim();
        if trimmed.is_empty() {
            return false;
        }
        trimmed == self.local_node_id || self.admin_node_ids.read().unwrap().iter().any(|id| id == trimmed)
    }

    pub fn is_member_node(&self, node_id: &str) -> bool {
        let trimmed = node_id.trim();
        if trimmed.is_empty() {
            return false;
        }
        self.is_admin_node(trimmed) || self.nodes.read().unwrap().contains_key(trimmed)
    }

    pub fn register_admin_node(&self, node_id: &str) {
        let trimmed = node_id.trim();
        if trimmed.is_empty() {
            return;
        }
        let mut ids = self.admin_node_ids.write().unwrap();
        if !ids.iter().any(|id| id == trimmed) {
            ids.push(trimmed.to_string());
        }
    }

    pub fn cluster_view(&self) -> ClusterView {
        self.cluster_view_scoped(None)
    }

    /// The room summary as one device may see it. `task_count` follows the same
    /// watermark as the task list, so a device that joined late is not told the
    /// room holds more work than its own list shows.
    pub fn cluster_view_scoped(&self, node_id: Option<&str>) -> ClusterView {
        self.refresh_cluster_counts();
        let mut view = self.cluster.read().unwrap().clone();
        if node_id.map(str::trim).filter(|s| !s.is_empty()).is_some() {
            let since = self.visible_since(node_id);
            view.task_count = self
                .tasks
                .read()
                .unwrap()
                .values()
                .filter(|t| t.created_at_ms >= since)
                .count();
        }
        // A dissolved room must look closed to every joined device for long
        // enough that one polling interval cannot miss it. After the window it
        // settles back to standalone, which is what the old host now is.
        let dissolved = self.dissolved_at_ms.load(std::sync::atomic::Ordering::Relaxed);
        if dissolved > 0 {
            let age = now_ms().saturating_sub(dissolved);
            if age < DISSOLVE_VISIBLE_MS {
                view.status = "closed".into();
            }
        }
        view.ledger_epoch_ms = self.ledger_epoch_at();
        view
    }

    /// Start of the current room's task ledger, in milliseconds.
    pub fn ledger_epoch_at(&self) -> i64 {
        self.ledger_epoch_ms
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The oldest task a caller may see: the later of the room's epoch and the
    /// moment this device joined.
    ///
    /// One place computes it so the list, the counters and the single-task
    /// reads cannot disagree. An unknown or absent device is the host, which
    /// sees the whole room from its epoch.
    pub fn visible_since(&self, node_id: Option<&str>) -> i64 {
        let epoch = self.ledger_epoch_at();
        node_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|id| self.joined_at_for(id))
            .map(|at| at.max(epoch))
            .unwrap_or(epoch)
    }

    /// Reset the ledger to zero. Called when a room is created, so a new room
    /// never inherits the history of the last one. Rows are kept (tasks are
    /// referenced by foreign keys) but nothing older than the epoch is shown.
    fn begin_ledger_epoch(&self, now: i64) {
        let max_existing = self
            .tasks
            .read()
            .unwrap()
            .values()
            .map(|t| t.created_at_ms)
            .max()
            .unwrap_or(0);
        let epoch = now.max(max_existing.saturating_add(1));
        self.ledger_epoch_ms
            .store(epoch, std::sync::atomic::Ordering::Relaxed);
        {
            let mut joined = self.joined_at.write().unwrap();
            joined.clear();
            joined.insert(self.local_node_id.clone(), epoch);
        }
        let _ = self.store.lock().unwrap().execute(
            "INSERT INTO schema_metadata (key, value) VALUES ('ledger_epoch_ms', ?1) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            &[&epoch.to_string()],
        );
        self.cluster.write().unwrap().ledger_epoch_ms = epoch;
    }

    /// When `node_id` joined the current room, in milliseconds.
    pub fn joined_at_for(&self, node_id: &str) -> Option<i64> {
        let id = node_id.trim();
        if id.is_empty() {
            return None;
        }
        self.joined_at
            .read()
            .unwrap()
            .get(id)
            .copied()
            .or_else(|| {
                self.nodes
                    .read()
                    .unwrap()
                    .get(id)
                    .map(|n| n.registered_at_ms)
            })
    }

    /// Whether the host has dissolved this room recently enough that a joined
    /// device must still be told it is closed.
    ///
    /// Every path that could revive the room - register, heartbeat, claim - asks
    /// this first. Without it a worker's own retry loop undid the dissolve.
    fn room_is_dissolved(&self) -> bool {
        let dissolved = self
            .dissolved_at_ms
            .load(std::sync::atomic::Ordering::Relaxed);
        dissolved > 0 && now_ms().saturating_sub(dissolved) < DISSOLVE_VISIBLE_MS
    }

    /// The dissolve window applies to devices that were *in* the closed room.
    /// The host's own agent is never one of them: it lives on this machine, and
    /// locking it out for the whole window left the host with no worker and a
    /// "coordinator down" screen after every leave.
    fn room_closed_for(&self, node_id: &str) -> bool {
        if !self.room_is_dissolved() {
            return false;
        }
        let is_host_side = node_id == self.local_node_id
            || self.admin_node_ids.read().unwrap().iter().any(|id| id == node_id);
        !is_host_side
    }

    fn refresh_cluster_counts(&self) {
        let nodes = self.nodes.read().unwrap();
        let tasks = self.tasks.read().unwrap();
        let mut c = self.cluster.write().unwrap();
        let has_workers = nodes.values().any(|n| n.role != "COORDINATOR");
        if has_workers {
            c.node_count = nodes.values().filter(|n| n.role != "COORDINATOR").count();
            c.online_nodes = nodes.values().filter(|n| n.status == "online" && n.role != "COORDINATOR").count();
        } else {
            c.node_count = nodes.len();
            c.online_nodes = nodes.values().filter(|n| n.status == "online").count();
        }
        c.task_count = tasks
            .values()
            .filter(|t| t.created_at_ms >= self.ledger_epoch_at())
            .count();
    }

    pub fn register_node(&self, req: RegisterNodeRequest) -> Result<RegisterNodeResponse> {
        // A worker whose room the host just deleted re-registers as soon as its
        // heartbeat fails. Without this check that retry rebuilt the room the
        // host had walked away from, and it looked alive to everyone again.
        if req
            .node_id
            .as_deref()
            .map(|id| self.room_closed_for(id))
            .unwrap_or_else(|| self.room_is_dissolved())
        {
            anyhow::bail!("the host closed this room");
        }
        let now = now_ms();
        let cluster_id = self.cluster.read().unwrap().cluster_id.clone();
        let node_id = req
            .node_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| new_id("node"));

        let caps = req
            .capabilities
            .clone()
            .unwrap_or_else(NodeCapabilities::default);

        // Keep the first join time for a device that re-registers after a
        // reconnect. It is the watermark that decides which tasks it can see.
        let joined_at_ms = {
            let mut joined = self.joined_at.write().unwrap();
            match joined.get(&node_id).copied() {
                Some(at) => at,
                None => {
                    joined.insert(node_id.clone(), now);
                    now
                }
            }
        };

        let entry = NodeEntry {
            node_id: node_id.clone(),
            display_name: req.display_name.clone(),
            role: req.role.clone().unwrap_or_else(|| "WORKER".into()),
            os_name: caps.platform.os_name.clone(),
            os_version: caps.platform.os_version.clone(),
            architecture: caps.platform.architecture.clone(),
            hostname: caps.platform.hostname.clone(),
            trust_state: "trusted".into(),
            status: "online".into(),
            last_seen_ms: now,
            registered_at_ms: joined_at_ms,
            capabilities: caps,
            queue_depth: 0,
            rtt_ms: 0.0,
            last_poll_ms: 0,
        };

        persist_node(&self.store.lock().unwrap(), &cluster_id, &entry)?;
        self.nodes.write().unwrap().insert(node_id.clone(), entry);
        // Mesh was started again there, so what it was running is gone.
        if let Some(session) = req.session.clone() {
            let before = self.sessions.lock().unwrap().insert(node_id.clone(), session.clone());
            if before.is_some_and(|before| before != session) {
                self.fail_abandoned(Some(&node_id));
            }
        }
        self.refresh_cluster_counts();

        tracing::info!(node = %node_id, name = %req.display_name, "node registered");
        Ok(RegisterNodeResponse {
            node_id,
            accepted: true,
            cluster_id,
            lease_duration_ms: 30_000,
        })
    }

    pub fn heartbeat(&self, req: HeartbeatRequest) -> HeartbeatResponse {
        let now = now_ms();
        // Answer a dissolved room explicitly. `ok: false` alone was read as a
        // dropped registration, which the worker answered by re-registering.
        if self.room_closed_for(&req.node_id) {
            return HeartbeatResponse {
                ok: false,
                server_time_ms: now,
                lease_duration_ms: 0,
                cluster_status: "closed".into(),
            };
        }
        let mut refreshed_status = false;
        let resp = {
            let mut nodes = self.nodes.write().unwrap();
            if let Some(n) = nodes.get_mut(&req.node_id) {
                refreshed_status = n.status != "online";
                n.last_seen_ms = now;
                n.status = "online".into();
                n.rtt_ms = req.rtt_ms;
                if let Some(caps) = req.capabilities {
                    if !caps.platform.os_name.is_empty() {
                        n.os_name = caps.platform.os_name.clone();
                    }
                    if !caps.platform.os_version.is_empty() {
                        n.os_version = caps.platform.os_version.clone();
                    }
                    if !caps.platform.architecture.is_empty() {
                        n.architecture = caps.platform.architecture.clone();
                    }
                    if !caps.platform.hostname.is_empty() {
                        n.hostname = caps.platform.hostname.clone();
                    }
                    n.capabilities = caps;
                }
                HeartbeatResponse {
                    ok: true,
                    server_time_ms: now,
                    lease_duration_ms: 30_000,
                    cluster_status: "online".into(),
                }
            } else {
                HeartbeatResponse {
                    ok: false,
                    server_time_ms: now,
                    lease_duration_ms: 0,
                    cluster_status: "unknown".into(),
                }
            }
        };
        if refreshed_status {
            self.refresh_cluster_counts();
        }
        resp
    }

    pub fn list_nodes(&self) -> Vec<NodeView> {
        let nodes = self.nodes.read().unwrap();
        let has_workers = nodes.values().any(|n| n.role != "COORDINATOR");
        let mut v: Vec<NodeView> = nodes
            .values()
            .filter(|n| !has_workers || n.role != "COORDINATOR")
            .map(NodeView::from_entry)
            .collect();
        v.sort_by(|a, b| a.display_name.cmp(&b.display_name));
        v
    }

    pub fn get_node(&self, node_id: &str) -> Option<NodeView> {
        self.nodes
            .read()
            .unwrap()
            .get(node_id)
            .map(NodeView::from_entry)
    }

    pub fn remove_node(&self, node_id: &str) -> bool {
        let mut nodes = self.nodes.write().unwrap();
        let removed = nodes.remove(node_id).is_some();
        drop(nodes);
        if removed {
            self.refresh_cluster_counts();
            tracing::info!(node = %node_id, "node removed from coordinator");
            self.fail_abandoned(Some(node_id));
        }
        removed
    }

    /// Mark stale nodes suspect and offline. Called by the background tick.
    pub fn reap_nodes(&self, suspect_after_ms: i64, offline_after_ms: i64) -> Vec<String> {
        let now = now_ms();
        let mut changed = Vec::new();
        let mut nodes = self.nodes.write().unwrap();
        for n in nodes.values_mut() {
            // The coordinator host always sees itself as online.
            if n.node_id == self.local_node_id {
                n.last_seen_ms = now;
                n.status = "online".into();
                continue;
            }
            let age = now - n.last_seen_ms;
            let next = if age > offline_after_ms {
                "offline"
            } else if age > suspect_after_ms {
                "suspect"
            } else {
                "online"
            };
            if n.status != next {
                n.status = next.to_string();
                changed.push(n.node_id.clone());
            }
        }
        changed
    }

    // -- tasks --------------------------------------------------------------

    pub fn submit_task(&self, req: SubmitTaskRequest) -> Result<SubmitTaskResponse> {
        let now = now_ms().max(self.ledger_epoch_at());

        if let Some(who) = req.submitted_by.as_deref() {
            if self.blocked().iter().any(|b| b == who) {
                anyhow::bail!("the host has blocked this device");
            }
        }

        // In SINGLE mode the administrator is the only submitter. A browser
        // worker that sends work is rejected here, not in the UI.
        if self.network_mode.read().unwrap().as_str() == "SINGLE" {
            if let Some(who) = req
                .submitted_by
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if !self.is_admin_node(who) {
                    anyhow::bail!(
                        "this network is in single mode: only the administrator can submit tasks"
                    );
                }
            }
        }

        let task_id = new_id("task");
        let workload = req
            .workload_type
            .clone()
            .unwrap_or_else(|| "native".into())
            .to_lowercase();
        let priority = parse_priority(req.priority.as_deref());
        let mut payload = req.payload.clone().unwrap_or_else(|| json!({}));

        // Reject a payload no worker could run *before* it is queued. The
        // executor checks the same thing, but by then the task has been
        // assigned, taken a lease and burned a worker attempt on an error the
        // submitter could have been told about immediately.
        // Route first: a kind of job nothing can run yet is refused here, with
        // the reason, rather than being run as something it is not.
        let route = crate::router::route_job(&workload, &payload);
        if !route.kind.has_runner() {
            anyhow::bail!(
                "the `{}` route is not built yet, so this job was not queued",
                route.kind.name()
            );
        }
        tracing::info!(task = %task_id, workload = %workload, route = %route.describe(), "job routed");
        validate_payload(&workload, &payload)?;

        // Files the task needs are copied into the store before the task can be
        // claimed, so a worker never sees a task whose inputs are still in
        // flight.
        self.stage_inputs(&task_id, &mut payload)?;

        // Defaults are deliberately small so any healthy node is eligible.
        let requirements = req.requirements.clone().unwrap_or(TaskRequirements {
            cpu_millis: 100,
            memory_bytes: 64 * 1024 * 1024,
            storage_bytes: 0,
            vram_bytes: 0,
            ..Default::default()
        });

        // Who sent this work? A device on the network owns the result. An
        // unknown id is not trusted as a label: it falls back to the
        // administrator, which is also the correct owner for local submissions
        // and for the inbox watcher.
        let (submitter_node_id, submitter_node_name) = {
            let nodes = self.nodes.read().unwrap();
            let named = req
                .submitted_by
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|id| {
                    nodes
                        .get(id)
                        .map(|n| (n.node_id.clone(), Some(n.display_name.clone())))
                });
            named.unwrap_or_else(|| {
                let name = nodes
                    .get(&self.local_node_id)
                    .map(|n| n.display_name.clone());
                (self.local_node_id.clone(), name)
            })
        };

        // An origin that declared `schedule: false` is still uploading its
        // inputs. The task exists but may not be placed or claimed until the
        // origin says the bytes are in, or a worker would run on half a tree.
        let place_now = req.schedule.unwrap_or(true);

        let entry = TaskEntry {
            task_id: task_id.clone(),
            name: req
                .name
                .clone()
                .unwrap_or_else(|| format!("{} task", workload)),
            workload_type: workload.clone(),
            state: "PENDING".into(),
            priority: priority as u8,
            progress: 0.0,
            created_at_ms: now,
            started_at_ms: None,
            completed_at_ms: None,
            assigned_node_id: None,
            assigned_node_name: None,
            submitter_node_id: submitter_node_id.clone(),
            submitter_node_name: submitter_node_name.clone(),
            estimated_ms: req.estimated_ms,
            plan_reason: None,
            mechanism: None,
            payload,
            result: None,
            error: None,
            attempts: 0,
            requirements,
            timeout_ms: req.timeout_ms.unwrap_or(120_000),
            // The result belongs to the resolved submitter. A device that is
            // not in the registry cannot claim ownership by naming itself.
            origin_node_id: submitter_node_id.clone(),
            admission: req.admission_decision.clone(),
            attempt_id: None,
            lease_id: None,
            fencing_token: 0,
            restore_state: "none".into(),
            // A held task advertises that its inputs are still arriving, which
            // is what keeps it out of `claim_next`.
            input_transfer_state: if place_now { "none".into() } else { "staging".into() },
            output_transfer_state: "none".into(),
            input_bytes: 0,
            output_bytes: 0,
            output_paths: req.output_paths.clone().unwrap_or_default(),
        };

        self.persist_task(&entry);
        self.tasks
            .write()
            .unwrap()
            .insert(task_id.clone(), entry.clone());
        self.refresh_cluster_counts();

        // An origin that declared `schedule: false` staged its inputs over
        // separate requests; placing the task now would let a worker claim it
        // with half the bytes in the store. It calls the schedule route when
        // the upload finishes.
        if place_now {
            self.try_schedule(&task_id);
        } else {
            tracing::debug!(task = %task_id, "task stored without placement; awaiting /schedule");
        }

        let tasks = self.tasks.read().unwrap();
        let t = tasks.get(&task_id).cloned().unwrap_or(entry);
        Ok(SubmitTaskResponse {
            task_id: t.task_id.clone(),
            state: t.state.clone(),
            assigned_node_id: t.assigned_node_id.clone(),
            assigned_node_name: t.assigned_node_name.clone(),
            plan_reason: t.plan_reason.clone(),
            submitted_by: t.submitter_node_id.clone(),
            submitted_by_name: t.submitter_node_name.clone(),
        })
    }

    /// Rewrite `payload.inputs` into artifacts that exist in the store.
    ///
    /// Two shapes are accepted, because two kinds of caller submit work:
    /// a path the coordinator can read (the inbox watcher and the desktop app
    /// run on the same machine as the files) and a name that a client already
    /// uploaded through the artifact route. A path wins when both match.
    ///
    /// The stored payload keeps only names, so what the worker downloads is
    /// exactly what the coordinator accepted.
    fn stage_inputs(&self, task_id: &str, payload: &mut Value) -> Result<()> {
        let Some(inputs) = payload.get("inputs").cloned() else {
            return Ok(());
        };
        let Some(list) = inputs.as_array() else {
            anyhow::bail!("payload.inputs must be an array of paths or artifact names");
        };
        let mut names = Vec::with_capacity(list.len());
        for item in list {
            // Three accepted shapes:
            //   "scene.blend"                                 a local path or an
            //                                                 already-staged name
            //   {"name": "scene.blend", "path": "D:/x.blend"} an explicit pair
            //   {"from_task": "task-…", "name": "model.joblib"}
            //                                                 reuse another
            //                                                 task's output
            if let Value::Object(obj) = item {
                if let Some(from) = obj.get("from_task").and_then(|v| v.as_str()) {
                    let name = obj
                        .get("name")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| anyhow::anyhow!("from_task needs a name"))?;
                    // Two shards of one batch both write `model.joblib`, so a
                    // merge task renames each one on the way in; without `as`
                    // the second copy would overwrite the first.
                    let dest = obj.get("as").and_then(|v| v.as_str()).unwrap_or(name);
                    let bytes = self.artifacts.read(from, "out", name).with_context(|| {
                        format!("task {from} has no output artifact {name}")
                    })?;
                    let info = self.artifacts.put(task_id, "in", dest, &bytes)?;
                    names.push(Value::String(info.name));
                    continue;
                }
            }

            let (name, source) = match item {
                Value::String(s) => (None, s.clone()),
                Value::Object(o) => (
                    o.get("name").and_then(|v| v.as_str()).map(str::to_string),
                    o.get("path")
                        .or_else(|| o.get("file"))
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string(),
                ),
                other => anyhow::bail!("payload.inputs entry is not a string or object: {other}"),
            };

            let source_path = PathBuf::from(&source);
            if !source.is_empty() && source_path.is_file() {
                let artifact = match &name {
                    Some(n) => n.clone(),
                    None => source_path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .ok_or_else(|| anyhow::anyhow!("cannot derive a name for {source}"))?,
                };
                let info = self.artifacts.stage_file(task_id, &artifact, &source_path)?;
                names.push(Value::String(info.name));
            } else if !source.is_empty() || name.is_some() {
                // Not readable here: treat it as an artifact the client already
                // uploaded. A missing one is caught when the task runs, and the
                // error names the file instead of silently running without it.
                names.push(Value::String(name.unwrap_or(source)));
            } else {
                anyhow::bail!("payload.inputs contains an empty entry");
            }
        }
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("inputs".into(), Value::Array(names));
        }
        Ok(())
    }

    /// Replace a task payload after submission (used to record staged names).
    pub fn set_task_payload(&self, task_id: &str, payload: Value) -> Result<()> {
        let mut tasks = self.tasks.write().unwrap();
        let task = tasks
            .get_mut(task_id)
            .ok_or_else(|| anyhow::anyhow!("task {task_id} not found"))?;
        if task.state != "PENDING" {
            anyhow::bail!("task {task_id} is already {}", task.state);
        }
        task.payload = payload;
        let snapshot = task.clone();
        drop(tasks);
        self.persist_task(&snapshot);
        Ok(())
    }

    /// Artifacts currently stored for a task.
    pub fn task_artifacts(&self, task_id: &str) -> Vec<crate::artifacts::ArtifactInfo> {
        self.artifacts.list(task_id)
    }

    /// Place a task that was submitted with `schedule: false`.
    ///
    /// Returns `Ok(None)` when the task is unknown, so the route can answer 404
    /// instead of reporting a placement that never happened. A task that is no
    /// longer pending is an error: placing it again would hand the same work to
    /// a second worker.
    pub fn schedule_task(&self, task_id: &str) -> Result<Option<TaskView>> {
        match self.get_task(task_id) {
            None => Ok(None),
            Some(task) if task.state != "PENDING" => {
                anyhow::bail!("task is {} and cannot be scheduled", task.state)
            }
            Some(_) => {
                // The origin's upload is finished, so the tree is complete.
                // Clear the staging marker before placement; otherwise both
                // `try_schedule` and `claim_next` would keep skipping it.
                self.update_task(task_id, |t| {
                    if t.input_transfer_state == "staging" {
                        t.input_transfer_state = "none".into();
                    }
                });
                // A failed attempt leaves the task pending; the answer says so
                // rather than inventing an assignment.
                self.try_schedule(task_id);
                Ok(self.get_task(task_id))
            }
        }
    }

    /// Attempt placement for exactly one pending task.
    /// Whether `node_id` runs on the same computer as this coordinator.
    fn node_is_on_this_host(&self, node_id: &str) -> bool {
        let nodes = self.nodes.read().unwrap();
        let Some(mine) = nodes.get(&self.local_node_id) else {
            return node_id == self.local_node_id;
        };
        nodes
            .get(node_id)
            .is_some_and(|n| n.hostname.eq_ignore_ascii_case(&mine.hostname))
    }

    pub fn try_schedule(&self, task_id: &str) -> bool {
        let task = match self.tasks.read().unwrap().get(task_id).cloned() {
            // A task whose origin is still staging its inputs must not be
            // placed: the worker would download a partial tree.
            Some(t) if t.state == "PENDING" && t.input_transfer_state != "staging" => t,
            _ => return false,
        };

        // Native tasks only: the browser worker is gone, so nothing is held
        // back for a page to claim.
        let candidates = self.candidates();
        let non_origin: Vec<_> = candidates
            .iter()
            .filter(|c| c.node_id.0 != task.origin_node_id)
            .cloned()
            .collect();
        // "Run on another laptop" waits for one rather than running here.
        let remote_only = task.payload["remote_only"] == true;
        let mut candidates = if remote_only
            || task
                .admission
                .as_ref()
                .is_some_and(|a| a.outcome == mesh_types::AdmissionOutcome::Offload)
                && !non_origin.is_empty()
        {
            non_origin
        } else {
            candidates
        };
        // A split is run by the device that has the model file. The layers
        // travel to the others; the file does not.
        if model_lives_here(&task.workload_type, &task.payload) {
            candidates.retain(|c| self.node_is_on_this_host(&c.node_id.0));
        }
        let route = crate::router::route_job(&task.workload_type, &task.payload);
        if let Some(node) = task.payload["node"].as_str() {
            candidates.retain(|c| c.node_id.0 == node);
        }
        let had_workers = !candidates.is_empty();
        candidates.retain(|c| crate::router::device_has_tool(&c.capabilities.runtimes, &route));
        if candidates.is_empty() {
            if let Some(t) = self.tasks.write().unwrap().get_mut(task_id) {
                t.plan_reason = Some(match route.needs_tool {
                    Some(tool) if had_workers => {
                        format!("no device in the room has `{tool}` installed")
                    }
                    _ => "waiting for an online worker".into(),
                });
            }
            return false;
        }

        let profile = TaskProfile {
            task_id: TaskId(task.task_id.clone()),
            cluster_id: ClusterId(self.cluster.read().unwrap().cluster_id.clone()),
            submitter_node_id: NodeId(self.local_node_id.clone()),
            workload_type: parse_workload(&task.workload_type),
            priority: priority_from_u8(task.priority),
            requirements: task.requirements.clone(),
            estimated_local_ms: task.estimated_ms,
            estimated_remote_ms: None,
            deadline_ms: None,
            max_retries: 2,
            idempotency_key: None,
            created_at_ms: task.created_at_ms,
        };
        let ctx = SchedulingContext {
            now_ms: now_ms(),
            governance_mode: GovernanceMode::MasterSlave,
            algorithm_version: format!("mesh-algorithms/{}", VERSION),
        };

        // Decide *how* the task should travel before deciding *where* it goes.
        // The scheduler picks a node; it cannot know that a game must be
        // streamed rather than replayed, or that a model too large for one card
        // must split by layer. Recording the mechanism on the task is what makes
        // the choice visible instead of implied.
        let mechanism = self.route_mechanism(&task, &candidates);
        // The router can answer "no device can hold this". Such a task is
        // not queued in the ordinary sense: it would sit until a capable
        // device joined. It is recorded with the router's own words rather
        // than being scheduled onto whoever polled first; calling it `local`
        // would be a quiet lie, because nothing here can claim it.
        let blocked = mechanism.blocked;
        let blocked_reason = mechanism.reason.clone();
        // The router names the mechanism, but the scheduler chooses the
        // node, and the two can disagree: the router may name a device the
        // scheduler declines to use. The recorded label must describe what
        // actually happened, so `local` and `remote_single` are re-derived
        // from the assigned node below. The mechanisms that are not about
        // *where* a task runs (distributed, layer_split, remote_session) are
        // kept as the router said.
        let router_mechanism = mechanism.mechanism.clone();
        {
            let mut tasks = self.tasks.write().unwrap();
            if let Some(t) = tasks.get_mut(task_id) {
                // A blocked task has no mechanism: nothing was chosen,
                // because nothing could run it. Recording `local` would
                // name a placement that does not exist.
                t.mechanism = if blocked {
                    None
                } else {
                    Some(mechanism.mechanism.clone())
                };
                if blocked {
                    t.plan_reason = Some(blocked_reason);
                }
            }
        }
        if blocked {
            return false;
        }

        match self.scheduler.schedule(&profile, &candidates, &ctx) {
            Ok(plan) => {
                let node_id = plan
                    .selected_node
                    .as_ref()
                    .map(|n| n.0.clone())
                    .unwrap_or_else(|| self.local_node_id.clone());
                let node_name = self
                    .nodes
                    .read()
                    .unwrap()
                    .get(&node_id)
                    .map(|n| n.display_name.clone())
                    .unwrap_or_else(|| node_id.clone());

                {
                    let mut tasks = self.tasks.write().unwrap();
                    if let Some(t) = tasks.get_mut(task_id) {
                        t.state = "ASSIGNED".into();
                        t.assigned_node_id = Some(node_id.clone());
                        t.assigned_node_name = Some(node_name.clone());
                        t.estimated_ms = Some(plan.estimated_completion_ms);
                        t.plan_reason = Some(plan.reason.clone());
                        t.mechanism = Some(match router_mechanism.as_str() {
                            // These describe *how* the work travels, and the
                            // scheduler does not express them; the router's
                            // word is the only one available.
                            m @ ("distributed" | "layer_split" | "remote_session") => {
                                m.to_string()
                            }
                            // Everything else is a whole-task placement, so
                            // the assigned node settles local vs remote.
                            _ if node_id == self.local_node_id => "local".to_string(),
                            _ => "remote_single".to_string(),
                        });
                        // An attempt is counted when a worker actually claims the
                        // task (`claim_next`), not when it is scheduled: counting
                        // both made a single successful run report two attempts.
                        let snapshot = t.clone();
                        drop(tasks);
                        self.persist_task(&snapshot);
                        self.record_decision(&snapshot, &plan.reason);
                    }
                }
                if let Some(n) = self.nodes.write().unwrap().get_mut(&node_id) {
                    n.queue_depth = n.queue_depth.saturating_add(1);
                }
                tracing::info!(
                    task = task_id,
                    node = %node_id,
                    estimate_ms = plan.estimated_completion_ms,
                    "task scheduled"
                );
                true
            }
            Err(e) => {
                let mut tasks = self.tasks.write().unwrap();
                if let Some(t) = tasks.get_mut(task_id) {
                    t.plan_reason = Some(e.to_string());
                    let snapshot = t.clone();
                    drop(tasks);
                    self.persist_task(&snapshot);
                }
                false
            }
        }
    }

    /// Decide how this task should travel, using the mechanism router.
    ///
    /// The router needs the task's *shape*, which the coordinator does not
    /// otherwise track: an `llm` task whose model fits one device is served
    /// there, a game is streamed, and a chunk plan is only honoured when the
    /// payload actually carries one. Classification is not re-run here — a
    /// directly submitted framework job was never classified, and inventing a
    /// verdict for it would be worse than treating it as one indivisible unit.
    fn route_mechanism(
        &self,
        task: &TaskEntry,
        candidates: &[NodeCandidate],
    ) -> mesh_algorithms::MechanismDecision {
        let vram_required_bytes = task.requirements.vram_bytes;
        let shape = mesh_algorithms::TaskShape {
            class: None,
            restartability: None,
            workload: task.workload_type.clone(),
            has_chunk_plan: task
                .payload
                .get("chunks")
                .and_then(Value::as_array)
                .is_some_and(|chunks| !chunks.is_empty()),
            vram_required_bytes,
            memory_required_bytes: task.requirements.memory_bytes,
            interactive: matches!(
                task.workload_type.as_str(),
                "remote_session" | "gaming" | "interactive_3d"
            ),
        };

        let view: Vec<(String, mesh_types::NodeCapabilities)> = candidates
            .iter()
            .map(|c| (c.node_id.0.clone(), c.capabilities.clone()))
            .collect();

        mesh_algorithms::route(&shape, &self.local_node_id, &view).unwrap_or_else(|_| {
            mesh_algorithms::MechanismDecision {
                mode: mesh_types::ExecutionMode::Local,
                mechanism: "local".into(),
                target_node: Some(self.local_node_id.clone()),
                reason: "no candidate device reported capabilities; running here".into(),
                blocked: false,
            }
        })
    }

    /// Hand back tasks that sit in `ASSIGNED` on a device which stopped polling.
    ///
    /// `claim_next` only accepts `PENDING` or a task assigned to the caller, so
    /// an assignment to a device that never polls again is a permanent dead end:
    /// no other worker can take it and the maintenance tick only re-examines
    /// `PENDING` work. This requeue closes that hole. The attempt/fencing fields
    /// are left alone so the old worker's late completion is still refused.
    pub fn requeue_stalled_assignments(&self) -> usize {
        let now = now_ms();
        let mut requeued = Vec::new();
        {
            let live: HashMap<String, bool> = self
                .nodes
                .read()
                .unwrap()
                .iter()
                .map(|(id, n)| (id.clone(), Self::node_is_live(n, now)))
                .collect();
            let mut tasks = self.tasks.write().unwrap();
            let ledger_epoch = self.ledger_epoch_at();
            for t in tasks.values_mut() {
                if t.state != "ASSIGNED" {
                    continue;
                }
                // A previous room's work is not requeued: it would come back
                // as a PENDING task and be claimed, invisible to every view.
                if t.created_at_ms < ledger_epoch {
                    continue;
                }
                let stale_by = t
                    .started_at_ms
                    .or(Some(t.created_at_ms))
                    .map(|since| now - since)
                    .unwrap_or(0);
                let node_gone = t
                    .assigned_node_id
                    .as_ref()
                    .map(|id| !live.get(id).copied().unwrap_or(false))
                    .unwrap_or(true);
                if node_gone && stale_by >= ASSIGNED_STALL_MS {
                    t.state = "PENDING".into();
                    t.assigned_node_id = None;
                    t.assigned_node_name = None;
                    t.plan_reason =
                        Some("previous worker stopped polling; task returned to the queue".into());
                    requeued.push(t.clone());
                }
            }
        }
        for t in &requeued {
            self.persist_task(t);
            tracing::warn!(
                task = %t.task_id,
                "assigned worker went away; task requeued"
            );
        }
        requeued.len()
    }

    /// End the running tasks of a device that has gone: `left`, or any that is
    /// removed or offline. Nobody else would ever report them, and the program
    /// they were moved from waits for the answer.
    pub fn fail_abandoned(&self, left: Option<&str>) -> usize {
        let present: HashSet<String> = self
            .nodes
            .read()
            .unwrap()
            .values()
            .filter(|n| n.status != "offline")
            .map(|n| n.node_id.clone())
            .chain([self.local_node_id.clone()])
            .collect();
        let abandoned: Vec<(String, String)> = self
            .tasks
            .read()
            .unwrap()
            .values()
            .filter(|t| t.state == "RUNNING")
            .filter_map(|t| Some((t.task_id.clone(), t.assigned_node_id.clone()?)))
            .filter(|(_, node)| left == Some(node.as_str()) || !present.contains(node))
            .collect();
        abandoned
            .into_iter()
            .filter(|(task_id, node_id)| {
                tracing::warn!(task = %task_id, node = %node_id, "the device running this task is gone");
                self.complete_task(CompleteTaskRequest {
                    node_id: node_id.clone(),
                    task_id: task_id.clone(),
                    success: false,
                    result: None,
                    error: Some(mesh_types::DEVICE_LEFT.into()),
                    duration_ms: None,
                    fencing_token: None,
                })
            })
            .count()
    }

    /// Try to place every pending task. Called periodically.
    pub fn schedule_pending(&self) -> usize {
        // Only the current room's ledger is placed. Tasks from a previous room
        // are kept for the foreign keys, but nobody can see or cancel them, so
        // scheduling them would start invisible work.
        let epoch = self.ledger_epoch_at();
        let pending: Vec<String> = self
            .tasks
            .read()
            .unwrap()
            .values()
            .filter(|t| t.state == "PENDING" && t.created_at_ms >= epoch)
            .map(|t| t.task_id.clone())
            .collect();
        pending.iter().filter(|id| self.try_schedule(id)).count()
    }

    /// A node is a live candidate only while it is online, recently seen, and
    /// still asking for work.
    ///
    /// The poll check is what keeps a device that is *registered but not
    /// polling* — because its donation gate is blocking it (on battery,
    /// throttled, paused) — out of the scheduler's candidate set. Without it the
    /// coordinator assigned work to such a device and, because `ASSIGNED` is
    /// terminal for the backlog, the task was never run by anyone.
    fn node_is_live(n: &NodeEntry, now: i64) -> bool {
        if n.status != "online" || now - n.last_seen_ms >= 30_000 {
            return false;
        }
        // Nodes registered by an older build have no poll timestamp yet. Treat
        // them as live until they have had a chance to poll once.
        n.last_poll_ms == 0 || now - n.last_poll_ms < POLL_LIVENESS_MS
    }

    fn candidates(&self) -> Vec<NodeCandidate> {
        let now = now_ms();
        let nodes = self.nodes.read().unwrap();
        nodes
            .values()
            // The coordinator host is this process: it cannot have "missed a
            // heartbeat", and judging it by one made placement depend on how
            // busy the machine was. Only a remote node has to prove liveness.
            .filter(|n| {
                n.role != "COORDINATOR"
                    && (n.node_id == self.local_node_id || Self::node_is_live(n, now))
            })
            .map(|n| {
                let c = &n.capabilities;
                // CPU headroom, floored so momentary load cannot make a capable
                // device permanently unusable.
                //
                // `utilization_percent` is a *sample*, and the coordinator keeps
                // whatever it last received. A single 100% reading — taken while
                // the mesh was starting, or during a compile — used to set free
                // CPU to zero, and eligibility is a hard filter, so a 16-core box
                // then refused even a 0.1-core task until the next heartbeat
                // happened to land in an idle moment. A busy machine still has
                // time to slice, so it always offers at least one core's worth.
                // Requirements larger than that still fail here, which is what
                // keeps genuinely oversized work off a saturated device.
                let capacity_millis = c.cpu.logical_cores.max(1) as u64 * 1000;
                let busy = (c.cpu.utilization_percent.clamp(0.0, 100.0) / 100.0) as f64;
                let free_millis = (capacity_millis as f64 * (1.0 - busy)) as u64;
                let cpu_millis = free_millis.max(capacity_millis.min(1_000));
                // A freshly registered node may not have reported available
                // memory yet. Fall back to installed capacity so the scheduler
                // does not reject it on a transient zero.
                let memory_bytes = if c.memory.available_bytes > 0 {
                    c.memory.available_bytes
                } else {
                    c.memory.total_bytes
                };
                let available = ResourceVector {
                    cpu_millis,
                    memory_bytes,
                    vram_bytes: c.gpus.iter().map(|g| g.available_vram_bytes).sum(),
                    storage_bytes: c.storage.available_bytes,
                };
                NodeCandidate {
                    node_id: NodeId(n.node_id.clone()),
                    capabilities: c.clone(),
                    available,
                    queue_depth: n.queue_depth,
                    rtt_ms: n.rtt_ms,
                    throughput_mbps: c.network.estimated_throughput_mbps,
                    trust_state: TrustState::Trusted,
                    status: mesh_types::NodeStatus::Online,
                }
            })
            .collect()
    }

    /// Atomically claim the highest-priority task for a worker.
    ///
    /// A task is claimable by `node_id` when it is already assigned to it, or
    /// when it is still `PENDING` and this node can execute that workload. A
    /// claim fences out every earlier attempt: the task gets a fresh attempt id,
    /// lease id and a fencing token that only ever grows.
    /// Devices the host has blocked: they can neither send work here nor open
    /// or control a shared app. Kept beside the database, effective at once.
    fn blocked_file() -> std::path::PathBuf {
        let home = std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(std::path::PathBuf::from)
            .unwrap_or_default();
        home.join(".mesh").join("blocked.json")
    }

    pub fn blocked(&self) -> Vec<String> {
        std::fs::read(Self::blocked_file())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn set_blocked(&self, node_id: &str, blocked: bool) -> std::io::Result<Vec<String>> {
        let mut list = self.blocked();
        list.retain(|n| n != node_id);
        if blocked {
            list.push(node_id.to_string());
        }
        let path = Self::blocked_file();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, serde_json::to_vec(&list)?)?;
        Ok(list)
    }

    pub fn claim_next(&self, node_id: &str) -> Option<TaskAssignment> {
        // A dissolved room has no work: whatever is left in the task map belongs
        // to a room the host deleted, and handing it to a device that is on its
        // way out would start work nobody will collect.
        if self.room_closed_for(node_id) || self.blocked().iter().any(|b| b == node_id) {
            return None;
        }
        // Asking for work *is* the liveness signal the scheduler uses, so it is
        // recorded before anything else — a poll that finds no task still proves
        // this device is ready to run one.
        let now = now_ms();
        if let Some(n) = self.nodes.write().unwrap().get_mut(node_id) {
            n.last_poll_ms = now;
            n.status = "online".into();
        }

        // Read the node registry before the task map: other paths lock nodes
        // first, so this order cannot deadlock.
        let (caps, node_name, other_online, rpc_devices) = {
            let nodes = self.nodes.read().unwrap();
            let other_online = nodes
                .values()
                .any(|n| n.node_id != node_id && n.status == "online");
            // Every online device that exports an RPC endpoint can hold layers,
            // including this one: a split is between machines, and the runner is
            // one of them.
            let rpc_devices: Vec<String> = nodes
                .values()
                .filter(|n| n.status == "online")
                .filter_map(|n| n.capabilities.rpc_endpoint.clone())
                .collect();
            match nodes.get(node_id) {
                Some(n) => (
                    n.capabilities.clone(),
                    n.display_name.clone(),
                    other_online,
                    rpc_devices,
                ),
                None => (
                    NodeCapabilities::default(),
                    node_id.to_string(),
                    other_online,
                    rpc_devices,
                ),
            }
        };
        let single_mode = self.network_mode.read().unwrap().as_str() == "SINGLE";
        let ledger_epoch = self.ledger_epoch_at();
        let on_this_host = self.node_is_on_this_host(node_id);

        let mut tasks = self.tasks.write().unwrap();
        let mut candidate = tasks
            .values()
            .filter(|t| {
                // Work from a previous room is hidden from every view, so it
                // must not run either. A task left pending when the room was
                // replaced belongs to a ledger the origin can no longer see or
                // cancel; running it would be invisible work.
                if t.created_at_ms < ledger_epoch {
                    return false;
                }
                // Work this device already owns is re-delivered before the
                // liveness check below is consulted, so a placement made while
                // the device was polling is still honoured afterwards.
                if t.state == "ASSIGNED" && t.assigned_node_id.as_deref() == Some(node_id) {
                    return true;
                }
                // Work the planner has not placed yet can be picked up directly,
                // but only by a node whose runtime can actually run it — and
                // only once the origin has finished staging its inputs.
                if t.state == "PENDING"
                    && (on_this_host || !model_lives_here(&t.workload_type, &t.payload))
                    && t.input_transfer_state != "staging"
                    // The declared footprint is honoured here too, not only
                    // in the planner. `claim_next` lets a device help itself
                    // to pending work, so without this check a coordinator on
                    // a GPU-less host would run a task that declared 20 GiB
                    // of VRAM simply because it asked for work first. The
                    // requirement is the user's statement of what the task
                    // needs; a device that cannot hold it must not claim it,
                    // whether or not a planner was involved.
                    && claim_fits(&caps, &t.requirements)
                    && crate::router::device_has_tool(
                        &caps.runtimes,
                        &crate::router::route_job(&t.workload_type, &t.payload),
                    )
                {
                    if t.admission
                        .as_ref()
                        .is_some_and(|a| a.outcome == mesh_types::AdmissionOutcome::Offload)
                        && t.origin_node_id == node_id
                    {
                        if other_online {
                            return false;
                        }
                    }
                    return !single_mode || self.is_admin_node(&t.origin_node_id);
                }
                false
            })
            .max_by(|a, b| {
                a.priority
                    .cmp(&b.priority)
                    .then_with(|| b.created_at_ms.cmp(&a.created_at_ms))
            })
            .map(|t| t.task_id.clone());

        // Defence in depth for SINGLE mode: the administrator's own work is the
        // only work this coordinator hands out, even if a foreign task was left
        // assigned to this device by an older build.
        if single_mode {
            if let Some(id) = candidate.clone() {
                if tasks
                    .get(&id)
                    .map(|t| !self.is_admin_node(&t.origin_node_id))
                    .unwrap_or(true)
                {
                    candidate = None;
                }
            }
        }
        let candidate = candidate?;

        let t = tasks.get_mut(&candidate)?;
        t.assigned_node_id = Some(node_id.to_string());
        t.assigned_node_name = Some(node_name);
        t.state = "RUNNING".into();
        t.started_at_ms = Some(now);
        t.progress = 0.01;
        t.attempts += 1;
        // Monotonic per task, persisted: a worker that lost its lease still
        // holds an older token than the one issued to its replacement.
        t.fencing_token = t.fencing_token.saturating_add(1);
        t.attempt_id = Some(new_id("attempt"));
        t.lease_id = Some(new_id("lease"));

        // A split task is told which devices will hold its layers. Without this
        // the runner has no way to reach the other machines, and the task would
        // fail with "no model server" instead of running as a split.
        if t.workload_type == "distributed_llm" && rpc_devices.len() >= 2 {
            if let Some(object) = t.payload.as_object_mut() {
                object.insert(
                    "rpc_endpoints".to_string(),
                    serde_json::json!(rpc_devices.clone()),
                );
            }
        }

        let snapshot = t.clone();
        let assignment = TaskAssignment {
            task_id: snapshot.task_id.clone(),
            name: snapshot.name.clone(),
            workload_type: snapshot.workload_type.clone(),
            payload: snapshot.payload.clone(),
            timeout_ms: snapshot.timeout_ms,
            priority: snapshot.priority,
            fencing_token: snapshot.fencing_token,
            attempt_id: snapshot.attempt_id.clone().unwrap_or_default(),
            lease_id: snapshot.lease_id.clone().unwrap_or_default(),
            origin_node_id: snapshot.origin_node_id.clone(),
        };
        drop(tasks);
        self.persist_task(&snapshot);
        self.issue_lease(&snapshot, node_id, now);
        Some(assignment)
    }

    /// Record the lease and attempt rows for a claim.
    ///
    /// Best-effort: the fencing token on the task is what actually refuses a
    /// stale completion, so a failed audit row must not abort the claim. It is
    /// logged instead.
    fn issue_lease(&self, t: &TaskEntry, node_id: &str, now: i64) {
        let (Some(lease_id), Some(attempt_id)) = (t.lease_id.as_ref(), t.attempt_id.as_ref()) else {
            return;
        };
        let store = self.store.lock().unwrap();
        // `worker_leases` has a foreign key on `chunk_id`, and a task with no
        // chunks is its own single chunk. The partial unique index on an active
        // chunk then enforces "one live lease per task".
        let chunk_id = format!("{}-chunk-0", t.task_id);
        if let Err(err) = store.execute(
            "INSERT OR IGNORE INTO task_chunks (chunk_id, task_id, chunk_index, state, \
             input_bytes, output_bytes, progress, attempt_number, created_at_ms, updated_at_ms) \
             VALUES (?1, ?2, 0, 'pending', ?3, ?4, 0, ?5, ?6, ?6)",
            &[
                &chunk_id,
                &t.task_id,
                &(t.input_bytes as i64),
                &(t.output_bytes as i64),
                &(t.attempts as i64),
                &now,
            ],
        ) {
            tracing::warn!(task = %t.task_id, error = %err, "could not record task chunk");
        }
        if let Err(err) = store.execute(
            "INSERT INTO worker_leases (lease_id, task_id, chunk_id, worker_node_id, \
             fencing_token, state, issued_at_ms, expires_at_ms) \
             VALUES (?1, ?2, ?3, ?4, ?5, 'active', ?6, ?7)",
            &[
                lease_id,
                &t.task_id,
                &chunk_id,
                &node_id,
                &(t.fencing_token as i64),
                &now,
                &(now + LEASE_DURATION_MS),
            ],
        ) {
            tracing::warn!(task = %t.task_id, lease = %lease_id, error = %err, "could not record lease");
        }
        if let Err(err) = store.execute(
            "INSERT INTO task_attempts (attempt_id, task_id, worker_node_id, attempt_number, \
             fencing_token, state, started_at_ms) VALUES (?1, ?2, ?3, ?4, ?5, 'running', ?6)",
            &[
                attempt_id,
                &t.task_id,
                &node_id,
                &(t.attempts as i64),
                &(t.fencing_token as i64),
                &now,
            ],
        ) {
            tracing::warn!(task = %t.task_id, attempt = %attempt_id, error = %err, "could not record attempt");
        }
    }

    /// Close the lease and attempt row left by a finished or rejected claim.
    fn close_attempt(
        &self,
        task_id: &str,
        lease_id: Option<&str>,
        attempt_id: Option<&str>,
        final_state: &str,
        now: i64,
    ) {
        let store = self.store.lock().unwrap();
        if let Err(err) = store.execute(
            "UPDATE worker_leases SET state = 'released', released_at_ms = ?1 \
             WHERE task_id = ?2 AND (?3 IS NULL OR lease_id = ?3) \
             AND state IN ('issued', 'active', 'renewed')",
            &[&now, &task_id, &lease_id],
        ) {
            tracing::warn!(task = %task_id, error = %err, "could not release lease");
        }
        if let Err(err) = store.execute(
            "UPDATE task_attempts SET state = ?1, ended_at_ms = ?2 \
             WHERE task_id = ?3 AND (?4 IS NULL OR attempt_id = ?4) AND ended_at_ms IS NULL",
            &[&final_state, &now, &task_id, &attempt_id],
        ) {
            tracing::warn!(task = %task_id, error = %err, "could not close attempt");
        }
    }

    pub fn complete_task(&self, req: CompleteTaskRequest) -> bool {
        let now = now_ms();
        let mut tasks = self.tasks.write().unwrap();
        let Some(t) = tasks.get_mut(&req.task_id) else {
            return false;
        };
        if t.is_terminal() {
            tracing::warn!(
                task = %req.task_id,
                state = %t.state,
                "ignoring completion of a task that already finished"
            );
            return false;
        }
        // Only the device the coordinator handed the task to may finish it.
        if t.assigned_node_id.as_deref() != Some(req.node_id.as_str()) {
            tracing::warn!(
                task = %req.task_id,
                node = %req.node_id,
                assigned = ?t.assigned_node_id,
                "ignoring completion from a node that does not own the task"
            );
            return false;
        }
        // A stale token means this worker is a previous attempt: the task was
        // re-issued and its result must not overwrite the current one.
        if let Some(token) = req.fencing_token {
            if token < t.fencing_token {
                tracing::warn!(
                    task = %req.task_id,
                    node = %req.node_id,
                    token,
                    current = t.fencing_token,
                    "refusing a completion carrying a stale fencing token"
                );
                return false;
            }
        }
        t.state = if req.success { "COMPLETED" } else { "FAILED" }.into();
        t.progress = 1.0;
        t.completed_at_ms = Some(now);
        if let Some(d) = req.duration_ms {
            t.result = Some(json!({
                "duration_ms": d,
                "output": req.result,
            }));
        } else {
            t.result = req.result.clone();
        }
        t.error = req.error.clone();
        let node_id = t.assigned_node_id.clone();
        let lease_id = t.lease_id.clone();
        let attempt_id = t.attempt_id.clone();
        let snapshot = t.clone();
        drop(tasks);
        self.persist_task(&snapshot);
        self.close_attempt(
            &snapshot.task_id,
            lease_id.as_deref(),
            attempt_id.as_deref(),
            if req.success { "completed" } else { "failed" },
            now,
        );
        if let Some(nid) = node_id {
            if let Some(n) = self.nodes.write().unwrap().get_mut(&nid) {
                n.queue_depth = n.queue_depth.saturating_sub(1);
            }
        }
        tracing::info!(task = %req.task_id, success = req.success, "task finished");
        true
    }

    /// Give a claimed task back to the queue.
    ///
    /// Only the node the task is currently assigned to may reject it, so a
    /// third party can neither steal nor fail work. The reason is kept in the
    /// task's plan reason so the origin sees why its work came back.
    pub fn reject_assignment(&self, node_id: &str, task_id: &str, reason: &str) -> bool {
        let now = now_ms();
        let mut tasks = self.tasks.write().unwrap();
        let Some(t) = tasks.get_mut(task_id) else {
            return false;
        };
        if t.is_terminal() {
            tracing::warn!(task = %task_id, state = %t.state, "ignoring rejection of a finished task");
            return false;
        }
        if t.assigned_node_id.as_deref() != Some(node_id) {
            tracing::warn!(
                task = %task_id,
                node = %node_id,
                assigned = ?t.assigned_node_id,
                "ignoring rejection from a node that does not own the task"
            );
            return false;
        }
        let lease_id = t.lease_id.clone();
        let attempt_id = t.attempt_id.clone();
        t.state = "PENDING".into();
        t.assigned_node_id = None;
        t.assigned_node_name = None;
        t.progress = 0.0;
        t.plan_reason = Some(format!("worker rejected: {reason}"));
        let snapshot = t.clone();
        drop(tasks);
        self.persist_task(&snapshot);
        self.close_attempt(
            &snapshot.task_id,
            lease_id.as_deref(),
            attempt_id.as_deref(),
            "rejected",
            now,
        );
        if let Some(n) = self.nodes.write().unwrap().get_mut(node_id) {
            n.queue_depth = n.queue_depth.saturating_sub(1);
        }
        tracing::info!(task = %task_id, node = %node_id, reason, "worker rejected task");
        true
    }

    /// Record how restoring this task's output on the origin went.
    pub fn set_restore_state(&self, task_id: &str, state: &str) -> bool {
        let state = state.to_string();
        self.update_task(task_id, |t| t.restore_state = state)
    }

    /// Record the files the origin expects back from this task.
    pub fn set_output_paths(&self, task_id: &str, paths: Vec<String>) -> bool {
        self.update_task(task_id, |t| t.output_paths = paths)
    }

    /// Account for bytes that crossed the network for a task.
    ///
    /// `direction` is `in`/`input` for files staged in and `out`/`output` for
    /// files collected back. Anything else is ignored. Byte counters accumulate
    /// across attempts; the matching transfer state becomes `complete` once
    /// bytes have moved, which is what the origin's dashboard reads.
    pub fn record_transfer(&self, task_id: &str, direction: &str, bytes: u64) {
        let direction = direction.trim().to_ascii_lowercase();
        let updated = self.update_task(task_id, |t| match direction.as_str() {
            "in" | "input" | "download" => {
                t.input_bytes = t.input_bytes.saturating_add(bytes);
                t.input_transfer_state = "complete".into();
            }
            "out" | "output" | "upload" => {
                t.output_bytes = t.output_bytes.saturating_add(bytes);
                t.output_transfer_state = "complete".into();
            }
            _ => {}
        });
        if !updated {
            tracing::warn!(task = %task_id, direction, "transfer recorded for an unknown task");
        }
    }

    /// Mutate one task and persist the result.
    fn update_task(&self, task_id: &str, f: impl FnOnce(&mut TaskEntry)) -> bool {
        let mut tasks = self.tasks.write().unwrap();
        let Some(t) = tasks.get_mut(task_id) else {
            return false;
        };
        f(t);
        let snapshot = t.clone();
        drop(tasks);
        self.persist_task(&snapshot);
        true
    }

    pub fn update_progress(&self, task_id: &str, progress: f32) {
        let mut tasks = self.tasks.write().unwrap();
        if let Some(t) = tasks.get_mut(task_id) {
            t.progress = progress.clamp(0.0, 1.0);
        }
    }

    pub fn cancel_task(&self, task_id: &str) -> bool {
        let mut tasks = self.tasks.write().unwrap();
        let Some(t) = tasks.get_mut(task_id) else {
            return false;
        };
        if t.is_terminal() {
            return false;
        }
        t.state = "CANCELLED".into();
        t.completed_at_ms = Some(now_ms());
        let node_id = t.assigned_node_id.clone();
        let snapshot = t.clone();
        drop(tasks);
        self.persist_task(&snapshot);
        if let Some(nid) = node_id {
            if let Some(n) = self.nodes.write().unwrap().get_mut(&nid) {
                n.queue_depth = n.queue_depth.saturating_sub(1);
            }
        }
        true
    }

    pub fn list_tasks(&self) -> Vec<TaskView> {
        self.list_tasks_scoped(None)
    }

    /// Tasks visible to one caller.
    ///
    /// `node_id` is the device asking; `None` means the host itself. A device
    /// only sees tasks created at or after the moment it joined the room, and
    /// nobody sees anything from before the room's ledger epoch.
    pub fn list_tasks_scoped(&self, node_id: Option<&str>) -> Vec<TaskView> {
        let since = self.visible_since(node_id);
        let mut v: Vec<TaskView> = self
            .tasks
            .read()
            .unwrap()
            .values()
            .filter(|t| t.created_at_ms >= since)
            .map(|t| t.view())
            .collect();
        v.sort_by(|a, b| b.created_at_ms.cmp(&a.created_at_ms));
        v
    }

    pub fn get_task(&self, task_id: &str) -> Option<TaskView> {
        self.tasks.read().unwrap().get(task_id).map(|t| t.view())
    }

    /// Whether this caller may read this task at all.
    ///
    /// The list hides tasks from before a device joined and from before the
    /// room existed, but an id is easy to keep. Without this check a device
    /// that saw an id in an earlier session could still read the task, its
    /// payload, its result and its artifacts by asking for it directly.
    pub fn task_visible_to(&self, task_id: &str, node_id: Option<&str>) -> bool {
        let tasks = self.tasks.read().unwrap();
        match tasks.get(task_id) {
            Some(t) => t.created_at_ms >= self.visible_since(node_id),
            None => false,
        }
    }

    pub fn metrics(&self) -> MetricsView {
        self.metrics_scoped(None)
    }

    /// Counters as one device may see them. The task counters follow the same
    /// watermark as the list: a late joiner's sidebar must not claim work the
    /// device itself cannot see.
    pub fn metrics_scoped(&self, node_id: Option<&str>) -> MetricsView {
        let nodes = self.nodes.read().unwrap();
        let since = self.visible_since(node_id);
        let all_tasks = self.tasks.read().unwrap();
        let tasks: Vec<&TaskEntry> = all_tasks
            .values()
            .filter(|t| t.created_at_ms >= since)
            .collect();
        let online: Vec<&NodeEntry> = nodes.values().filter(|n| n.status == "online").collect();
        let avg_cpu = if online.is_empty() {
            0.0
        } else {
            online
                .iter()
                .map(|n| n.capabilities.cpu.utilization_percent)
                .sum::<f32>()
                / online.len() as f32
        };
        MetricsView {
            uptime_ms: now_ms() - self.started_at_ms,
            nodes_total: nodes.len(),
            nodes_online: online.len(),
            tasks_total: tasks.len(),
            tasks_pending: tasks.iter().filter(|t| t.state == "PENDING").count(),
            tasks_running: tasks
                .iter()
                .filter(|t| t.state == "RUNNING" || t.state == "ASSIGNED")
                .count(),
            tasks_completed: tasks.iter().filter(|t| t.state == "COMPLETED").count(),
            tasks_failed: tasks.iter().filter(|t| t.state == "FAILED").count(),
            avg_cpu_utilization: avg_cpu,
            total_memory_bytes: nodes.values().map(|n| n.capabilities.memory.total_bytes).sum(),
            available_memory_bytes: nodes
                .values()
                .map(|n| n.capabilities.memory.available_bytes)
                .sum(),
            total_vram_bytes: nodes
                .values()
                .flat_map(|n| n.capabilities.gpus.iter())
                .map(|g| g.total_vram_bytes)
                .sum(),
        }
    }

    // -- pairing ------------------------------------------------------------

    pub fn create_pairing_code(&self) -> PairingCodeView {
        let mut mgr = self.pairing.lock().unwrap();
        let code = mgr.create_pairing_code();
        let view = PairingCodeView {
            expires_at_ms: code.expiry.timestamp_millis(),
            attempts_remaining: code.max_attempts.saturating_sub(code.attempts),
            code: code.code.clone(),
        };
        *self.last_pairing_code.lock().unwrap() = Some(view.clone());
        view
    }

    pub fn verify_pairing_code(&self, code: &str) -> Result<bool, String> {
        let mut mgr = self.pairing.lock().unwrap();
        mgr.verify_code_reusable(code)
            .map(|_| true)
            .map_err(|e| e.to_string())
    }

    // -- network onboarding -------------------------------------------------

    /// Create (or rename) the network this host owns and issue a fresh join code.
    pub fn create_network(&self, req: CreateNetworkRequest) -> Result<NetworkSession> {
        let room_name = req.room_name.trim();
        if room_name.is_empty() {
            anyhow::bail!("network name cannot be empty");
        }
        if room_name.chars().count() > 64 {
            anyhow::bail!("network name must be at most 64 characters");
        }

        let now = now_ms();
        let mode = normalize_network_mode(req.network_mode.as_deref());
        let cluster_id = {
            let mut c = self.cluster.write().unwrap();
            c.room_name = room_name.to_string();
            c.status = "running".into();
            c.network_mode = mode.clone();
            c.cluster_id.clone()
        };
        *self.network_mode.write().unwrap() = mode.clone();
        // A freshly created room starts its task ledger at zero.
        self.begin_ledger_epoch(now);

        if let Some(admin_id) = req
            .admin_node_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.register_admin_node(admin_id);
            let _ = self.store.lock().unwrap().execute(
                "INSERT INTO schema_metadata (key, value) VALUES ('admin_agent_node_id', ?1) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                &[&admin_id],
            );
        }

        // The creator is the administrator: their node owns the network.
        if let Some(name) = req
            .admin_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let updated = {
                let mut nodes = self.nodes.write().unwrap();
                nodes.get_mut(&self.local_node_id).map(|n| {
                    n.display_name = name.to_string();
                    n.role = "COORDINATOR".into();
                    n.clone()
                })
            };
            if let Some(entry) = updated {
                persist_node(&self.store.lock().unwrap(), &cluster_id, &entry)?;
            }
        }

        {
            let store = self.store.lock().unwrap();
            store.execute(
                "UPDATE clusters SET room_name = ?1, updated_at_ms = ?2 WHERE cluster_id = ?3",
                &[&room_name, &now, &cluster_id],
            )?;
            store.execute(
                "INSERT INTO schema_metadata (key, value) VALUES ('room_name', ?1) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                &[&room_name],
            )?;
            store.execute(
                "INSERT INTO schema_metadata (key, value) VALUES ('network_mode', ?1) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                &[&mode],
            )?;
        }

        // A new room is a new network: forget that an older one was dissolved,
        // or joined devices would read `closed` and leave immediately.
        self.dissolved_at_ms.store(0, std::sync::atomic::Ordering::Relaxed);
        let _ = self.store.lock().unwrap().execute(
            "INSERT INTO schema_metadata (key, value) VALUES ('dissolved_at_ms', '0') \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            &[],
        );

        let code = self.create_pairing_code();
        tracing::info!(room = %room_name, cluster = %cluster_id, "network created");

        Ok(NetworkSession {
            cluster: self.cluster_view(),
            role: "ADMIN".into(),
            local_node_id: self.local_node_id.clone(),
            is_admin: true,
            network_mode: mode,
            pairing_code: Some(code),
        })
    }

    /// Validate a join code and admit the caller as a worker in this network.
    pub fn join_network(&self, req: JoinNetworkRequest) -> Result<JoinNetworkResponse> {
        let code = req.code.trim();
        if code.chars().count() != 6 || !code.chars().all(|c| c.is_ascii_digit()) {
            anyhow::bail!("the join code must be exactly 6 digits");
        }
        let device_name = req.display_name.trim();
        if device_name.is_empty() {
            anyhow::bail!("device name cannot be empty");
        }

        match self.verify_pairing_code(code) {
            Ok(true) => {}
            Ok(false) => anyhow::bail!("invalid join code"),
            Err(e) if e.contains("invalid") => anyhow::bail!("invalid join code"),
            Err(e) => anyhow::bail!("join code rejected: {e}"),
        }

        let resp = self.register_node(RegisterNodeRequest {
            session: None,
            node_id: req.node_id.filter(|s| !s.trim().is_empty()),
            display_name: device_name.to_string(),
            role: Some("WORKER".into()),
            capabilities: req.capabilities,
            public_key: None,
        })?;

        tracing::info!(node = %resp.node_id, name = %device_name, "node joined network");
        Ok(JoinNetworkResponse {
            accepted: true,
            cluster: self.cluster_view(),
            node_id: resp.node_id,
            role: "MEMBER".into(),
            lease_duration_ms: resp.lease_duration_ms,
        })
    }

    /// Current network membership for this host (or a specific caller node).
    pub fn network_session(&self) -> NetworkSession {
        self.network_session_for(None)
    }

    /// Resolve network session while checking whether `caller_node_id` is the
    /// administrator host or a joined remote worker.
    pub fn network_session_for(&self, caller_node_id: Option<&str>) -> NetworkSession {
        let cluster = self.cluster_view();
        let owner_is_local = cluster.coordinator_node_id == self.local_node_id;
        let caller_is_owner = match caller_node_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(caller) => self.is_admin_node(caller) || caller == cluster.coordinator_node_id,
            None => owner_is_local,
        };
        let is_admin = owner_is_local && caller_is_owner;
        let pairing_code = if is_admin {
            let existing = self.last_pairing_code.lock().unwrap().clone();
            match existing {
                Some(c) if c.expires_at_ms > now_ms() => Some(c),
                Some(_) => Some(self.create_pairing_code()),
                None => None,
            }
        } else {
            None
        };
        let network_mode = self.network_mode.read().unwrap().clone();
        NetworkSession {
            role: if is_admin { "ADMIN".into() } else { "MEMBER".into() },
            cluster,
            local_node_id: caller_node_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| self.local_node_id.clone()),
            is_admin,
            network_mode,
            pairing_code,
        }
    }

    /// Reset network configuration: disconnects remote nodes and returns to local standalone mode.
    pub fn reset_network(&self) -> Result<NetworkSession> {
        // Back to standalone, but keep the room's mode at the default: a room
        // reset is not a request to forbid workers from submitting their own
        // work, and leaving SINGLE behind here would silently do that.
        let default_mode = default_network_mode();
        let default_room = "Mesh Room".to_string();
        let cluster_id = {
            let mut c = self.cluster.write().unwrap();
            c.room_name = default_room.clone();
            c.status = "standalone".into();
            c.network_mode = default_mode.clone();
            c.cluster_id.clone()
        };
        *self.network_mode.write().unwrap() = default_mode.clone();
        {
            let mut nodes = self.nodes.write().unwrap();
            nodes.retain(|id, _| id == &self.local_node_id);
        }
        *self.last_pairing_code.lock().unwrap() = None;
        // Record the dissolve so a device that is still polling this coordinator
        // sees `closed` and leaves. Without it a worker would keep heartbeating
        // into a room whose host had already walked away.
        let dissolved = now_ms();
        self.dissolved_at_ms.store(dissolved, std::sync::atomic::Ordering::Relaxed);
        {
            let store = self.store.lock().unwrap();
            if let Err(e) = store.execute(
                "INSERT INTO schema_metadata (key, value) VALUES ('network_mode', ?1) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                &[&default_mode],
            ) {
                tracing::warn!(error = %e, "could not persist network mode after reset");
            }
            // The room's name must not outlive the room, or the next launch
            // resumes the network that was just closed.
            let _ = store.execute(
                "INSERT INTO schema_metadata (key, value) VALUES ('room_name', ?1) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                &[&default_room],
            );
            let _ = store.execute(
                "UPDATE clusters SET room_name = ?1 WHERE cluster_id = ?2",
                &[&default_room, &cluster_id],
            );
            if let Err(e) = store.execute(
                "INSERT INTO schema_metadata (key, value) VALUES ('dissolved_at_ms', ?1) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                &[&dissolved.to_string()],
            ) {
                tracing::warn!(error = %e, "could not persist dissolved marker");
            }
        }
        tracing::info!(cluster = %cluster_id, "network reset to standalone");
        // The next room starts with an empty ledger as well.
        self.begin_ledger_epoch(dissolved);
        Ok(self.network_session())
    }

    // -- persistence --------------------------------------------------------

    fn persist_task(&self, t: &TaskEntry) {
        let store = self.store.lock().unwrap();
        let cluster_id = self.cluster.read().unwrap().cluster_id.clone();
        let req_json = serde_json::to_string(&t.requirements).unwrap_or_else(|_| "{}".into());
        let input_json = t.payload.to_string();
        let result_json = t
            .result
            .as_ref()
            .map(|v| v.to_string())
            .unwrap_or_else(|| "{}".into());
        let now = now_ms();
        let admission_json = t
            .admission
            .as_ref()
            .map(|a| serde_json::to_string(a).unwrap_or_else(|_| "null".into()));
        let admission_reason = t.admission.as_ref().map(|a| a.reason.clone());
        let output_paths_json = serde_json::to_string(&t.output_paths).unwrap_or_else(|_| "[]".into());
        let _ = store.execute(
            "INSERT INTO tasks (task_id, cluster_id, submitter_node_id, workload_type, \
             execution_mode, runtime_id, state, priority, requirements_json, input_manifest_json, \
             output_manifest_json, progress, offload_reason, estimated_remote_ms, actual_duration_ms, \
             max_retries, created_at_ms, started_at_ms, completed_at_ms, updated_at_ms, \
             name, assigned_node_id, assigned_node_name, attempts, \
             origin_node_id, admission_decision_json, admission_reason, attempt_id, lease_id, \
             fencing_token, restore_state, input_transfer_state, output_transfer_state, \
             input_bytes, output_bytes, output_paths_json) \
             VALUES (?1, ?2, ?3, ?4, 'REMOTE_SINGLE', ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, \
             2, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, ?31, \
             ?32, ?33, ?34) \
             ON CONFLICT(task_id) DO UPDATE SET state = excluded.state, \
             progress = excluded.progress, offload_reason = excluded.offload_reason, \
             output_manifest_json = excluded.output_manifest_json, \
             estimated_remote_ms = excluded.estimated_remote_ms, \
             actual_duration_ms = excluded.actual_duration_ms, \
             started_at_ms = excluded.started_at_ms, \
             completed_at_ms = excluded.completed_at_ms, updated_at_ms = excluded.updated_at_ms, \
             name = excluded.name, assigned_node_id = excluded.assigned_node_id, \
             assigned_node_name = excluded.assigned_node_name, attempts = excluded.attempts, \
             origin_node_id = excluded.origin_node_id, \
             admission_decision_json = excluded.admission_decision_json, \
             admission_reason = excluded.admission_reason, \
             attempt_id = excluded.attempt_id, lease_id = excluded.lease_id, \
             fencing_token = excluded.fencing_token, \
             restore_state = excluded.restore_state, \
             input_transfer_state = excluded.input_transfer_state, \
             output_transfer_state = excluded.output_transfer_state, \
             input_bytes = excluded.input_bytes, output_bytes = excluded.output_bytes, \
             output_paths_json = excluded.output_paths_json",
            &[
                &t.task_id,
                &cluster_id,
                &t.submitter_node_id,
                &t.workload_type,
                &t.workload_type,
                &t.state,
                &(t.priority as i64),
                &req_json,
                &input_json,
                &result_json,
                &(t.progress as f64),
                &t.plan_reason,
                &t.estimated_ms.map(|v| v as i64),
                &t.result
                    .as_ref()
                    .and_then(|v| v.get("duration_ms"))
                    .and_then(|v| v.as_i64()),
                &t.created_at_ms,
                &t.started_at_ms,
                &t.completed_at_ms,
                &now,
                &t.name,
                &t.assigned_node_id,
                &t.assigned_node_name,
                &(t.attempts as i64),
                &t.origin_node_id,
                &admission_json,
                &admission_reason,
                &t.attempt_id,
                &t.lease_id,
                &(t.fencing_token as i64),
                &t.restore_state,
                &t.input_transfer_state,
                &t.output_transfer_state,
                &(t.input_bytes as i64),
                &(t.output_bytes as i64),
                &output_paths_json,
            ],
        );
    }

    fn record_decision(&self, t: &TaskEntry, reason: &str) {
        let store = self.store.lock().unwrap();
        let cluster_id = self.cluster.read().unwrap().cluster_id.clone();
        let decision_id = new_id("decision");
        let scores = json!({
            "selected": t.assigned_node_id,
        })
        .to_string();
        let _ = store.execute(
            "INSERT INTO scheduling_decisions (decision_id, task_id, cluster_id, algorithm, \
             algorithm_version, strategy, selected_node_id, candidate_scores_json, reason, \
             estimated_completion_ms, confidence, created_at_ms) \
             VALUES (?1, ?2, ?3, 'priority_aging+completion', ?4, 'REMOTE_SINGLE', ?5, ?6, ?7, ?8, 0.5, ?9)",
            &[
                &decision_id,
                &t.task_id,
                &cluster_id,
                &VERSION,
                &t.assigned_node_id,
                &scores,
                &reason,
                &t.estimated_ms.map(|v| v as i64),
                &now_ms(),
            ],
        );
    }

    fn load_tasks_from_db(&self) -> Result<()> {
        let store = self.store.lock().unwrap();
        let mut stmt = store
            .connection()
            .prepare(
                "SELECT t.task_id, t.workload_type, t.state, t.priority, t.progress, \
                 t.requirements_json, t.input_manifest_json, t.output_manifest_json, \
                 t.offload_reason, t.estimated_remote_ms, t.created_at_ms, t.started_at_ms, \
                 t.completed_at_ms, t.name, t.assigned_node_id, t.assigned_node_name, \
                 t.attempts, t.submitter_node_id, n.display_name, \
                 t.origin_node_id, t.admission_decision_json, t.attempt_id, t.lease_id, \
                 t.fencing_token, t.restore_state, t.input_transfer_state, \
                 t.output_transfer_state, t.input_bytes, t.output_bytes, t.output_paths_json \
                 FROM tasks t LEFT JOIN nodes n ON n.node_id = t.submitter_node_id \
                 ORDER BY t.created_at_ms ASC",
            )
            .context("preparing task load")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, f64>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, Option<String>>(8)?,
                row.get::<_, Option<i64>>(9)?,
                row.get::<_, i64>(10)?,
                row.get::<_, Option<i64>>(11)?,
                row.get::<_, Option<i64>>(12)?,
                row.get::<_, Option<String>>(13)?,
                row.get::<_, Option<String>>(14)?,
                row.get::<_, Option<String>>(15)?,
                row.get::<_, i64>(16)?,
                row.get::<_, Option<String>>(17)?,
                row.get::<_, Option<String>>(18)?,
                row.get::<_, Option<String>>(19)?,
                row.get::<_, Option<String>>(20)?,
                row.get::<_, Option<String>>(21)?,
                row.get::<_, Option<String>>(22)?,
                row.get::<_, i64>(23)?,
                row.get::<_, String>(24)?,
                row.get::<_, String>(25)?,
                row.get::<_, String>(26)?,
                row.get::<_, i64>(27)?,
                row.get::<_, i64>(28)?,
                row.get::<_, String>(29)?,
            ))
        })?;

        let mut tasks = self.tasks.write().unwrap();
        for row in rows {
            let (
                task_id,
                workload_type,
                state,
                priority,
                progress,
                requirements_json,
                input_json,
                output_json,
                reason,
                estimated_ms,
                created_at_ms,
                started_at_ms,
                completed_at_ms,
                name,
                assigned_node_id,
                assigned_node_name,
                attempts,
                submitter_node_id,
                submitter_node_name,
                origin_node_id,
                admission_json,
                attempt_id,
                lease_id,
                fencing_token,
                restore_state,
                input_transfer_state,
                output_transfer_state,
                input_bytes,
                output_bytes,
                output_paths_json,
            ) = row?;

            // Interrupted work from a previous run is requeued, not silently
            // lost. Its assignment is stale, so it must not keep claiming a
            // device that never finished it.
            let requeued = state == "RUNNING" || state == "ASSIGNED";
            let state = if requeued {
                "PENDING".to_string()
            } else {
                state
            };
            let (assigned_node_id, assigned_node_name) = if requeued {
                (None, None)
            } else {
                (assigned_node_id, assigned_node_name)
            };

            // Rows written before a column existed report the column default
            // (or NULL), so every new field has an explicit fallback.
            let submitter_node_id =
                submitter_node_id.unwrap_or_else(|| self.local_node_id.clone());

            tasks.insert(
                task_id.clone(),
                TaskEntry {
                    task_id,
                    name: name
                        .filter(|n| !n.trim().is_empty())
                        .unwrap_or_else(|| format!("{} task", workload_type)),
                    workload_type,
                    state,
                    priority: priority.clamp(0, 5) as u8,
                    progress: progress as f32,
                    created_at_ms,
                    started_at_ms,
                    completed_at_ms,
                    assigned_node_id,
                    assigned_node_name,
                    origin_node_id: origin_node_id
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| submitter_node_id.clone()),
                    submitter_node_id,
                    submitter_node_name,
                    estimated_ms: estimated_ms.map(|v| v as u64),
                    plan_reason: reason,
                    // Not persisted as a column; it is re-derived on the next
                    // schedule, so a reloaded task never claims a stale mechanism.
                    mechanism: None,
                    payload: serde_json::from_str(&input_json).unwrap_or_else(|_| json!({})),
                    result: serde_json::from_str(&output_json).ok(),
                    error: None,
                    // Databases written before the column existed report 0, so
                    // a recorded start still counts as one execution.
                    attempts: if attempts > 0 {
                        attempts as u32
                    } else if started_at_ms.is_some() {
                        1
                    } else {
                        0
                    },
                    requirements: serde_json::from_str(&requirements_json)
                        .unwrap_or_else(|_| TaskRequirements::default()),
                    timeout_ms: 120_000,
                    admission: admission_json
                        .and_then(|raw| serde_json::from_str::<AdmissionDecision>(&raw).ok()),
                    attempt_id,
                    lease_id,
                    fencing_token: fencing_token.max(0) as u64,
                    restore_state: non_empty(restore_state, "none"),
                    input_transfer_state: non_empty(input_transfer_state, "none"),
                    output_transfer_state: non_empty(output_transfer_state, "none"),
                    input_bytes: input_bytes.max(0) as u64,
                    output_bytes: output_bytes.max(0) as u64,
                    output_paths: serde_json::from_str(&output_paths_json).unwrap_or_default(),
                },
            );
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Columns added to `tasks` after the first release.
///
/// `CREATE TABLE IF NOT EXISTS` never alters a table that already exists, and
/// SQLite has no `ADD COLUMN IF NOT EXISTS`, so each column is attempted and
/// the "duplicate column name" error is the signal that this database already
/// has it. Anything else is a real failure and is propagated.
fn ensure_task_columns(store: &Store) -> Result<()> {
    const COLUMNS: &[(&str, &str)] = &[
        ("name", "TEXT"),
        ("assigned_node_id", "TEXT"),
        ("assigned_node_name", "TEXT"),
        ("attempts", "INTEGER NOT NULL DEFAULT 0"),
        // Schema v2 (migrations/002_origin_agent.sql). Listed here as well so a
        // database that somehow skipped the v2 file still gets the columns the
        // daemon writes to on every claim.
        ("origin_node_id", "TEXT"),
        ("admission_decision_json", "TEXT"),
        ("admission_reason", "TEXT"),
        ("attempt_id", "TEXT"),
        ("lease_id", "TEXT"),
        ("fencing_token", "INTEGER NOT NULL DEFAULT 0"),
        ("restore_state", "TEXT NOT NULL DEFAULT 'none'"),
        ("input_transfer_state", "TEXT NOT NULL DEFAULT 'none'"),
        ("output_transfer_state", "TEXT NOT NULL DEFAULT 'none'"),
        ("input_bytes", "INTEGER NOT NULL DEFAULT 0"),
        ("output_bytes", "INTEGER NOT NULL DEFAULT 0"),
        ("output_paths_json", "TEXT NOT NULL DEFAULT '[]'"),
    ];

    for (column, decl) in COLUMNS {
        let sql = format!("ALTER TABLE tasks ADD COLUMN {column} {decl}");
        if let Err(err) = store.execute(&sql, &[]) {
            if err.to_string().contains("duplicate column name") {
                continue;
            }
            return Err(err).with_context(|| format!("adding tasks.{column}"));
        }
    }
    Ok(())
}

/// Apply `migrations/002_origin_agent.sql` statement by statement.
///
/// The file is written so that re-running it is safe, but SQLite still fails on
/// `ADD COLUMN` when the column already exists. Each statement therefore gets
/// its own attempt and "duplicate column name" is treated as success. Applying
/// the file this way keeps `AppState::open` and `open_in_memory` on the same
/// schema without rebuilding a table that already holds user data.
fn migrate_origin_agent(store: &Store) -> Result<()> {
    const SQL: &str = include_str!("../../../migrations/002_origin_agent.sql");
    for statement in sql_statements(SQL) {
        if let Err(err) = store.execute(&statement, &[]) {
            if err.to_string().contains("duplicate column name") {
                continue;
            }
            return Err(err).with_context(|| format!("applying `{statement}`"));
        }
    }
    Ok(())
}

/// Split a migration file into executable statements.
///
/// Comments are dropped whole-line (the files only use `--` at line starts) and
/// the remainder is split on `;`. None of the statements contain a semicolon
/// inside a string or trigger body.
fn sql_statements(sql: &str) -> Vec<String> {
    let body: String = sql
        .lines()
        .filter(|line| !line.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n");
    body.split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// A NOT NULL text column that is somehow empty still means "not set".
fn non_empty(value: String, fallback: &str) -> String {
    if value.trim().is_empty() {
        fallback.to_string()
    } else {
        value
    }
}

fn read_meta_opt(store: &Store, key: &str) -> Option<String> {
    store
        .connection()
        .query_row(
            "SELECT value FROM schema_metadata WHERE key = ?1",
            [key],
            |r| r.get::<_, String>(0),
        )
        .ok()
}

fn read_host_agent_node_id() -> Option<String> {
    let data_dir = std::env::var_os("MESH_AGENT_DATA_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(|h| PathBuf::from(h).join(".mesh"))
        })?;
    let raw = std::fs::read_to_string(data_dir.join("identity.json")).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    val.get("node_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn read_or_insert_meta(store: &Store, key: &str, default: &str) -> Result<String> {
    if let Some(v) = store
        .connection()
        .query_row(
            "SELECT value FROM schema_metadata WHERE key = ?1",
            [key],
            |r| r.get::<_, String>(0),
        )
        .ok()
    {
        return Ok(v);
    }
    store.execute(
        "INSERT INTO schema_metadata (key, value) VALUES (?1, ?2)",
        &[&key, &default],
    )?;
    Ok(default.to_string())
}

fn persist_node(store: &Store, cluster_id: &str, n: &NodeEntry) -> Result<()> {
    let caps_json = serde_json::to_string(&n.capabilities).unwrap_or_else(|_| "{}".into());
    let record = NodeRecord {
        node_id: n.node_id.clone(),
        cluster_id: cluster_id.to_string(),
        display_name: n.display_name.clone(),
        role: n.role.clone(),
        os_name: n.os_name.clone(),
        os_version: Some(n.os_version.clone()),
        architecture: n.architecture.clone(),
        hostname: Some(n.hostname.clone()),
        trust_state: n.trust_state.clone(),
        status: n.status.clone(),
        public_key: None,
        certificate_fingerprint: None,
        capabilities_json: caps_json.clone(),
        telemetry_json: caps_json,
        last_seen_at_ms: Some(n.last_seen_ms),
        disconnected_at_ms: None,
        created_at_ms: n.registered_at_ms,
        updated_at_ms: now_ms(),
    };

    store.execute(
        "INSERT INTO nodes (node_id, cluster_id, display_name, role, os_name, os_version, \
         architecture, hostname, trust_state, status, public_key, certificate_fingerprint, \
         capabilities_json, telemetry_json, last_seen_at_ms, disconnected_at_ms, \
         created_at_ms, updated_at_ms) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18) \
         ON CONFLICT(node_id) DO UPDATE SET display_name = excluded.display_name, \
         role = excluded.role, status = excluded.status, \
         capabilities_json = excluded.capabilities_json, \
         telemetry_json = excluded.telemetry_json, \
         last_seen_at_ms = excluded.last_seen_at_ms, updated_at_ms = excluded.updated_at_ms",
        &[
            &record.node_id,
            &record.cluster_id,
            &record.display_name,
            &record.role,
            &record.os_name,
            &record.os_version,
            &record.architecture,
            &record.hostname,
            &record.trust_state,
            &record.status,
            &record.public_key,
            &record.certificate_fingerprint,
            &record.capabilities_json,
            &record.telemetry_json,
            &record.last_seen_at_ms,
            &record.disconnected_at_ms,
            &record.created_at_ms,
            &record.updated_at_ms,
        ],
    )?;
    Ok(())
}

fn parse_priority(v: Option<&str>) -> PriorityClass {
    match v.unwrap_or("normal").to_uppercase().as_str() {
        "BACKGROUND" => PriorityClass::Background,
        "BATCH" => PriorityClass::Batch,
        "HIGH" => PriorityClass::High,
        "INTERACTIVE" => PriorityClass::Interactive,
        "CRITICAL" => PriorityClass::Critical,
        _ => PriorityClass::Normal,
    }
}

/// Reject a task payload that no worker could execute.
///
/// Only shapes that are unambiguously wrong are refused here, because a false
/// rejection is worse than letting the executor report a clear error. The one
/// case worth catching early is `native` work that supplies both a whole
/// `command` string and an `args` array: the executor runs the command and
/// silently drops the args, so `{"command": "cmd", "args": ["/c", "…"]}` becomes
/// a bare `cmd` that waits on stdin until the timeout. Catching it at submit
/// time means the submitter is told immediately instead of a worker burning a
/// lease and an attempt on it.
fn validate_payload(workload: &str, payload: &Value) -> anyhow::Result<()> {
    if workload != "native" {
        return Ok(());
    }
    let has_program = payload
        .get("program")
        .and_then(Value::as_str)
        .is_some_and(|p| !p.trim().is_empty());
    if has_program {
        // `program` wins and its `args` are honoured, so this is fine even when
        // a `command` is also present.
        return Ok(());
    }
    let has_command = payload
        .get("command")
        .and_then(Value::as_str)
        .is_some_and(|c| !c.trim().is_empty());
    let has_args = payload
        .get("args")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty());
    if has_command && has_args {
        anyhow::bail!(
            "payload.args cannot be combined with payload.command. Send either \
             {{\"program\": ..., \"args\": [...]}} or a single {{\"command\": \"...\"}} string."
        );
    }
    Ok(())
}

fn priority_from_u8(v: u8) -> PriorityClass {
    match v {
        0 => PriorityClass::Background,
        1 => PriorityClass::Batch,
        3 => PriorityClass::High,
        4 => PriorityClass::Interactive,
        5 => PriorityClass::Critical,
        _ => PriorityClass::Normal,
    }
}

/// Can a node with these reported runtimes execute this workload?
///
/// An agent that reports no runtimes predates runtime reporting, so it is
/// treated as native-capable rather than locked out. A node that reports
/// runtimes must either be a native executor or name the workload itself.
/// Whether a device can hold the footprint a task declared.
///
/// `claim_next` is a work-stealing door: a device asks for anything it can run.
/// Runtime compatibility answers "does this device have the software", but not
/// "does it have the memory". A 4 GiB laptop that advertises `llm` would
/// otherwise be handed a 30 GiB model and fail after loading it. The planner
/// already filters on this; the claim path must apply the same rule, or a task
/// that no device could hold is simply run on whichever device polled first.
fn claim_fits(caps: &NodeCapabilities, requirements: &TaskRequirements) -> bool {
    if requirements.memory_bytes > 0 && caps.memory.available_bytes < requirements.memory_bytes {
        return false;
    }
    if requirements.vram_bytes > 0 {
        // A single card must hold the model: pooling VRAM across cards implies
        // a layer split, which is a different mechanism entirely.
        let best_card = caps
            .gpus
            .iter()
            .map(|g| g.available_vram_bytes)
            .max()
            .unwrap_or(0);
        if best_card < requirements.vram_bytes {
            return false;
        }
    }
    true
}

fn node_matches_runtime(caps: &NodeCapabilities, workload: &str) -> bool {
    if caps.runtimes.is_empty() {
        return true;
    }
    let workload = workload.to_lowercase();
    caps.runtimes.iter().any(|r| {
        let r = r.to_lowercase();
        r == "native" || r == workload
    })
}

/// True for a layer split whose model file is on the coordinator's computer.
fn model_lives_here(workload_type: &str, payload: &serde_json::Value) -> bool {
    workload_type.eq_ignore_ascii_case("distributed_llm")
        && payload
            .get("model_path")
            .and_then(|v| v.as_str())
            .is_some_and(|path| std::path::Path::new(path).is_file())
}

fn parse_workload(v: &str) -> WorkloadType {
    match v.to_lowercase().as_str() {
        "python" => WorkloadType::Python,
        "llm" => WorkloadType::Llm,
        "distributed_llm" | "distributed-llm" => WorkloadType::DistributedLlm,
        "batch" => WorkloadType::Batch,
        "compilation" => WorkloadType::Compilation,
        "render" => WorkloadType::Render,
        "wasm" => WorkloadType::Wasm,
        "remote_session" | "remote-session" => WorkloadType::RemoteSession,
        "gaming" => WorkloadType::Gaming,
        _ => WorkloadType::Native,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> Arc<AppState> {
        let mut cfg = mesh_config::MeshConfig::default();
        cfg.node.display_name = "test-node".into();
        AppState::open_in_memory(&cfg).unwrap()
    }

    fn test_config() -> mesh_config::MeshConfig {
        let mut cfg = mesh_config::MeshConfig::default();
        cfg.node.display_name = "test-node".into();
        cfg
    }

    fn submit(name: &str) -> SubmitTaskRequest {
        SubmitTaskRequest {
            name: Some(name.into()),
            workload_type: Some("native".into()),
            priority: None,
            payload: Some(json!({"command": "echo hi"})),
            requirements: None,
            estimated_ms: None,
            timeout_ms: None,
            submitted_by: None,
            admission_decision: None,
            output_paths: None,
            schedule: None,
        }
    }

    /// A host that dissolves its room must not have it recreated by the worker
    /// that was just dropped. The worker's only response to a failed heartbeat
    /// used to be re-registering, which put it straight back into the deleted
    /// room and made the room look alive again.
    #[test]
    fn dissolved_room_refuses_registration_and_reports_closed() {
        let s = state();
        let joined = s
            .register_node(RegisterNodeRequest {
                session: None,
                node_id: Some("node-worker".into()),
                display_name: "worker".into(),
                role: Some("WORKER".into()),
                capabilities: None,
                public_key: None,
            })
            .expect("worker joins a live room");
        assert!(joined.accepted);

        s.reset_network().expect("host resets the room");

        // The room reads closed to everyone still asking.
        assert_eq!(s.cluster_view().status, "closed");

        // The dropped worker's retry cannot rebuild it.
        let retry = s.register_node(RegisterNodeRequest {
            session: None,
            node_id: Some("node-worker".into()),
            display_name: "worker".into(),
            role: Some("WORKER".into()),
            capabilities: None,
            public_key: None,
        });
        assert!(retry.is_err(), "registration into a dissolved room must fail");

        // And the heartbeat says why, rather than a bare `ok: false` that reads
        // as something to repair.
        let beat = s.heartbeat(HeartbeatRequest {
            node_id: "node-worker".into(),
            rtt_ms: 0.0,
            capabilities: None,
        });
        assert!(!beat.ok);
        assert_eq!(beat.cluster_status, "closed");
        assert_eq!(beat.lease_duration_ms, 0);

        // The room is still closed afterwards: the retry did not revive it.
        assert_eq!(s.cluster_view().status, "closed");
    }

    /// The lease row recorded for a claim: its state and release time.
    fn lease_row(s: &AppState, lease_id: &str) -> (String, Option<i64>) {
        s.store
            .lock()
            .unwrap()
            .connection()
            .query_row(
                "SELECT state, released_at_ms FROM worker_leases WHERE lease_id = ?1",
                [lease_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("worker_leases row for the claim")
    }

    /// The attempt row recorded for a claim: its state and end time.
    fn attempt_row(s: &AppState, attempt_id: &str) -> (String, Option<i64>) {
        s.store
            .lock()
            .unwrap()
            .connection()
            .query_row(
                "SELECT state, ended_at_ms FROM task_attempts WHERE attempt_id = ?1",
                [attempt_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("task_attempts row for the claim")
    }

    #[test]
    fn local_node_is_registered_and_online() {
        let s = state();
        let nodes = s.list_nodes();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].status, "online");
        assert!(nodes[0].cpu_cores > 0);
    }

    /// The UI showed "llm task / no device / 1 attempt" after every restart
    /// because `name`, `attempts` and the assignment were only held in memory.
    /// Reopening the same database must bring all three back.
    #[test]
    fn task_identity_survives_restart() {
        let dir = std::env::temp_dir().join(format!("mesh-state-{}", new_id("t")));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("mesh.db");
        let mut cfg = mesh_config::MeshConfig::default();
        cfg.node.display_name = "test-node".into();

        let (task_id, node_id) = {
            let s = AppState::open(&cfg, &db_path).unwrap();
            let resp = s
                .submit_task(SubmitTaskRequest {
                    name: Some("carry me over".into()),
                    workload_type: Some("native".into()),
                    priority: None,
                    payload: Some(json!({"command": "echo hi"})),
                    requirements: None,
                    estimated_ms: None,
                    timeout_ms: None,
                    submitted_by: None,
                    admission_decision: None,
                    output_paths: None,
                    schedule: None,
                })
                .unwrap();
            s.claim_next(&s.local_node_id).expect("claim");
            s.complete_task(CompleteTaskRequest {
                node_id: s.local_node_id.clone(),
                task_id: resp.task_id.clone(),
                success: true,
                result: Some(json!({"stdout": "hi"})),
                error: None,
                duration_ms: Some(9),
                fencing_token: None,
            });
            (resp.task_id, s.local_node_id.clone())
        };

        let reopened = AppState::open(&cfg, &db_path).unwrap();
        let t = reopened.get_task(&task_id).expect("task reloaded");
        assert_eq!(t.name, "carry me over");
        assert_eq!(t.state, "COMPLETED");
        assert_eq!(t.attempts, 1);
        assert_eq!(t.assigned_node_id.as_deref(), Some(node_id.as_str()));
        assert_eq!(t.assigned_node_name.as_deref(), Some("test-node"));

        drop(reopened);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_two_phase_submit_stays_pending_until_the_origin_schedules_it() {
        let s = state();
        let resp = s
            .submit_task(SubmitTaskRequest {
                name: Some("staged".into()),
                workload_type: Some("native".into()),
                priority: None,
                payload: Some(json!({"command": "echo hi"})),
                requirements: None,
                estimated_ms: None,
                timeout_ms: None,
                submitted_by: None,
                admission_decision: None,
                output_paths: None,
                // The origin still has bytes to upload.
                schedule: Some(false),
            })
            .unwrap();
        assert_eq!(resp.state, "PENDING");
        assert!(resp.assigned_node_id.is_none());
        // Nothing can claim it yet, even with an eligible worker registered.
        assert!(s.claim_next(&s.local_node_id).is_none());

        // The origin finished uploading and asks for placement.
        let placed = s.schedule_task(&resp.task_id).unwrap().expect("task exists");
        assert_eq!(placed.state, "ASSIGNED");
        assert_eq!(
            placed.assigned_node_id.as_deref(),
            Some(s.local_node_id.as_str())
        );

        // Scheduling an unknown task is `None`, not a fabricated placement, and
        // a task that already left PENDING cannot be placed twice.
        assert!(s.schedule_task("task-missing").unwrap().is_none());
        let again = s.schedule_task(&resp.task_id).unwrap_err();
        assert!(again.to_string().contains("ASSIGNED"), "{again}");
    }

    #[test]
    fn task_is_scheduled_and_can_be_claimed() {
        let s = state();
        let resp = s
            .submit_task(SubmitTaskRequest {
                name: Some("echo".into()),
                workload_type: Some("native".into()),
                priority: None,
                payload: Some(json!({"command": "echo hi"})),
                requirements: None,
                estimated_ms: None,
                timeout_ms: None,
                submitted_by: None,
                admission_decision: None,
                output_paths: None,
                schedule: None,
            })
            .unwrap();
        assert_eq!(resp.state, "ASSIGNED");

        assert_eq!(
            resp.assigned_node_id.as_deref(),
            Some(s.local_node_id.as_str())
        );
        // Scheduling alone is not an attempt; only a worker starting it is.
        assert_eq!(s.get_task(&resp.task_id).unwrap().attempts, 0);

        let a = s.claim_next(&s.local_node_id).expect("claim");
        assert_eq!(a.task_id, resp.task_id);
        assert_eq!(s.get_task(&resp.task_id).unwrap().state, "RUNNING");
        assert_eq!(s.get_task(&resp.task_id).unwrap().attempts, 1);

        s.complete_task(CompleteTaskRequest {
            node_id: s.local_node_id.clone(),
            task_id: resp.task_id.clone(),
            success: true,
            result: Some(json!({"stdout": "hi"})),
            error: None,
            duration_ms: Some(12),
            fencing_token: Some(a.fencing_token),
        });
        assert_eq!(s.get_task(&resp.task_id).unwrap().state, "COMPLETED");
        assert_eq!(s.get_task(&resp.task_id).unwrap().attempts, 1);
    }

    #[test]
    fn cancel_marks_task_cancelled() {
        let s = state();
        let resp = s
            .submit_task(SubmitTaskRequest {
                name: None,
                workload_type: None,
                priority: Some("HIGH".into()),
                payload: None,
                requirements: None,
                estimated_ms: None,
                timeout_ms: None,
                submitted_by: None,
                admission_decision: None,
                output_paths: None,
                schedule: None,
            })
            .unwrap();
        assert!(s.cancel_task(&resp.task_id));
        assert_eq!(s.get_task(&resp.task_id).unwrap().state, "CANCELLED");
        assert!(!s.cancel_task(&resp.task_id));
    }

    #[test]
    fn external_node_registration_and_heartbeat() {
        let s = state();
        let resp = s
            .register_node(RegisterNodeRequest {
                session: None,
                node_id: None,
                display_name: "worker-a".into(),
                role: Some("WORKER".into()),
                capabilities: None,
                public_key: None,
            })
            .unwrap();
        assert!(resp.accepted);
        let hb = s.heartbeat(HeartbeatRequest {
            node_id: resp.node_id.clone(),
            rtt_ms: 4.0,
            capabilities: None,
        });
        assert!(hb.ok);
        assert_eq!(s.list_nodes().len(), 2);
    }

    #[test]
    fn metrics_reflect_task_counts() {
        let s = state();
        s.submit_task(SubmitTaskRequest {
            name: None,
            workload_type: None,
            priority: None,
            payload: None,
            requirements: None,
            estimated_ms: None,
            timeout_ms: None,
            submitted_by: None,
            admission_decision: None,
            output_paths: None,
            schedule: None,
        })
        .unwrap();
        let m = s.metrics();
        assert_eq!(m.tasks_total, 1);
        assert_eq!(m.nodes_total, 1);
        assert!(m.available_memory_bytes > 0);
    }

    #[test]
    fn create_network_issues_code_and_marks_admin() {
        let s = state();
        let session = s
            .create_network(CreateNetworkRequest {
                room_name: "Studio LAN".into(),
                admin_name: Some("admin-rig".into()),
                admin_node_id: None,
                network_mode: None,
            })
            .unwrap();
        assert!(session.is_admin);
        assert_eq!(session.role, "ADMIN");
        assert_eq!(session.cluster.room_name, "Studio LAN");
        let code = session.pairing_code.expect("admin receives a join code");
        assert_eq!(code.code.len(), 6);
        assert!(code.code.chars().all(|c| c.is_ascii_digit()));

        // The session endpoint must hand the same code back to the admin host.
        let again = s.network_session();
        assert!(again.is_admin);
        assert_eq!(again.pairing_code.unwrap().code, code.code);
    }

    #[test]
    fn join_requires_the_exact_six_digit_code() {
        let s = state();
        let session = s
            .create_network(CreateNetworkRequest {
                room_name: "Join Test".into(),
                admin_name: None,
                admin_node_id: None,
                network_mode: None,
            })
            .unwrap();
        let good = session.pairing_code.unwrap().code;

        // Wrong code is rejected.
        let bad = if good == "000000" { "000001" } else { "000000" };
        let err = s
            .join_network(JoinNetworkRequest {
                code: bad.into(),
                display_name: "laptop".into(),
                node_id: None,
                capabilities: None,
            })
            .unwrap_err();
        assert!(err.to_string().contains("invalid join code"));

        // Short code is rejected before verification.
        let err = s
            .join_network(JoinNetworkRequest {
                code: "12".into(),
                display_name: "laptop".into(),
                node_id: None,
                capabilities: None,
            })
            .unwrap_err();
        assert!(err.to_string().contains("6 digits"));

        // Correct code admits a real worker node.
        let resp = s
            .join_network(JoinNetworkRequest {
                code: good,
                display_name: "render-laptop".into(),
                node_id: None,
                capabilities: None,
            })
            .unwrap();
        assert!(resp.accepted);
        assert_eq!(resp.role, "MEMBER");
        assert!(s
            .list_nodes()
            .iter()
            .any(|n| n.display_name == "render-laptop"));
    }

    // -- origin ownership and fencing (schema v2) ---------------------------

    /// A database written by the first release must open, gain every v2 column
    /// and keep the rows it already had. Rows written before the columns
    /// existed take their defaults and fall back to the submitter as origin.
    #[test]
    fn v1_database_is_migrated_without_losing_rows() {
        let dir = std::env::temp_dir().join(format!("mesh-v1-{}", new_id("t")));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("mesh.db");

        {
            let store = Store::open(&db_path).unwrap();
            store
                .migrate(include_str!("../../../migrations/001_initial_schema.sql"))
                .unwrap();
            store
                .execute(
                    "INSERT INTO clusters (cluster_id, room_name, owner_node_id, governance_mode, \
                     protocol_version, status, created_at_ms, updated_at_ms) \
                     VALUES ('cluster-old', 'Old Room', 'node-old', 'MASTER_SLAVE', 1, 'active', \
                     1, 1)",
                    &[],
                )
                .unwrap();
            store
                .execute(
                    "INSERT INTO nodes (node_id, cluster_id, display_name, role, os_name, \
                     architecture, trust_state, status, created_at_ms, updated_at_ms) \
                     VALUES ('node-old', 'cluster-old', 'old-worker', 'WORKER', 'Windows', \
                     'x86_64', 'trusted', 'online', 1, 1)",
                    &[],
                )
                .unwrap();
            store
                .execute(
                    "INSERT INTO tasks (task_id, cluster_id, submitter_node_id, workload_type, \
                     execution_mode, state, created_at_ms, updated_at_ms) \
                     VALUES ('task-old', 'cluster-old', 'node-old', 'native', 'REMOTE_SINGLE', \
                     'COMPLETED', 2, 2)",
                    &[],
                )
                .unwrap();
            assert_eq!(
                store.schema_version().unwrap().as_deref(),
                Some("1"),
                "the fixture must really be a v1 database"
            );
        }

        let s = AppState::open(&test_config(), &db_path).unwrap();
        assert_eq!(
            s.store.lock().unwrap().schema_version().unwrap().as_deref(),
            Some("2")
        );

        // The columns really exist on the table now, not just on the in-memory
        // model; the next claim/finish writes every one of them.
        let columns: Vec<String> = {
            let store = s.store.lock().unwrap();
            let mut stmt = store
                .connection()
                .prepare("SELECT name FROM pragma_table_info('tasks')")
                .unwrap();
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .unwrap();
            rows.map(|row| row.unwrap()).collect()
        };
        for expected in [
            "origin_node_id",
            "admission_decision_json",
            "admission_reason",
            "attempt_id",
            "lease_id",
            "fencing_token",
            "restore_state",
            "input_transfer_state",
            "output_transfer_state",
            "input_bytes",
            "output_bytes",
            "output_paths_json",
        ] {
            assert!(
                columns.iter().any(|c| c == expected),
                "tasks is missing the v2 column {expected}"
            );
        }

        let t = s.get_task("task-old").expect("the v1 row survives");
        assert_eq!(t.state, "COMPLETED");
        assert_eq!(t.name, "native task");
        // No origin was recorded in v1, so the submitter becomes the owner.
        assert_eq!(t.origin_node_id, "node-old");
        assert_eq!(t.fencing_token, 0);
        assert_eq!(t.restore_state, "none");
        assert_eq!(t.input_transfer_state, "none");
        assert_eq!(t.output_transfer_state, "none");
        assert_eq!(t.input_bytes, 0);
        assert_eq!(t.output_bytes, 0);
        assert!(t.output_paths.is_empty());
        assert!(t.admission.is_none());

        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn claims_issue_increasing_fencing_tokens() {
        let s = state();
        let resp = s.submit_task(submit("fence")).unwrap();

        let first = s.claim_next(&s.local_node_id).expect("first claim");
        assert_eq!(first.task_id, resp.task_id);
        assert_eq!(first.fencing_token, 1);
        assert!(!first.attempt_id.is_empty());
        assert!(!first.lease_id.is_empty());
        assert_eq!(first.origin_node_id, s.local_node_id);

        // The claim is what starts the run: RUNNING, with a live lease and an
        // open attempt row carrying the same fence.
        let claimed = s.get_task(&resp.task_id).unwrap();
        assert_eq!(claimed.state, "RUNNING");
        assert_eq!(claimed.attempt_id.as_deref(), Some(first.attempt_id.as_str()));
        assert_eq!(claimed.lease_id.as_deref(), Some(first.lease_id.as_str()));
        assert_eq!(lease_row(&s, &first.lease_id), ("active".to_string(), None));
        assert_eq!(attempt_row(&s, &first.attempt_id), ("running".to_string(), None));

        assert!(s.reject_assignment(&s.local_node_id, &resp.task_id, "no gpu"));
        assert_eq!(s.get_task(&resp.task_id).unwrap().state, "PENDING");
        assert!(s.try_schedule(&resp.task_id));

        let second = s.claim_next(&s.local_node_id).expect("second claim");
        assert_eq!(second.task_id, resp.task_id);
        assert!(
            second.fencing_token > first.fencing_token,
            "a re-claim must move the fence forward: {} then {}",
            first.fencing_token,
            second.fencing_token
        );
        assert_ne!(second.attempt_id, first.attempt_id);
        assert_ne!(second.lease_id, first.lease_id);
        assert_eq!(
            s.get_task(&resp.task_id).unwrap().fencing_token,
            second.fencing_token,
            "the fence is persisted with the task"
        );
        assert_eq!(s.get_task(&resp.task_id).unwrap().attempts, 2);

        // Every claim leaves its own audit row, and the replaced lease is
        // closed rather than silently abandoned.
        let leases: i64 = s
            .store
            .lock()
            .unwrap()
            .connection()
            .query_row(
                "SELECT COUNT(*) FROM worker_leases WHERE task_id = ?1",
                [&resp.task_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(leases, 2);
        assert_eq!(lease_row(&s, &second.lease_id), ("active".to_string(), None));
        assert_eq!(attempt_row(&s, &second.attempt_id), ("running".to_string(), None));
    }

    /// Finish only lands with the current fence on the owning node, and closing
    /// it releases the lease and finishes the attempt row.
    #[test]
    fn completion_closes_the_lease_and_the_attempt() {
        let s = state();
        let resp = s.submit_task(submit("close out")).unwrap();
        let a = s.claim_next(&s.local_node_id).expect("claim");

        // A stale fence is refused and must not touch the live lease.
        assert!(!s.complete_task(CompleteTaskRequest {
            node_id: s.local_node_id.clone(),
            task_id: resp.task_id.clone(),
            success: true,
            result: Some(json!({"attempt": "stale"})),
            error: None,
            duration_ms: None,
            fencing_token: Some(a.fencing_token.saturating_sub(1)),
        }));
        // So is a completion from a node that never owned the task.
        assert!(!s.complete_task(CompleteTaskRequest {
            node_id: "node-not-the-owner".into(),
            task_id: resp.task_id.clone(),
            success: true,
            result: None,
            error: None,
            duration_ms: None,
            fencing_token: Some(a.fencing_token),
        }));
        assert_eq!(s.get_task(&resp.task_id).unwrap().state, "RUNNING");
        assert_eq!(lease_row(&s, &a.lease_id), ("active".to_string(), None));
        assert_eq!(attempt_row(&s, &a.attempt_id), ("running".to_string(), None));

        assert!(s.complete_task(CompleteTaskRequest {
            node_id: s.local_node_id.clone(),
            task_id: resp.task_id.clone(),
            success: true,
            result: Some(json!({"stdout": "done"})),
            error: None,
            duration_ms: Some(31),
            fencing_token: Some(a.fencing_token),
        }));
        assert_eq!(s.get_task(&resp.task_id).unwrap().state, "COMPLETED");

        let (lease_state, released_at) = lease_row(&s, &a.lease_id);
        assert_eq!(lease_state, "released");
        assert!(released_at.is_some(), "the lease records when it was released");

        let (attempt_state, ended_at) = attempt_row(&s, &a.attempt_id);
        assert_eq!(attempt_state, "completed");
        assert!(ended_at.is_some(), "the attempt records when it ended");
    }

    #[test]
    fn stale_fencing_token_is_refused() {
        let s = state();
        let resp = s.submit_task(submit("stale")).unwrap();
        let a = s.claim_next(&s.local_node_id).expect("claim");

        let stale = CompleteTaskRequest {
            node_id: s.local_node_id.clone(),
            task_id: resp.task_id.clone(),
            success: true,
            result: Some(json!({"attempt": "stale"})),
            error: None,
            duration_ms: None,
            fencing_token: Some(a.fencing_token - 1),
        };
        assert!(!s.complete_task(stale));
        assert_eq!(s.get_task(&resp.task_id).unwrap().state, "RUNNING");

        let current = CompleteTaskRequest {
            node_id: s.local_node_id.clone(),
            task_id: resp.task_id.clone(),
            success: true,
            result: Some(json!({"attempt": "current"})),
            error: None,
            duration_ms: None,
            fencing_token: Some(a.fencing_token),
        };
        assert!(s.complete_task(current));
        assert_eq!(s.get_task(&resp.task_id).unwrap().state, "COMPLETED");
    }

    /// The program the work came from is paused until it hears something.
    #[test]
    fn running_work_ends_when_its_device_leaves() {
        let s = state();
        let join = |session: &str| {
            s.register_node(RegisterNodeRequest {
                session: Some(session.into()),
                node_id: Some("node-helper".into()),
                display_name: "helper".into(),
                role: Some("HYBRID".into()),
                capabilities: None,
                public_key: None,
            })
            .unwrap();
        };
        let run = |name: &str| {
            let id = s.submit_task(submit(name)).unwrap().task_id;
            let mut tasks = s.tasks.write().unwrap();
            let task = tasks.get_mut(&id).unwrap();
            task.state = "RUNNING".into();
            task.assigned_node_id = Some("node-helper".into());
            id
        };
        let ended = |id: &str| {
            let task = s.get_task(id).unwrap();
            task.state == "FAILED" && task.error.as_deref() == Some(mesh_types::DEVICE_LEFT)
        };
        join("one");
        let quit = run("quit");
        assert_eq!(s.fail_abandoned(None), 0, "it is still there");
        s.remove_node("node-helper");
        assert!(ended(&quit));

        join("one");
        let restart = run("restart");
        join("one");
        assert!(!ended(&restart), "it only joined again after Wi-Fi came back");
        join("two");
        assert!(ended(&restart));

        let crash = run("crash");
        s.nodes.write().unwrap().get_mut("node-helper").unwrap().last_seen_ms -= 50_000;
        s.reap_nodes(25_000, 75_000);
        assert_eq!(s.fail_abandoned(None), 0, "Wi-Fi may come back");
        s.nodes.write().unwrap().get_mut("node-helper").unwrap().last_seen_ms -= 50_000;
        s.reap_nodes(25_000, 75_000);
        assert_eq!(s.fail_abandoned(None), 1);
        assert!(ended(&crash));
    }

    #[test]
    fn completion_from_a_non_owner_is_refused() {
        let s = state();
        let resp = s.submit_task(submit("owned")).unwrap();
        s.claim_next(&s.local_node_id).expect("claim");

        assert!(!s.complete_task(CompleteTaskRequest {
            node_id: "node-somewhere-else".into(),
            task_id: resp.task_id.clone(),
            success: true,
            result: None,
            error: None,
            duration_ms: None,
            fencing_token: None,
        }));
        assert_eq!(s.get_task(&resp.task_id).unwrap().state, "RUNNING");

        assert!(s.complete_task(CompleteTaskRequest {
            node_id: s.local_node_id.clone(),
            task_id: resp.task_id.clone(),
            success: true,
            result: None,
            error: None,
            duration_ms: None,
            fencing_token: None,
        }));
        assert_eq!(s.get_task(&resp.task_id).unwrap().state, "COMPLETED");
    }

    /// SINGLE mode is the administrator's network: work that belongs to another
    /// node is never handed out, not even to the node that submitted it.
    #[test]
    fn single_mode_never_claims_another_nodes_work() {
        let s = state();
        let admin = s.local_node_id.clone();

        // MULTIPLE is the only mode that accepts work from another device, so
        // it is how a foreign-origin task exists at all.
        s.create_network(CreateNetworkRequest {
            room_name: "Mixed".into(),
            admin_name: None,
            admin_node_id: None,
            network_mode: Some("MULTIPLE".into()),
        })
        .unwrap();
        let worker = s
            .register_node(RegisterNodeRequest {
                session: None,
                node_id: None,
                display_name: "remote".into(),
                role: Some("WORKER".into()),
                capabilities: None,
                public_key: None,
            })
            .unwrap()
            .node_id;

        let resp = s
            .submit_task(SubmitTaskRequest {
                submitted_by: Some(worker.clone()),
                ..submit("foreign work")
            })
            .unwrap();
        assert_eq!(s.get_task(&resp.task_id).unwrap().origin_node_id, worker);

        // Back to SINGLE, and leave the task unassigned so only the PENDING
        // branch of the claim filter can match it.
        *s.network_mode.write().unwrap() = "SINGLE".into();
        {
            let mut tasks = s.tasks.write().unwrap();
            let t = tasks.get_mut(&resp.task_id).unwrap();
            t.state = "PENDING".into();
            t.assigned_node_id = None;
            t.assigned_node_name = None;
        }

        assert!(
            s.claim_next(&admin).is_none(),
            "the administrator must not run another node's work"
        );
        assert!(
            s.claim_next(&worker).is_none(),
            "SINGLE mode hands out the administrator's work only"
        );
        assert_eq!(s.get_task(&resp.task_id).unwrap().state, "PENDING");

        // The guard is about ownership, not about pending work: the same task
        // with a local origin is claimable.
        s.tasks
            .write()
            .unwrap()
            .get_mut(&resp.task_id)
            .unwrap()
            .origin_node_id = admin.clone();
        let a = s.claim_next(&admin).expect("local origin is claimable");
        assert_eq!(a.task_id, resp.task_id);
    }

    #[test]
    fn a_device_that_cannot_hold_the_declared_vram_does_not_claim_the_task() {
        // The requirement is the user's statement of what the task needs. A
        // CPU-only host asking for work must not be handed a 30 GiB model just
        // because it polled first.
        let mut reqs = TaskRequirements::default();
        reqs.vram_bytes = 30 * 1024 * 1024 * 1024;
        let cpu_only = NodeCapabilities::default();
        assert!(!claim_fits(&cpu_only, &reqs));

        let mut small_card = NodeCapabilities::default();
        small_card.gpus.push(mesh_types::GpuResources {
            vendor: "nvidia".into(),
            model: "GTX 1650".into(),
            backend: "cuda".into(),
            device_id: "0".into(),
            utilization_percent: 0.0,
            is_integrated: false,
            hardware_encoders: Vec::new(),
            hardware_decoders: Vec::new(),
            total_vram_bytes: 4 * 1024 * 1024 * 1024,
            available_vram_bytes: 4 * 1024 * 1024 * 1024,
        });
        assert!(!claim_fits(&small_card, &reqs));

        let mut big_card = NodeCapabilities::default();
        big_card.gpus.push(mesh_types::GpuResources {
            vendor: "nvidia".into(),
            model: "RTX 4090".into(),
            backend: "cuda".into(),
            device_id: "0".into(),
            utilization_percent: 0.0,
            is_integrated: false,
            hardware_encoders: Vec::new(),
            hardware_decoders: Vec::new(),
            total_vram_bytes: 48 * 1024 * 1024 * 1024,
            available_vram_bytes: 48 * 1024 * 1024 * 1024,
        });
        assert!(claim_fits(&big_card, &reqs));
    }

    #[test]
    fn vram_is_not_pooled_across_cards_when_admitting_work() {
        // Two 16 GiB cards cannot hold a 30 GiB model: that needs a layer split,
        // which is a different mechanism. Admitting it would fail at load time.
        let mut reqs = TaskRequirements::default();
        reqs.vram_bytes = 30 * 1024 * 1024 * 1024;
        let mut two_cards = NodeCapabilities::default();
        for _ in 0..2 {
            two_cards.gpus.push(mesh_types::GpuResources {
                vendor: "nvidia".into(),
                model: "RTX 4080".into(),
                backend: "cuda".into(),
                device_id: "0".into(),
                utilization_percent: 0.0,
                is_integrated: false,
                hardware_encoders: Vec::new(),
                hardware_decoders: Vec::new(),
                total_vram_bytes: 16 * 1024 * 1024 * 1024,
                available_vram_bytes: 16 * 1024 * 1024 * 1024,
            });
        }
        assert!(!claim_fits(&two_cards, &reqs));
    }

    #[test]
    fn undeclared_requirements_are_admitted_anywhere() {
        // A task that declares nothing must keep running everywhere; the check
        // is a filter, not a new gate.
        let reqs = TaskRequirements::default();
        assert!(claim_fits(&NodeCapabilities::default(), &reqs));
    }

    #[test]
    fn memory_requirements_are_enforced_too() {
        let mut reqs = TaskRequirements::default();
        reqs.memory_bytes = 64 * 1024 * 1024 * 1024;
        let mut caps = NodeCapabilities::default();
        caps.memory.total_bytes = 8 * 1024 * 1024 * 1024;
        caps.memory.available_bytes = 8 * 1024 * 1024 * 1024;
        assert!(!claim_fits(&caps, &reqs));
        caps.memory.available_bytes = 128 * 1024 * 1024 * 1024;
        assert!(claim_fits(&caps, &reqs));
    }

    #[test]
    fn a_busy_machine_still_accepts_small_work() {
        // A single 100% CPU sample used to set free CPU to zero. Eligibility is
        // a hard filter, so the machine then refused even a 0.1-core task until
        // some later heartbeat happened to catch it idle — which is exactly what
        // made placement intermittently fail on a loaded test runner.
        let s = state();
        {
            let mut nodes = s.nodes.write().unwrap();
            let local = nodes.get_mut(&s.local_node_id).unwrap();
            local.capabilities.cpu.logical_cores = 16;
            local.capabilities.cpu.utilization_percent = 100.0;
        }

        let resp = s.submit_task(submit("one small step")).unwrap();
        assert_eq!(
            resp.state, "ASSIGNED",
            "a saturated but capable device must still be offered a small task; \
             coordinator said: {:?}",
            resp.plan_reason
        );

        // The floor is one core, not "everything": a task that genuinely needs
        // more than a single core's worth is still refused while the device is
        // pinned at 100%.
        let big = s
            .submit_task(SubmitTaskRequest {
                requirements: Some(mesh_types::TaskRequirements {
                    cpu_millis: 8_000,
                    ..Default::default()
                }),
                ..submit("eight cores")
            })
            .unwrap();
        assert_eq!(
            big.state, "PENDING",
            "a task needing eight cores must not be placed on a device offering one"
        );
    }

    #[test]
    fn an_idle_machine_offers_its_full_capacity() {
        let s = state();
        {
            let mut nodes = s.nodes.write().unwrap();
            let local = nodes.get_mut(&s.local_node_id).unwrap();
            local.capabilities.cpu.logical_cores = 8;
            local.capabilities.cpu.utilization_percent = 0.0;
        }
        let offered = s
            .candidates()
            .into_iter()
            .find(|c| c.node_id.0 == s.local_node_id)
            .expect("local node is a candidate")
            .available
            .cpu_millis;
        assert_eq!(offered, 8_000);
    }

    #[test]
    fn rejection_returns_the_task_to_the_queue() {
        let s = state();
        let resp = s.submit_task(submit("reject me")).unwrap();
        let a = s.claim_next(&s.local_node_id).expect("claim");

        assert!(!s.reject_assignment("node-stranger", &resp.task_id, "not mine"));

        assert!(s.reject_assignment(&s.local_node_id, &resp.task_id, "out of disk"));
        let t = s.get_task(&resp.task_id).unwrap();
        assert_eq!(t.state, "PENDING");
        assert!(t.assigned_node_id.is_none());
        assert!(t.assigned_node_name.is_none());
        assert_eq!(
            t.plan_reason.as_deref(),
            Some("worker rejected: out of disk")
        );
        assert_eq!(t.fencing_token, a.fencing_token, "rejecting does not fence");

        // The lease and attempt the old claim held are closed, and the rejected
        // node no longer owns the task, so it cannot reject it twice.
        assert_eq!(lease_row(&s, &a.lease_id).0, "released");
        let (attempt_state, ended_at) = attempt_row(&s, &a.attempt_id);
        assert_eq!(attempt_state, "rejected");
        assert!(ended_at.is_some());
        assert!(!s.reject_assignment(&s.local_node_id, &resp.task_id, "again"));
    }

    #[test]
    fn migration_is_idempotent() {
        let dir = std::env::temp_dir().join(format!("mesh-migrate-{}", new_id("t")));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("mesh.db");

        {
            let s = AppState::open(&test_config(), &db_path).unwrap();
            assert_eq!(
                s.store.lock().unwrap().schema_version().unwrap().as_deref(),
                Some("2")
            );
        }
        // Second open replays 001 and 002 over a populated v2 database.
        let s = AppState::open(&test_config(), &db_path).unwrap();
        assert_eq!(
            s.store.lock().unwrap().schema_version().unwrap().as_deref(),
            Some("2")
        );
        drop(s);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn origin_and_admission_survive_restart() {
        let dir = std::env::temp_dir().join(format!("mesh-origin-{}", new_id("t")));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("mesh.db");

        let (task_id, origin) = {
            let s = AppState::open(&test_config(), &db_path).unwrap();
            s.create_network(CreateNetworkRequest {
                room_name: "Origin Test".into(),
                admin_name: None,
                admin_node_id: None,
                network_mode: Some("MULTIPLE".into()),
            })
            .unwrap();
            let worker = s
                .register_node(RegisterNodeRequest {
                    session: None,
                    node_id: None,
                    display_name: "origin-rig".into(),
                    role: Some("WORKER".into()),
                    capabilities: None,
                    public_key: None,
                })
                .unwrap()
                .node_id;

            let resp = s
                .submit_task(SubmitTaskRequest {
                    submitted_by: Some(worker.clone()),
                    admission_decision: Some(AdmissionDecision::offload(
                        "memory",
                        "needs 12 GiB, 3 GiB free after reserves",
                    )),
                    output_paths: Some(vec!["out/model.bin".into()]),
                    ..submit("trained elsewhere")
                })
                .unwrap();
            (resp.task_id, worker)
        };

        let s = AppState::open(&test_config(), &db_path).unwrap();
        let t = s.get_task(&task_id).expect("task reloaded");
        assert_eq!(t.origin_node_id, origin);
        assert_eq!(t.submitted_by, origin);
        assert_eq!(t.output_paths, vec!["out/model.bin".to_string()]);

        let admission = t.admission.expect("admission decision persisted");
        assert_eq!(admission.outcome, mesh_types::AdmissionOutcome::Offload);
        assert_eq!(admission.constraint.as_deref(), Some("memory"));
        assert_eq!(admission.reason, "needs 12 GiB, 3 GiB free after reserves");

        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `{"command": "cmd", "args": [...]}` is refused at submit time. Before
    /// this, the task was queued, assigned and given to a worker, which ran a
    /// bare `cmd` and burned an attempt waiting on stdin until the timeout.
    #[test]
    fn submit_rejects_command_combined_with_args() {
        let s = state();
        let mut req = submit("bad-shape");
        req.payload = Some(json!({"command": "cmd", "args": ["/c", "echo nope"]}));
        let err = s.submit_task(req).expect_err("must be rejected");
        assert!(
            err.to_string().contains("payload.args"),
            "unexpected error: {err}"
        );
        assert_eq!(s.list_tasks().len(), 0, "nothing may be queued");
    }

    /// The two supported shapes must still be accepted.
    #[test]
    fn submit_accepts_both_valid_native_shapes() {
        let s = state();

        let mut program_shape = submit("program-shape");
        program_shape.payload = Some(json!({"program": "cmd", "args": ["/c", "echo ok"]}));
        s.submit_task(program_shape).expect("program + args is valid");

        let mut command_shape = submit("command-shape");
        command_shape.payload = Some(json!({"command": "echo ok"}));
        s.submit_task(command_shape).expect("a bare command is valid");

        // `program` wins and its args are honoured, so a leftover `command`
        // alongside it is not an error.
        let mut both = submit("program-wins");
        both.payload = Some(json!({
            "program": "cmd",
            "args": ["/c", "echo ok"],
            "command": "echo other",
        }));
        s.submit_task(both).expect("program takes precedence");

        assert_eq!(s.list_tasks().len(), 3);
    }

    /// A room's ledger starts at zero: creating the next room must not show the
    /// previous room's tasks, even though their rows are kept (tasks are
    /// referenced by foreign keys, so they are hidden, not deleted).
    #[test]
    fn a_new_room_starts_with_an_empty_ledger() {
        let s = state();
        let create = |name: &str| CreateNetworkRequest {
            room_name: name.into(),
            admin_name: None,
            admin_node_id: None,
            network_mode: Some("MULTIPLE".into()),
        };

        s.create_network(create("First")).unwrap();
        s.submit_task(submit("old work")).unwrap();
        assert_eq!(s.list_tasks().len(), 1);

        s.create_network(create("Second")).unwrap();
        assert_eq!(s.list_tasks().len(), 0, "a new room must not inherit tasks");
        assert_eq!(s.metrics().tasks_total, 0, "counters follow the room too");
        assert_eq!(s.cluster_view().task_count, 0, "the summary follows too");
    }

    /// A device that joins mid-room sees the work submitted from then on, never
    /// the tasks that were already in the ledger when it arrived.
    #[test]
    fn a_device_sees_only_tasks_created_after_it_joined() {
        let s = state();
        s.create_network(CreateNetworkRequest {
            room_name: "Scoped".into(),
            admin_name: None,
            admin_node_id: None,
            network_mode: Some("MULTIPLE".into()),
        })
        .unwrap();

        let early = s.submit_task(submit("before the device joined")).unwrap();
        let early_at = s.get_task(&early.task_id).unwrap().created_at_ms;

        let worker = s
            .register_node(RegisterNodeRequest {
                session: None,
                node_id: None,
                display_name: "late-joiner".into(),
                role: Some("WORKER".into()),
                capabilities: None,
                public_key: None,
            })
            .unwrap()
            .node_id;

        let late = s
            .submit_task(SubmitTaskRequest {
                submitted_by: Some(worker.clone()),
                ..submit("after the device joined")
            })
            .unwrap();

        // Pin the boundary so the assertion does not depend on the clock.
        s.joined_at
            .write()
            .unwrap()
            .insert(worker.clone(), early_at + 1);
        s.tasks
            .write()
            .unwrap()
            .get_mut(&late.task_id)
            .unwrap()
            .created_at_ms = early_at + 2;

        assert_eq!(s.list_tasks().len(), 2, "the host sees the whole room");

        let seen = s.list_tasks_scoped(Some(&worker));
        assert_eq!(seen.len(), 1, "only the task created after the join");
        assert_eq!(seen[0].task_id, late.task_id);
        assert_ne!(seen[0].task_id, early.task_id);
    }

    /// Re-registering after a reconnect must not move a device's watermark
    /// forward, or the work it already could see would disappear.
    #[test]
    fn re_registering_does_not_move_the_join_watermark() {
        let s = state();
        let first = s
            .register_node(RegisterNodeRequest {
                session: None,
                node_id: None,
                display_name: "reconnecting".into(),
                role: Some("WORKER".into()),
                capabilities: None,
                public_key: None,
            })
            .unwrap()
            .node_id;
        let at = s.joined_at_for(&first).expect("join time recorded");

        std::thread::sleep(std::time::Duration::from_millis(5));
        s.register_node(RegisterNodeRequest {
            session: None,
            node_id: Some(first.clone()),
            display_name: "reconnecting".into(),
            role: Some("WORKER".into()),
            capabilities: None,
            public_key: None,
        })
        .unwrap();

        assert_eq!(s.joined_at_for(&first), Some(at));
    }

    /// Work from a replaced room is hidden from every view, so it must not be
    /// placed or handed out either: the origin that submitted it can no longer
    /// see or cancel it, so running it would be invisible work on someone's
    /// device.
    #[test]
    fn a_previous_rooms_task_is_hidden_and_never_placed() {
        let s = state();
        let create = |name: &str| CreateNetworkRequest {
            room_name: name.into(),
            admin_name: None,
            admin_node_id: None,
            network_mode: Some("MULTIPLE".into()),
        };

        s.create_network(create("First")).unwrap();
        let old = s.submit_task(submit("work left behind")).unwrap();

        s.create_network(create("Second")).unwrap();
        assert_eq!(s.list_tasks().len(), 0, "the new room starts at zero");

        // The row survives for its foreign keys. Put it back in the state a task
        // is in when a room is replaced while it is still waiting, and when it
        // would otherwise be re-delivered to the device that already held it.
        {
            let mut tasks = s.tasks.write().unwrap();
            let t = tasks.get_mut(&old.task_id).unwrap();
            t.state = "PENDING".into();
            t.assigned_node_id = None;
            t.input_transfer_state = "none".into();
        }

        assert_eq!(s.schedule_pending(), 0, "hidden work must not be placed");
        assert!(
            s.claim_next(&s.local_node_id).is_none(),
            "hidden work must not be handed out"
        );
        assert_eq!(
            s.get_task(&old.task_id).unwrap().state,
            "PENDING",
            "the hidden row must be left untouched"
        );

        // The filter must not simply refuse everything: the current room's work
        // is still placed.
        let fresh = s.submit_task(submit("current work")).unwrap();
        assert_eq!(s.get_task(&fresh.task_id).unwrap().state, "ASSIGNED");
    }
}
