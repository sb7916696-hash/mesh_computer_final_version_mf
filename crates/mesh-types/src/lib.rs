//! Mesh-Compute shared types.
//!
//! This crate holds the canonical domain model shared by every other crate in
//! the workspace. It deliberately has no I/O, no networking and no storage
//! dependencies so that the scheduling core stays pure and testable.

use serde::{Deserialize, Serialize};
use std::fmt;

pub mod v2;
pub use v2::*;

/// A node identifier (ULID/UUID string).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct NodeId(pub String);

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Cluster identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct ClusterId(pub String);

impl fmt::Display for ClusterId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Task identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct TaskId(pub String);

impl fmt::Display for TaskId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Governance mode for a cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GovernanceMode {
    #[default]
    MasterSlave,
    Democracy,
}

/// Node role in the cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum NodeRole {
    Coordinator,
    Worker,
    Hybrid,
}

/// Trust state of a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrustState {
    Pending,
    Trusted,
    Revoked,
}

/// Node online status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeStatus {
    Offline,
    Online,
    Suspect,
    Unreachable,
}

/// Execution mode selected by the scheduler.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ExecutionMode {
    Local,
    RemoteSingle,
    Distributed,
    RemoteSession,
}

/// Task state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TaskState {
    Pending,
    Assigned,
    Leased,
    Running,
    Completed,
    Failed,
    Cancelled,
    LeaseExpired,
    RecoveryCheck,
    Resumable,
    Reassigning,
}

/// Workload type classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkloadType {
    Native,
    Python,
    Llm,
    DistributedLlm,
    Batch,
    Compilation,
    Render,
    Wasm,
    RemoteSession,
    Gaming,
    Simulation,
    Interactive3D,
    FrameworkServer,
}

/// Execution strategy determined for a workload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionStrategy {
    /// Execute on the user's local device.
    Local,
    /// Execute the complete task on one selected remote device.
    Remote,
    /// Partition a workload using a supported distributed runtime.
    Distributed,
    /// Execute remotely and stream the interactive interface (low-latency video/audio/input).
    InteractiveStreaming,
    /// Combine local and remote work only when the workload adapter supports it.
    Hybrid,
    /// Execute independent jobs across multiple devices.
    OfflineBatch,
    /// Run a server/service remotely with secure port-forwarding back to the local client.
    ServerOffload,
}

/// Priority class.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum PriorityClass {
    Background = 0,
    Batch = 1,
    Normal = 2,
    High = 3,
    Interactive = 4,
    Critical = 5,
}

/// CPU resource description.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CpuResources {
    pub model: String,
    pub vendor: String,
    pub architecture: String,
    pub physical_cores: u32,
    pub logical_cores: u32,
    pub available_millis: u64,
    pub utilization_percent: f32,
}

/// Memory resource description.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct MemoryResources {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub used_bytes: u64,
    pub reserved_bytes: u64,
    pub pressure_percent: f32,
}

/// GPU resource description.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct GpuResources {
    pub vendor: String,
    pub model: String,
    pub device_id: String,
    pub backend: String,
    pub total_vram_bytes: u64,
    pub available_vram_bytes: u64,
    pub utilization_percent: f32,
    pub is_integrated: bool,
    pub hardware_encoders: Vec<String>,
    pub hardware_decoders: Vec<String>,
}

/// Storage resource description.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct StorageResources {
    pub available_bytes: u64,
    pub read_mbps: f32,
    pub write_mbps: f32,
}

/// Network resource description.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct NetworkResources {
    pub interface_type: String,
    pub link_speed_mbps: u32,
    pub rtt_ms: f32,
    pub packet_loss_percent: f32,
    pub estimated_throughput_mbps: f32,
}

/// Platform description.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PlatformInfo {
    pub os_name: String,
    pub os_version: String,
    pub architecture: String,
    pub hostname: String,
}

/// Power state reported by a node's agent.
///
/// `source` names where the values came from (`"windows-cim"`, `"linux-sysfs"`,
/// `"macos-pmset"`). A node that cannot read its power state reports `None`
/// rather than a guessed value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PowerState {
    pub on_battery: bool,
    pub charging: bool,
    pub battery_percent: Option<f32>,
    pub seconds_remaining: Option<u64>,
    pub source: String,
}

/// Thermal state reported by a node's agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ThermalState {
    pub max_temp_c: Option<f32>,
    /// True when the platform says the CPU/GPU is currently throttling.
    pub throttled: bool,
    pub source: String,
}

/// Full node capability report.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct NodeCapabilities {
    pub cpu: CpuResources,
    pub memory: MemoryResources,
    pub gpus: Vec<GpuResources>,
    pub storage: StorageResources,
    pub network: NetworkResources,
    pub platform: PlatformInfo,
    pub runtimes: Vec<String>,
    /// `host:port` of this node's llama.cpp RPC device, when one is running.
    ///
    /// The device is what makes a layer split executable: `llama-server --rpc`
    /// on another node assigns model layers to it. Absent means the node offers
    /// no split target, which is also what an older build reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rpc_endpoint: Option<String>,
    /// `None` when the agent cannot measure it. Never a fabricated value.
    pub power: Option<PowerState>,
    /// `None` when the agent cannot measure it. Never a fabricated value.
    pub thermal: Option<ThermalState>,
}

/// Policy an origin applies before running a workload on its own hardware.
///
/// Reserves are absolute guarantees kept free for the person using the machine;
/// they are deliberately expressed as reserves rather than "use 75%", because
/// what matters is that a browser tab or a video call still has memory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AdmissionPolicy {
    /// CPU kept free for interactive use, as a percentage of all cores.
    pub reserve_cpu_percent: f32,
    pub reserve_memory_bytes: u64,
    pub reserve_vram_bytes: u64,
    pub reserve_storage_bytes: u64,
    /// Workloads this origin may run on itself at the same time.
    pub max_concurrent_tasks: u32,
    /// Minimum predicted improvement (0.15 = 15%) to offload a task that could
    /// have run locally. Ignored when local execution is impossible.
    pub min_speedup: f32,
    pub min_battery_percent: f32,
    pub allow_on_battery: bool,
    pub max_thermal_c: f32,
    pub allow_when_throttled: bool,
}

impl Default for AdmissionPolicy {
    fn default() -> Self {
        Self {
            reserve_cpu_percent: 25.0,
            reserve_memory_bytes: 2 * 1024 * 1024 * 1024,
            reserve_vram_bytes: 512 * 1024 * 1024,
            reserve_storage_bytes: 5 * 1024 * 1024 * 1024,
            max_concurrent_tasks: 4,
            min_speedup: 0.15,
            min_battery_percent: 30.0,
            allow_on_battery: true,
            max_thermal_c: 85.0,
            allow_when_throttled: false,
        }
    }
}

/// Policy a worker applies before accepting *someone else's* workload.
///
/// Stricter than [`AdmissionPolicy`]: a donor must not degrade its owner's
/// machine to help another one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DonationPolicy {
    pub enabled: bool,
    pub reserve_cpu_percent: f32,
    pub reserve_memory_bytes: u64,
    pub max_concurrent_tasks: u32,
    pub min_battery_percent: f32,
    pub allow_on_battery: bool,
    pub max_thermal_c: f32,
    pub allow_when_throttled: bool,
}

impl Default for DonationPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            reserve_cpu_percent: 40.0,
            reserve_memory_bytes: 2 * 1024 * 1024 * 1024,
            max_concurrent_tasks: 4,
            // Matches `AdmissionPolicy`, so the battery floor a user sets in the
            // UI is the floor the donation gate actually applies. A higher
            // default here made "allow on battery" a no-op on ordinary laptops.
            min_battery_percent: 30.0,
            // Laptops are the normal case. A donor that refuses work the moment
            // it is unplugged makes a two-laptop room silently useless; the
            // battery floor above still protects its owner.
            allow_on_battery: true,
            max_thermal_c: 80.0,
            allow_when_throttled: false,
        }
    }
}

/// What the origin decided to do with a workload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdmissionOutcome {
    /// Fits, has headroom, and is not worth moving (PASS).
    RunLocal,
    /// Can run on this device with reduced quality, lower resolution, CPU fallback, or limitations.
    Conditional,
    /// Cannot run safely here, or is predicted to finish materially faster elsewhere.
    Offload,
    /// Could run later; the caller may wait rather than move the work.
    Wait,
    /// This build can never execute the workload (FAIL).
    Refuse,
}

/// Result of a local admission decision, kept with the task so the reason is
/// auditable after the fact.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdmissionDecision {
    pub outcome: AdmissionOutcome,
    /// Human-readable sentence shown in the dashboard and the notification.
    pub reason: String,
    /// The single resource or policy that decided it (`memory`, `thermal`, ...).
    pub constraint: Option<String>,
    pub predicted_speedup: Option<f32>,
    pub estimated_local_ms: Option<u64>,
    /// Limitations applied when outcome is Conditional (e.g. "Reduced to 720p 30fps", "CPU fallback").
    pub limitations: Option<String>,
    /// Recommended execution strategy for this task.
    pub execution_strategy: Option<ExecutionStrategy>,
}

impl AdmissionDecision {
    pub fn local(reason: impl Into<String>) -> Self {
        Self {
            outcome: AdmissionOutcome::RunLocal,
            reason: reason.into(),
            constraint: None,
            predicted_speedup: None,
            estimated_local_ms: None,
            limitations: None,
            execution_strategy: Some(ExecutionStrategy::Local),
        }
    }

    pub fn pass(reason: impl Into<String>) -> Self {
        Self::local(reason)
    }

    pub fn conditional(limitations: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            outcome: AdmissionOutcome::Conditional,
            reason: reason.into(),
            constraint: None,
            predicted_speedup: None,
            estimated_local_ms: None,
            limitations: Some(limitations.into()),
            execution_strategy: Some(ExecutionStrategy::Local),
        }
    }

    pub fn offload(constraint: &str, reason: impl Into<String>) -> Self {
        Self {
            outcome: AdmissionOutcome::Offload,
            reason: reason.into(),
            constraint: Some(constraint.to_string()),
            predicted_speedup: None,
            estimated_local_ms: None,
            limitations: None,
            execution_strategy: Some(ExecutionStrategy::Remote),
        }
    }

    pub fn refuse(reason: impl Into<String>) -> Self {
        Self {
            outcome: AdmissionOutcome::Refuse,
            reason: reason.into(),
            constraint: None,
            predicted_speedup: None,
            estimated_local_ms: None,
            limitations: None,
            execution_strategy: None,
        }
    }

    pub fn fail(reason: impl Into<String>) -> Self {
        Self::refuse(reason)
    }
}

/// A multi-dimensional resource vector used by the scheduler.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default)]
pub struct ResourceVector {
    pub cpu_millis: u64,
    pub memory_bytes: u64,
    pub vram_bytes: u64,
    pub storage_bytes: u64,
}

impl ResourceVector {
    pub fn zero() -> Self {
        Self::default()
    }

    pub fn fits_in(&self, available: &ResourceVector) -> bool {
        self.cpu_millis <= available.cpu_millis
            && self.memory_bytes <= available.memory_bytes
            && self.vram_bytes <= available.vram_bytes
            && self.storage_bytes <= available.storage_bytes
    }
}

/// Task requirements.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TaskRequirements {
    pub cpu_millis: u64,
    pub memory_bytes: u64,
    pub vram_bytes: u64,
    pub storage_bytes: u64,
    pub gpu_required: bool,
    pub gpu_backend: Option<String>,
    pub os_requirements: Vec<String>,
    pub arch_requirements: Vec<String>,
    pub runtime_id: Option<String>,
    pub timeout_ms: Option<u64>,
}

/// A task profile used by the scheduler.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskProfile {
    pub task_id: TaskId,
    pub cluster_id: ClusterId,
    pub submitter_node_id: NodeId,
    pub workload_type: WorkloadType,
    pub priority: PriorityClass,
    pub requirements: TaskRequirements,
    pub estimated_local_ms: Option<u64>,
    pub estimated_remote_ms: Option<u64>,
    pub deadline_ms: Option<u64>,
    pub max_retries: u32,
    pub idempotency_key: Option<String>,
    pub created_at_ms: i64,
}

/// Node candidate for scheduling.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeCandidate {
    pub node_id: NodeId,
    pub capabilities: NodeCapabilities,
    pub available: ResourceVector,
    pub queue_depth: u32,
    pub rtt_ms: f32,
    pub throughput_mbps: f32,
    pub trust_state: TrustState,
    pub status: NodeStatus,
}

/// Scheduling context.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SchedulingContext {
    pub now_ms: i64,
    pub governance_mode: GovernanceMode,
    pub algorithm_version: String,
}

/// Eligibility result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EligibilityResult {
    pub eligible: bool,
    pub reasons: Vec<String>,
}

impl EligibilityResult {
    pub fn eligible() -> Self {
        Self {
            eligible: true,
            reasons: vec![],
        }
    }

    pub fn ineligible(reason: impl Into<String>) -> Self {
        Self {
            eligible: false,
            reasons: vec![reason.into()],
        }
    }
}

/// Completion estimate.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletionEstimate {
    pub queue_wait_ms: u64,
    pub startup_ms: u64,
    pub input_transfer_ms: u64,
    pub compute_ms: u64,
    pub output_transfer_ms: u64,
    pub total_ms: u64,
    pub confidence: f32,
}

impl CompletionEstimate {
    pub fn sum(&self) -> u64 {
        self.queue_wait_ms
            + self.startup_ms
            + self.input_transfer_ms
            + self.compute_ms
            + self.output_transfer_ms
    }
}

/// Execution plan selected by the scheduler.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionPlan {
    pub strategy: ExecutionMode,
    pub selected_node: Option<NodeId>,
    pub estimated_completion_ms: u64,
    pub confidence: f32,
    pub reason: String,
    pub candidate_scores: Vec<(NodeId, u64)>,
}

/// Scheduling error.
#[derive(Debug, thiserror::Error)]
pub enum SchedulingError {
    #[error("no eligible workers: {0}")]
    NoEligibleWorkers(String),
    #[error("unschedulable: {0}")]
    Unschedulable(String),
    #[error("invalid input: {0}")]
    InvalidInput(String),
}

/// Failure suspicion level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FailureSuspicion {
    Healthy,
    Suspect,
    Unreachable,
}

/// Heartbeat observation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeartbeatObservation {
    pub node_id: NodeId,
    pub received_at_ms: i64,
    pub rtt_ms: f32,
    pub jitter_ms: f32,
}

/// Fencing token (monotonic).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FencingToken(pub u64);

/// Lease state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LeaseState {
    Issued,
    Active,
    Renewed,
    Expired,
    Released,
}

/// Why a job ended when the device running it went away.
pub const DEVICE_LEFT: &str = "the other laptop left before the job finished";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_vector_fits() {
        let task = ResourceVector {
            cpu_millis: 1000,
            memory_bytes: 1024,
            vram_bytes: 0,
            storage_bytes: 0,
        };
        let avail = ResourceVector {
            cpu_millis: 2000,
            memory_bytes: 2048,
            vram_bytes: 0,
            storage_bytes: 0,
        };
        assert!(task.fits_in(&avail));
        assert!(!avail.fits_in(&task));
    }

    #[test]
    fn completion_estimate_sum() {
        let e = CompletionEstimate {
            queue_wait_ms: 10,
            startup_ms: 20,
            input_transfer_ms: 30,
            compute_ms: 40,
            output_transfer_ms: 50,
            total_ms: 150,
            confidence: 0.9,
        };
        assert_eq!(e.sum(), 150);
    }

    #[test]
    fn admission_policy_defaults_keep_headroom() {
        let p = AdmissionPolicy::default();
        assert!(p.reserve_memory_bytes >= 1024 * 1024 * 1024);
        assert!(p.min_speedup > 0.0 && p.min_speedup < 1.0);
        // Several small programs at once, or one long one would block the rest.
        assert_eq!(p.max_concurrent_tasks, 4);
        // A donor is stricter than an origin.
        let d = DonationPolicy::default();
        assert!(d.reserve_cpu_percent >= p.reserve_cpu_percent);
        // Donating on battery is allowed by default, above the floor.
        assert!(d.allow_on_battery);
        assert!(d.min_battery_percent >= 20.0);
    }

    #[test]
    fn capabilities_default_has_no_invented_power_or_thermal() {
        let caps = NodeCapabilities::default();
        assert!(caps.power.is_none());
        assert!(caps.thermal.is_none());
    }

    #[test]
    fn admission_decision_round_trips() {
        let d = AdmissionDecision::offload("memory", "needs 12 GiB, 3 GiB free after reserves");
        let json = serde_json::to_string(&d).unwrap();
        assert!(json.contains("\"offload\""));
        let back: AdmissionDecision = serde_json::from_str(&json).unwrap();
        assert_eq!(back.outcome, AdmissionOutcome::Offload);
        assert_eq!(back.constraint.as_deref(), Some("memory"));
    }

    #[test]
    fn old_capability_json_still_deserialises() {
        // A coordinator written before power/thermal existed must keep reading
        // node reports from agents that do have them, and vice versa.
        let json = r#"{"cpu":{"logical_cores":8},"runtimes":["native"]}"#;
        let caps: NodeCapabilities = serde_json::from_str(json).unwrap();
        assert_eq!(caps.cpu.logical_cores, 8);
        assert!(caps.power.is_none());
    }
}
