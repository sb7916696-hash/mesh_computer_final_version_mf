//! Canonical v2 domain types (Appendix B, Section 7, Section 13.5).
//!
//! Pure, deterministic, I/O-free data definitions shared by all v2 crates.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{NodeId, TaskId};

pub type RoomId = String;
pub type LeaseId = String;
pub type DigestHex = String;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Arch {
    #[default]
    X86_64,
    Arm64,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "UPPERCASE")]
pub enum TaskClass {
    /// Restartable batch: scripts, CLI tools, compilers, tests.
    #[default]
    A1,
    /// Chunkable: ffmpeg, Blender, builds, Python map, test shards.
    A2,
    /// Model serving / LLM requests (Ollama, OpenAI-compatible, llama.cpp RPC).
    B,
    /// Interactive GPU/GUI streamed via Sunshine/Apollo + Moonlight.
    C,
    /// Pinned local-only (OS, security, anti-cheat by default, device-bound).
    D,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PlannerKind {
    #[default]
    GenericShard,
    Ffmpeg,
    Blender,
    Build,
    PythonMap,
    TestShard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Restartability {
    #[default]
    Restartable,
    Chunkable(PlannerKind),
    AppCheckpoint,
    StreamOnly,
    Pinned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DecisionAction {
    #[default]
    Local,
    Remote,
    Chunk,
    Gateway,
    Stream,
    Relief,
    Deny,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ContributionMode {
    #[default]
    IdleOnly,
    Always,
    Scheduled,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Sensitivity {
    LocalOnly,
    #[default]
    RoomTrusted,
    AnyMember,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LinkType {
    Wired,
    Wifi5Ghz,
    Wifi24Ghz,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CpuAd {
    pub logical_cores: u32,
    pub utility_percent: f32,
    pub perf_percent_of_max: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MemAd {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub commit_used_bytes: u64,
    pub commit_limit_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct GpuAd {
    pub luid: String,
    pub name: String,
    pub vram_total_bytes: u64,
    pub vram_used_bytes: u64,
    pub engine_util_percent: f32,
    pub encoders: Vec<String>,
    pub compute_capability: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DiskAd {
    pub cas_free_bytes: u64,
    pub queue_length: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PeerLinkStat {
    pub peer_id: NodeId,
    pub rtt_ms: f32,
    pub bandwidth_bps: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct NetAd {
    pub link_type: LinkType,
    pub wifi_band_ghz: Option<f32>,
    pub peer_links: Vec<PeerLinkStat>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PowerAd {
    pub on_battery: bool,
    pub plan: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OwnerAd {
    pub idle_secs: u64,
    pub fullscreen: bool,
    pub locked: bool,
    pub contribution_mode: ContributionMode,
    pub allow_stream_sessions: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Capability {
    pub name: String,
    pub version: String,
    pub hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BloomSummary {
    pub bitset: Vec<u64>,
    pub num_hashes: u8,
}

impl BloomSummary {
    pub fn might_contain_hex(&self, digest_hex: &str) -> bool {
        if self.bitset.is_empty() {
            return false;
        }
        let bits = self.bitset.len() * 64;
        let b = digest_hex.as_bytes();
        let h1 = b.iter().fold(0xcbf29ce484222325u64, |acc, &x| {
            (acc ^ x as u64).wrapping_mul(0x100000001b3)
        });
        let h2 = b.iter().rev().fold(0x9e3779b97f4a7c15u64, |acc, &x| {
            acc.rotate_left(7) ^ (x as u64).wrapping_mul(0x517cc1b727220a95)
        });
        for k in 0..self.num_hashes.max(1) {
            let idx = (h1.wrapping_add((k as u64).wrapping_mul(h2)) as usize) % bits;
            if (self.bitset[idx / 64] & (1u64 << (idx % 64))) == 0 {
                return false;
            }
        }
        true
    }

    pub fn insert_hex(&mut self, digest_hex: &str) {
        if self.bitset.is_empty() {
            self.bitset.resize(16, 0);
            self.num_hashes = 3;
        }
        let bits = self.bitset.len() * 64;
        let b = digest_hex.as_bytes();
        let h1 = b.iter().fold(0xcbf29ce484222325u64, |acc, &x| {
            (acc ^ x as u64).wrapping_mul(0x100000001b3)
        });
        let h2 = b.iter().rev().fold(0x9e3779b97f4a7c15u64, |acc, &x| {
            acc.rotate_left(7) ^ (x as u64).wrapping_mul(0x517cc1b727220a95)
        });
        for k in 0..self.num_hashes.max(1) {
            let idx = (h1.wrapping_add((k as u64).wrapping_mul(h2)) as usize) % bits;
            self.bitset[idx / 64] |= 1u64 << (idx % 64);
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpeedFactors {
    pub a1: f32,
    pub a2: f32,
    pub b: f32,
    pub c: f32,
}

impl Default for SpeedFactors {
    fn default() -> Self {
        Self {
            a1: 1.0,
            a2: 1.0,
            b: 1.0,
            c: 1.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reserves {
    pub cpu_busy_threshold_percent: f32,
    pub reserve_memory_bytes: u64,
    pub reserve_vram_bytes: u64,
    pub adaptive: bool,
}

impl Default for Reserves {
    fn default() -> Self {
        Self {
            cpu_busy_threshold_percent: 85.0,
            reserve_memory_bytes: 10 * 1024 * 1024 * 1024,
            reserve_vram_bytes: 8 * 1024 * 1024 * 1024,
            adaptive: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct NodeAd {
    pub node_id: NodeId,
    pub room_id: RoomId,
    pub os_build: u32,
    pub arch: Arch,
    pub cpu: CpuAd,
    pub mem: MemAd,
    pub gpus: Vec<GpuAd>,
    pub disk: DiskAd,
    pub net: NetAd,
    pub power: PowerAd,
    pub owner: OwnerAd,
    pub capabilities: Vec<Capability>,
    pub cas_summary: BloomSummary,
    pub speed: SpeedFactors,
    pub reserves: Reserves,
    pub seq: u64,
    pub ts_mono: u64,
    pub online: bool,
    pub trusted: bool,
    pub quarantined: bool,
    pub reliability: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReasonCode {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TimeBreakdown {
    pub wait_ms: u64,
    pub stage_ms: u64,
    pub compute_ms: u64,
    pub return_ms: u64,
    pub total_ms: u64,
    pub local_total_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Decision {
    pub action: DecisionAction,
    pub targets: Vec<NodeId>,
    pub reasons: Vec<ReasonCode>,
    pub predicted: TimeBreakdown,
    pub scores: Vec<(NodeId, f32)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct V2Lease {
    pub task_id: TaskId,
    pub node: NodeId,
    pub lease_id: LeaseId,
    pub fencing_token: u64,
    pub expires_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PathMapRule {
    pub from_prefix: String,
    pub to_prefix: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CommandSpec {
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: String,
    pub path_map: Vec<PathMapRule>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct GpuReq {
    pub min_vram_bytes: u64,
    pub preferred_vendor: Option<String>,
    pub require_hw_encoder: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PlatformReq {
    pub os_build_min: Option<u32>,
    pub os_build_max: Option<u32>,
    pub arch: Arch,
    pub runtimes_required: Vec<String>,
    pub gpu: Option<GpuReq>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ResourceRequest {
    pub cpu_cores: f32,
    pub mem_bytes: u64,
    pub commit_bytes: u64,
    pub vram_bytes: u64,
    pub gpu_time_share: f32,
    pub disk_bytes: u64,
    pub net_bps: u64,
    pub wall_hint_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TaskPolicySpec {
    pub allow_remote: bool,
    pub allow_stream: bool,
    pub sensitivity: Sensitivity,
    pub require_nodes: Vec<NodeId>,
    pub avoid_nodes: Vec<NodeId>,
    pub deadline_ms: Option<u64>,
    pub allow_queue: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum OutputMode {
    Declared(Vec<String>),
    CaptureWrites { cwd: String },
}

impl Default for OutputMode {
    fn default() -> Self {
        Self::Declared(Vec::new())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TaskPriorityTier {
    Interactive = 3,
    #[default]
    Normal = 2,
    Batch = 1,
    Scavenger = 0,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TaskSpec {
    pub task_id: TaskId,
    pub attempt: u32,
    pub origin_node_id: NodeId,
    pub submitted_by: String,
    pub idempotency_key: String,
    pub command: CommandSpec,
    pub input_root: DigestHex,
    pub tool_closure: Option<DigestHex>,
    pub platform: PlatformReq,
    pub resources: ResourceRequest,
    pub class: TaskClass,
    pub restartability: Restartability,
    pub priority: TaskPriorityTier,
    pub policy: TaskPolicySpec,
    pub outputs: OutputMode,
    pub timeout_ms: u64,
    pub progress_extractor: Option<String>,
    pub action_cache_opt_in: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoOffloadSettings {
    pub enabled: bool,
    pub mode: String,
    pub watch: bool,
    pub ifeo_auto: bool,
    pub launch_window_ms: u64,
    pub advanced_overrides: Vec<String>,
}

impl Default for AutoOffloadSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: "zero_config".into(),
            watch: true,
            ifeo_auto: true,
            launch_window_ms: 3000,
            advanced_overrides: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionSettings {
    pub gain_min_seconds: u64,
    pub gain_min_fraction: f32,
    pub short_task_cutoff_s: u64,
    pub freeze_budget_ms: u64,
    pub freeze_cap_ms: u64,
    pub deadman_ms: u64,
}

impl Default for DecisionSettings {
    fn default() -> Self {
        Self {
            gain_min_seconds: 3,
            gain_min_fraction: 0.2,
            short_task_cutoff_s: 5,
            freeze_budget_ms: 100,
            freeze_cap_ms: 250,
            deadman_ms: 2000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContributionSettings {
    pub mode: ContributionMode,
    pub max_cpu_percent: f32,
    pub max_ram_bytes: u64,
    pub max_vram_bytes: u64,
    pub allow_on_battery: bool,
    pub allow_stream_sessions: bool,
}

impl Default for ContributionSettings {
    fn default() -> Self {
        Self {
            mode: ContributionMode::IdleOnly,
            max_cpu_percent: 70.0,
            max_ram_bytes: 0,
            max_vram_bytes: 0,
            allow_on_battery: false,
            allow_stream_sessions: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmSettings {
    pub gateway_enabled: bool,
    pub gateway_port: u16,
    pub warm_minutes: u32,
    pub min_split_link_mbps: u32,
}

impl Default for LlmSettings {
    fn default() -> Self {
        Self {
            gateway_enabled: false,
            gateway_port: 0,
            warm_minutes: 10,
            min_split_link_mbps: 300,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ExclusionsSettings {
    pub extra: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CasSettings {
    pub quota_bytes: u64,
    pub pin_models: bool,
}

impl Default for CasSettings {
    fn default() -> Self {
        Self {
            quota_bytes: 20 * 1024 * 1024 * 1024,
            pin_models: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SafetySettings {
    pub crash_loop_disable: bool,
    pub fail_open: bool,
}

impl Default for SafetySettings {
    fn default() -> Self {
        Self {
            crash_loop_disable: true,
            fail_open: true,
        }
    }
}
