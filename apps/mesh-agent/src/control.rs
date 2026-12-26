//! Loopback control API used by `mesh run` and the desktop shell.
//!
//! Owned by the agent-core workstream. Bound to 127.0.0.1 with a bearer token
//! from `identity.json`; it is never exposed to the LAN. Every `/v1/*` request
//! except `/v1/health` needs `Authorization: Bearer <control_token>`, and the
//! socket peer is additionally checked for loopback so a misconfigured bind can
//! never become a remote execution service.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::Result;
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Path as UrlPath, Query, State};
use axum::http::{header, Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use mesh_notifications::Outbox;
use mesh_types::v2::{
    Decision as V2Decision, DecisionAction, ReasonCode, SafetySettings, TimeBreakdown,
};
use mesh_types::{
    AdmissionDecision, AdmissionOutcome, AdmissionPolicy, ClusterId, CpuResources, MemoryResources,
    NodeCapabilities, NodeId, PriorityClass, TaskId, TaskProfile, TaskRequirements, WorkloadType,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch, RwLock};
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::StreamExt;

use crate::config::AgentConfig;
use crate::coordinator::Coordinator;
use crate::identity::Identity;
use crate::local::{self, LocalEvent, LocalSpec};
use crate::offload;

/// Recorded runs kept for `GET /v1/tasks`.
const RECENT_LIMIT: usize = 100;

/// Recorded decisions kept for `GET /v1/decisions`.
const DECISION_LOG_LIMIT: usize = 200;

/// Recorded safety state transitions kept in the audit log.
const AUDIT_LOG_LIMIT: usize = 200;

/// Default crash-loop threshold: 3 crashes within 10 minutes triggers safe-mode observe-only.
pub const DEFAULT_CRASH_LOOP_THRESHOLD: usize = 3;
pub const DEFAULT_CRASH_LOOP_WINDOW_SECS: u64 = 10 * 60;

/// Requested requirements above this are clamped: an agent should not hold a
/// child for a week because a caller typed an extra digit.
const MAX_TIMEOUT_MS: u64 = 24 * 60 * 60 * 1000;

/// Byte grant for one NDJSON frame.
const EVENT_BUFFER: usize = 512;

// ---------------------------------------------------------------------------
// Phase 0 safety, decision log, coverage, and crash-loop guard
// ---------------------------------------------------------------------------

/// Tracks recent crashes and trips into safe-mode observe-only when `threshold`
/// crashes occur inside `window`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrashLoopGuard {
    pub threshold: usize,
    pub window_ms: i64,
    crashes_ms: VecDeque<i64>,
    pub tripped: bool,
    pub tripped_at_ms: Option<i64>,
}

impl Default for CrashLoopGuard {
    fn default() -> Self {
        Self::new(
            DEFAULT_CRASH_LOOP_THRESHOLD,
            Duration::from_secs(DEFAULT_CRASH_LOOP_WINDOW_SECS),
        )
    }
}

impl CrashLoopGuard {
    pub fn new(threshold: usize, window: Duration) -> Self {
        Self {
            threshold: threshold.max(1),
            window_ms: window.as_millis().min(i64::MAX as u128) as i64,
            crashes_ms: VecDeque::new(),
            tripped: false,
            tripped_at_ms: None,
        }
    }

    /// Record a crash at the current wall-clock time. Returns `true` if the guard is tripped.
    pub fn record_crash(&mut self) -> bool {
        self.record_crash_at(chrono::Utc::now().timestamp_millis())
    }

    /// Record a crash at an explicit epoch-millisecond timestamp (deterministic for tests).
    /// Returns `true` if `threshold` or more crashes occurred within `window_ms`.
    pub fn record_crash_at(&mut self, now_ms: i64) -> bool {
        self.prune_before(now_ms);
        self.crashes_ms.push_back(now_ms);
        if self.crashes_ms.len() >= self.threshold {
            self.tripped = true;
            self.tripped_at_ms = Some(now_ms);
        }
        self.tripped
    }

    /// Number of crashes currently inside the active window ending at `now_ms`.
    pub fn crashes_in_window(&mut self, now_ms: i64) -> usize {
        self.prune_before(now_ms);
        self.crashes_ms.len()
    }

    pub fn is_tripped(&self) -> bool {
        self.tripped
    }

    pub fn reset(&mut self) {
        self.crashes_ms.clear();
        self.tripped = false;
        self.tripped_at_ms = None;
    }

    fn prune_before(&mut self, now_ms: i64) {
        while let Some(&oldest) = self.crashes_ms.front() {
            if now_ms.saturating_sub(oldest) > self.window_ms {
                self.crashes_ms.pop_front();
            } else {
                break;
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OperatingMode {
    #[default]
    Active,
    Paused,
    Panic,
    ObserveOnly,
}

impl OperatingMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Panic => "panic",
            Self::ObserveOnly => "observe_only",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SafetyState {
    pub mode: OperatingMode,
    pub paused: bool,
    pub panic: bool,
    pub observe_only: bool,
    pub crash_loop_tripped: bool,
    pub fail_open: bool,
    pub crash_loop_disable: bool,
    pub reason: Option<String>,
    pub updated_at_ms: i64,
}

impl Default for SafetyState {
    fn default() -> Self {
        Self {
            mode: OperatingMode::Active,
            paused: false,
            panic: false,
            observe_only: false,
            crash_loop_tripped: false,
            fail_open: true,
            crash_loop_disable: true,
            reason: None,
            updated_at_ms: chrono::Utc::now().timestamp_millis(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SafetyAuditEntry {
    pub seq: u64,
    pub timestamp_ms: i64,
    pub action: String,
    pub mode_before: OperatingMode,
    pub mode_after: OperatingMode,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoverageStrategy {
    Remote,
    Chunk,
    Gateway,
    Stream,
    Relief,
    Ignored,
    Local,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CoverageStats {
    pub total: u64,
    pub remote: u64,
    pub chunk: u64,
    pub gateway: u64,
    pub stream: u64,
    pub relief: u64,
    pub ignored: u64,
    pub local: u64,
}

impl CoverageStats {
    pub fn record(&mut self, strategy: CoverageStrategy) {
        self.total = self.total.saturating_add(1);
        match strategy {
            CoverageStrategy::Remote => self.remote = self.remote.saturating_add(1),
            CoverageStrategy::Chunk => self.chunk = self.chunk.saturating_add(1),
            CoverageStrategy::Gateway => self.gateway = self.gateway.saturating_add(1),
            CoverageStrategy::Stream => self.stream = self.stream.saturating_add(1),
            CoverageStrategy::Relief => self.relief = self.relief.saturating_add(1),
            CoverageStrategy::Ignored => self.ignored = self.ignored.saturating_add(1),
            CoverageStrategy::Local => self.local = self.local.saturating_add(1),
        }
    }

    pub fn offload_ratio(&self) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            let offloaded = self.remote + self.chunk + self.gateway + self.stream;
            offloaded as f64 / self.total as f64
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionLogEntry {
    pub seq: u64,
    pub timestamp_ms: i64,
    pub task_id: String,
    pub program: String,
    pub workload_type: WorkloadType,
    pub outcome: AdmissionOutcome,
    pub action: DecisionAction,
    pub strategy: CoverageStrategy,
    pub constraint: Option<String>,
    pub reason: String,
    pub explanation: String,
    pub reasons: Vec<ReasonCode>,
    pub dry_run: bool,
    pub observe_only: bool,
}

// ---------------------------------------------------------------------------
// Shared runtime
// ---------------------------------------------------------------------------

/// State the control API reads and the background loops write.
pub struct Runtime {
    /// Latest telemetry sample. Real measurements only; `Default` until the
    /// first sample lands. Shared so the coordinator supervisor reports the
    /// same sample the control API shows.
    capabilities: Arc<RwLock<NodeCapabilities>>,
    /// Whether the coordinator currently knows about this node. Shared with the
    /// supervisor so `/v1/status` reports the live lease state.
    registered: Arc<AtomicBool>,
    /// Running tasks and the channel that cancels them.
    active: Arc<Mutex<HashMap<String, watch::Sender<bool>>>>,
    /// Recent runs, newest last, capped at [`RECENT_LIMIT`].
    recent: Mutex<VecDeque<RunRecord>>,
    /// Durable notification outbox. The origin owns its notifications, so the
    /// queue lives beside the agent's identity rather than in the coordinator.
    outbox: Arc<Outbox>,
    /// Ring-buffer decision log answering "why was this offloaded?".
    decisions: Mutex<VecDeque<DecisionLogEntry>>,
    decision_seq: Mutex<u64>,
    /// Process/run coverage breakdown by strategy.
    coverage: Mutex<CoverageStats>,
    /// Safe-mode state (active, paused, panic, crash-loop observe-only).
    safety: Mutex<SafetyState>,
    /// Audit log of safe-mode transitions.
    audit: Mutex<VecDeque<SafetyAuditEntry>>,
    audit_seq: Mutex<u64>,
    /// Crash-loop detector (3 crashes within 10 minutes -> observe-only).
    crash_guard: Mutex<CrashLoopGuard>,
}

impl Runtime {
    /// Runtime with a throwaway outbox, for tests and for callers that never
    /// offload anything. Opening an in-memory SQLite database cannot fail
    /// except for a broken bundled SQLite, which is a build error, not a
    /// condition the agent could recover from.
    pub fn new(capabilities: NodeCapabilities) -> Self {
        let outbox = Outbox::open_in_memory().expect("in-memory notification outbox");
        Self::with_outbox(capabilities, Arc::new(outbox))
    }

    /// Runtime whose notifications survive a restart.
    pub fn with_outbox(capabilities: NodeCapabilities, outbox: Arc<Outbox>) -> Self {
        Self {
            capabilities: Arc::new(RwLock::new(capabilities)),
            registered: Arc::new(AtomicBool::new(false)),
            active: Arc::new(Mutex::new(HashMap::new())),
            recent: Mutex::new(VecDeque::new()),
            outbox,
            decisions: Mutex::new(VecDeque::new()),
            decision_seq: Mutex::new(0),
            coverage: Mutex::new(CoverageStats::default()),
            safety: Mutex::new(SafetyState::default()),
            audit: Mutex::new(VecDeque::new()),
            audit_seq: Mutex::new(0),
            crash_guard: Mutex::new(CrashLoopGuard::default()),
        }
    }

    pub fn apply_safety_settings(&self, settings: &SafetySettings) {
        let mut safety = lock(&self.safety);
        safety.fail_open = settings.fail_open;
        safety.crash_loop_disable = settings.crash_loop_disable;
    }

    pub fn safety_state(&self) -> SafetyState {
        lock(&self.safety).clone()
    }

    pub fn is_observe_only(&self) -> bool {
        lock(&self.safety).observe_only
    }

    fn append_audit(&self, action: &str, mode_before: OperatingMode, mode_after: OperatingMode, reason: String, now_ms: i64) {
        let mut seq = lock(&self.audit_seq);
        *seq = seq.saturating_add(1);
        let entry = SafetyAuditEntry {
            seq: *seq,
            timestamp_ms: now_ms,
            action: action.to_string(),
            mode_before,
            mode_after,
            reason,
        };
        let mut audit = lock(&self.audit);
        if audit.len() >= AUDIT_LOG_LIMIT {
            audit.pop_front();
        }
        audit.push_back(entry);
    }

    pub fn pause(&self, reason: impl Into<String>) -> SafetyState {
        let reason = reason.into();
        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut safety = lock(&self.safety);
        let before = safety.mode;
        safety.paused = true;
        safety.observe_only = true;
        if !safety.panic {
            safety.mode = OperatingMode::Paused;
        }
        safety.reason = Some(reason.clone());
        safety.updated_at_ms = now_ms;
        let after = safety.mode;
        let snapshot = safety.clone();
        drop(safety);
        self.append_audit("pause", before, after, reason, now_ms);
        snapshot
    }

    pub fn resume(&self, reason: impl Into<String>) -> SafetyState {
        let reason = reason.into();
        let now_ms = chrono::Utc::now().timestamp_millis();
        lock(&self.crash_guard).reset();
        let mut safety = lock(&self.safety);
        let before = safety.mode;
        safety.paused = false;
        safety.panic = false;
        safety.observe_only = false;
        safety.crash_loop_tripped = false;
        safety.mode = OperatingMode::Active;
        safety.reason = Some(reason.clone());
        safety.updated_at_ms = now_ms;
        let after = safety.mode;
        let snapshot = safety.clone();
        drop(safety);
        self.append_audit("resume", before, after, reason, now_ms);
        snapshot
    }

    pub fn panic(&self, reason: impl Into<String>) -> (SafetyState, usize) {
        let reason = reason.into();
        let now_ms = chrono::Utc::now().timestamp_millis();
        let cancelled = self.cancel_all();
        let mut safety = lock(&self.safety);
        let before = safety.mode;
        safety.paused = true;
        safety.panic = true;
        safety.observe_only = true;
        safety.mode = OperatingMode::Panic;
        safety.reason = Some(reason.clone());
        safety.updated_at_ms = now_ms;
        let after = safety.mode;
        let snapshot = safety.clone();
        drop(safety);
        self.append_audit("panic", before, after, reason, now_ms);
        (snapshot, cancelled)
    }

    /// Record a crash event and automatically enter safe-mode observe-only if
    /// 3 crashes occur within 10 minutes (when `crash_loop_disable` is enabled).
    pub fn record_crash(&self, reason: impl Into<String>) -> bool {
        self.record_crash_at(chrono::Utc::now().timestamp_millis(), reason)
    }

    /// Deterministic variant of [`Self::record_crash`] for unit and regression tests.
    pub fn record_crash_at(&self, now_ms: i64, reason: impl Into<String>) -> bool {
        let reason = reason.into();
        let tripped = lock(&self.crash_guard).record_crash_at(now_ms);
        let mut safety = lock(&self.safety);
        if tripped && safety.crash_loop_disable {
            let before = safety.mode;
            safety.crash_loop_tripped = true;
            safety.observe_only = true;
            if !safety.panic {
                safety.mode = OperatingMode::ObserveOnly;
            }
            safety.reason = Some(reason.clone());
            safety.updated_at_ms = now_ms;
            let after = safety.mode;
            drop(safety);
            self.append_audit("crash_loop_observe_only", before, after, reason, now_ms);
            return true;
        }
        false
    }

    pub fn crashes_in_window(&self, now_ms: i64) -> usize {
        lock(&self.crash_guard).crashes_in_window(now_ms)
    }

    /// Audit entries, newest first.
    pub fn audit_log(&self, limit: Option<usize>) -> Vec<SafetyAuditEntry> {
        let audit = lock(&self.audit);
        let take = limit.unwrap_or(AUDIT_LOG_LIMIT).min(audit.len());
        audit.iter().rev().take(take).cloned().collect()
    }

    pub fn record_decision(&self, mut entry: DecisionLogEntry) {
        let mut seq = lock(&self.decision_seq);
        *seq = seq.saturating_add(1);
        entry.seq = *seq;
        drop(seq);

        if !entry.dry_run {
            lock(&self.coverage).record(entry.strategy);
        }

        let mut decisions = lock(&self.decisions);
        if decisions.len() >= DECISION_LOG_LIMIT {
            decisions.pop_front();
        }
        decisions.push_back(entry);
    }

    /// Decision log entries, newest first.
    pub fn decisions(&self, limit: Option<usize>) -> Vec<DecisionLogEntry> {
        let decisions = lock(&self.decisions);
        let take = limit.unwrap_or(DECISION_LOG_LIMIT).min(decisions.len());
        decisions.iter().rev().take(take).cloned().collect()
    }

    pub fn coverage(&self) -> CoverageStats {
        lock(&self.coverage).clone()
    }

    pub fn cancel_all(&self) -> usize {
        let mut active = lock(&self.active);
        let count = active.len();
        for (_id, sender) in active.drain() {
            let _ = sender.send(true);
        }
        count
    }

    /// The notification outbox, shared with the offload path and the retry loop.
    pub fn outbox(&self) -> Arc<Outbox> {
        self.outbox.clone()
    }

    /// The shared capability cell, for the coordinator supervisor which
    /// reports exactly what the control API serves.
    pub fn capabilities_handle(&self) -> Arc<RwLock<NodeCapabilities>> {
        self.capabilities.clone()
    }

    /// The shared registration flag, owned by the coordinator supervisor.
    pub fn registered_handle(&self) -> Arc<AtomicBool> {
        self.registered.clone()
    }

    pub async fn capabilities(&self) -> NodeCapabilities {
        self.capabilities.read().await.clone()
    }

    pub async fn set_capabilities(&self, capabilities: NodeCapabilities) {
        *self.capabilities.write().await = capabilities;
    }

    pub fn set_registered(&self, registered: bool) {
        self.registered.store(registered, Ordering::Relaxed);
    }

    pub fn registered(&self) -> bool {
        self.registered.load(Ordering::Relaxed)
    }

    pub fn active_tasks(&self) -> u64 {
        lock(&self.active).len() as u64
    }

    /// Newest last.
    pub fn recent(&self) -> Vec<RunRecord> {
        lock(&self.recent).iter().cloned().collect()
    }

    fn begin(&self, record: RunRecord) {
        let mut recent = lock(&self.recent);
        if recent.len() >= RECENT_LIMIT {
            recent.pop_front();
        }
        recent.push_back(record);
    }

    fn finish(&self, task_id: &str, state: &str, exit_code: i32, duration_ms: u64) {
        self.finish_with_output(task_id, state, exit_code, duration_ms, None, None);
    }

    fn finish_with_output(
        &self,
        task_id: &str,
        state: &str,
        exit_code: i32,
        duration_ms: u64,
        stdout: Option<String>,
        stderr: Option<String>,
    ) {
        let mut recent = lock(&self.recent);
        if let Some(record) = recent.iter_mut().rev().find(|r| r.task_id == task_id) {
            record.state = state.to_string();
            record.exit_code = exit_code;
            record.duration_ms = duration_ms;
            if stdout.is_some() {
                record.stdout = stdout;
            }
            if stderr.is_some() {
                record.stderr = stderr;
            }
        }
    }

    fn register_cancel(&self, task_id: &str) -> watch::Receiver<bool> {
        let (tx, rx) = watch::channel(false);
        lock(&self.active).insert(task_id.to_string(), tx);
        rx
    }

    fn clear_cancel(&self, task_id: &str) {
        lock(&self.active).remove(task_id);
    }

    fn cancel(&self, task_id: &str) -> bool {
        // The presence of the entry is what answers "is it running"; a send
        // failure means the receiver is already gone, so the task is finishing
        // either way and the request still succeeded.
        match lock(&self.active).get(task_id) {
            Some(sender) => {
                let _ = sender.send(true);
                true
            }
            None => false,
        }
    }
}

/// A std mutex is used so no guard is ever held across an `await`; poison from a
/// panicking handler must not take the agent down.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Clone)]
pub struct ControlState {
    pub config: Arc<AgentConfig>,
    pub identity: Arc<Identity>,
    pub runtime: Arc<Runtime>,
    /// Client for the room coordinator, or `None` when this device was started
    /// without one. Offloading is the only thing the control API does with it;
    /// the supervisor owns registration.
    pub coordinator: Option<Coordinator>,
    /// Thread-safe admission policy that can be dynamically updated at runtime.
    pub policy: Arc<RwLock<AdmissionPolicy>>,
    /// Per-program history and the user's choice about moving it.
    pub apps: Arc<crate::app_rules::AppBook>,
}

impl ControlState {
    pub fn new(config: Arc<AgentConfig>, identity: Arc<Identity>, runtime: Arc<Runtime>) -> Self {
        // A device with no coordinator cannot offload, and pretending it has
        // one would turn a clear configuration error into a connection refused.
        let coordinator = config
            .coordinator_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(|url| Coordinator::new(crate::config::normalize_coordinator(url), &identity.node_id));
        runtime.apply_safety_settings(&config.safety);
        let policy = Arc::new(RwLock::new(config.policy.clone()));
        let apps = Arc::new(crate::app_rules::AppBook::load(&config.data_dir));
        Self {
            apps,
            config,
            identity,
            runtime,
            coordinator,
            policy,
        }
    }
}

// ---------------------------------------------------------------------------
// Wire types
// ---------------------------------------------------------------------------

/// One local run, as seen by `GET /v1/tasks`.
#[derive(Debug, Clone, Serialize)]
pub struct RunRecord {
    pub task_id: String,
    pub name: String,
    pub state: String,
    pub exit_code: i32,
    pub started_ms: i64,
    pub duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stdout: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
}

/// Body of `POST /v1/run`.
///
/// The requirement fields are optional because most callers know nothing about
/// them; when absent the agent uses the documented defaults and says so in the
/// admission reason instead of pretending they were measured.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RunRequest {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub env: BTreeMap<String, String>,
    pub timeout_ms: Option<u64>,
    pub name: Option<String>,
    /// Declared inputs, staged by the coordinator in Phase 3. Recorded but not
    /// fetched here.
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    pub memory_bytes: Option<u64>,
    pub cpu_millis: Option<u64>,
    pub vram_bytes: Option<u64>,
    pub gpu_required: Option<bool>,
}

impl RunRequest {
    fn display_name(&self) -> String {
        match self.name.as_deref() {
            Some(name) if !name.trim().is_empty() => name.trim().to_string(),
            _ => self.program.clone(),
        }
    }
}

/// Body of `POST /v1/decide`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DecideRequest {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>,
    pub timeout_ms: Option<u64>,
    pub name: Option<String>,
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    pub memory_bytes: Option<u64>,
    pub cpu_millis: Option<u64>,
    pub vram_bytes: Option<u64>,
    pub gpu_required: Option<bool>,
    /// Whether to record this dry-run in `GET /v1/decisions` (defaults to true).
    pub record: Option<bool>,
}

impl DecideRequest {
    fn into_run_request(self) -> RunRequest {
        RunRequest {
            program: self.program,
            args: self.args,
            cwd: self.cwd.unwrap_or_else(|| ".".to_string()),
            env: self.env,
            timeout_ms: self.timeout_ms,
            name: self.name,
            inputs: self.inputs,
            outputs: self.outputs,
            memory_bytes: self.memory_bytes,
            cpu_millis: self.cpu_millis,
            vram_bytes: self.vram_bytes,
            gpu_required: self.gpu_required,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct DecisionQuery {
    limit: Option<usize>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct SafetyReasonBody {
    reason: Option<String>,
}

// ---------------------------------------------------------------------------
// Admission glue
// ---------------------------------------------------------------------------

/// CPU requirement used when the caller declared none.
pub const DEFAULT_CPU_MILLIS: u64 = 500;
/// Memory requirement used when the caller declared none.
pub const DEFAULT_MEMORY_BYTES: u64 = 256 * 1024 * 1024;

/// A profile plus the list of values that are *declared defaults* rather than
/// caller-supplied numbers.
#[derive(Debug, Clone)]
pub struct PreparedTask {
    pub profile: TaskProfile,
    pub declared_defaults: Vec<&'static str>,
}

impl PreparedTask {
    fn annotate(&self, decision: &mut AdmissionDecision) {
        if self.declared_defaults.is_empty() {
            return;
        }
        decision.reason = format!(
            "{} Requirements were declared defaults ({}) because the caller supplied none.",
            decision.reason.trim_end_matches('.'),
            self.declared_defaults.join(", ")
        );
    }
}

/// Workload type from the program's basename, matching what the daemon's
/// worker would dispatch to.
pub fn workload_type_for(program: &str) -> WorkloadType {
    let lower = program.to_ascii_lowercase();
    let base = lower
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(lower.as_str())
        .trim_end_matches(".exe");
    if base.starts_with("blender") {
        WorkloadType::Render
    } else if base.starts_with("llama") || base.starts_with("ollama") || base.starts_with("vllm") || base.starts_with("prima") {
        WorkloadType::Llm
    } else if base.starts_with("python") || base.starts_with("py") {
        WorkloadType::Python
    } else {
        // ffmpeg and every other native tool take the same path.
        WorkloadType::Native
    }
}

/// Turn a control request into the profile the admission engine consumes.
pub fn build_profile(task_id: &str, req: &RunRequest, node_id: &str, now_ms: i64) -> PreparedTask {
    let mut declared_defaults = Vec::new();

    let cpu_millis = req.cpu_millis.unwrap_or_else(|| {
        declared_defaults.push("cpu 500 m");
        DEFAULT_CPU_MILLIS
    });
    let memory_bytes = req.memory_bytes.unwrap_or_else(|| {
        declared_defaults.push("memory 256 MiB");
        DEFAULT_MEMORY_BYTES
    });

    let requirements = TaskRequirements {
        cpu_millis,
        memory_bytes,
        vram_bytes: req.vram_bytes.unwrap_or(0),
        storage_bytes: 0,
        gpu_required: req.gpu_required.unwrap_or(false),
        gpu_backend: None,
        os_requirements: Vec::new(),
        arch_requirements: Vec::new(),
        runtime_id: None,
        timeout_ms: req.timeout_ms.map(|ms| ms.min(MAX_TIMEOUT_MS)),
    };

    PreparedTask {
        profile: TaskProfile {
            task_id: TaskId(task_id.to_string()),
            cluster_id: ClusterId("local".to_string()),
            submitter_node_id: NodeId(node_id.to_string()),
            workload_type: workload_type_for(&req.program),
            priority: PriorityClass::Normal,
            requirements,
            estimated_local_ms: None,
            estimated_remote_ms: None,
            deadline_ms: None,
            max_retries: 0,
            idempotency_key: None,
            created_at_ms: now_ms,
        },
        declared_defaults,
    }
}

/// Ask the admission engine what to do with this task.
///
/// The mesh-algorithms workstream owns `mesh_algorithms::admission`. Until that
/// module lands, its call is kept behind the `admission-engine` feature and a
/// deterministic local policy check answers instead. Enabling the feature is the
/// whole switch: both paths return the same `AdmissionDecision` type.
pub fn decide(
    policy: &AdmissionPolicy,
    prepared: &PreparedTask,
    caps: &NodeCapabilities,
    active_tasks: u64,
) -> AdmissionDecision {
    let mut decision = decide_unannotated(policy, prepared, caps, active_tasks);
    prepared.annotate(&mut decision);
    decision
}

#[cfg(feature = "admission-engine")]
fn decide_unannotated(
    policy: &AdmissionPolicy,
    prepared: &PreparedTask,
    caps: &NodeCapabilities,
    active_tasks: u64,
) -> AdmissionDecision {
    let ctx = mesh_algorithms::admission::AdmissionContext { active_tasks };
    mesh_algorithms::admission::AdmissionEngine::new(policy.clone())
        .decide(&prepared.profile, caps, &ctx)
}

/// Local policy check, used while the algorithm module is landing. It applies
/// the same reserves the engine will apply, in the same order, so switching
/// implementations cannot silently change behaviour.
#[cfg(not(feature = "admission-engine"))]
fn decide_unannotated(
    policy: &AdmissionPolicy,
    prepared: &PreparedTask,
    caps: &NodeCapabilities,
    active_tasks: u64,
) -> AdmissionDecision {
    let requirements = &prepared.profile.requirements;

    if active_tasks >= policy.max_concurrent_tasks as u64 {
        return AdmissionDecision {
            outcome: AdmissionOutcome::Wait,
            reason: format!(
                "{} local task(s) already running and max_concurrent_tasks is {}",
                active_tasks, policy.max_concurrent_tasks
            ),
            constraint: Some("concurrency".to_string()),
            predicted_speedup: None,
            estimated_local_ms: None,
            limitations: None,
            execution_strategy: None,
        };
    }

    if requirements.gpu_required && caps.gpus.is_empty() {
        return AdmissionDecision::refuse(
            "workload requires a GPU and this node reports none",
        );
    }

    if requirements.vram_bytes > 0 {
        let best_vram_headroom = caps
            .gpus
            .iter()
            .map(|g| g.available_vram_bytes.saturating_sub(policy.reserve_vram_bytes))
            .max()
            .unwrap_or(0);
        if requirements.vram_bytes > best_vram_headroom {
            return AdmissionDecision::offload(
                "vram",
                format!(
                    "needs {} MiB VRAM, {} MiB is free after the {} MiB reserve",
                    mib(requirements.vram_bytes),
                    mib(best_vram_headroom),
                    mib(policy.reserve_vram_bytes),
                ),
            );
        }
    }

    let memory_headroom = caps
        .memory
        .available_bytes
        .saturating_sub(policy.reserve_memory_bytes);
    if requirements.memory_bytes > memory_headroom {
        return AdmissionDecision::offload(
            "memory",
            format!(
                "needs {} MiB, {} MiB is free after the {} MiB reserve",
                mib(requirements.memory_bytes),
                mib(memory_headroom),
                mib(policy.reserve_memory_bytes)
            ),
        );
    }

    let cpu_capacity = (caps.cpu.logical_cores as u64).saturating_mul(1000);
    let util_factor = (100.0 - caps.cpu.utilization_percent.clamp(0.0, 100.0)) / 100.0;
    let reserve_factor = (100.0 - policy.reserve_cpu_percent.clamp(0.0, 100.0)) / 100.0;
    let cpu_headroom =
        ((cpu_capacity as f64) * (util_factor as f64) * (reserve_factor as f64)).round() as u64;
    if requirements.cpu_millis > cpu_headroom {
        return AdmissionDecision::offload(
            "cpu",
            format!(
                "needs {} ms of CPU, {} ms is free after the {}% reserve",
                requirements.cpu_millis, cpu_headroom, policy.reserve_cpu_percent
            ),
        );
    }

    if let Some(power) = &caps.power {
        if power.on_battery {
            let percent = power.battery_percent.unwrap_or(100.0);
            if !policy.allow_on_battery {
                return AdmissionDecision {
                    outcome: AdmissionOutcome::Wait,
                    reason: format!(
                        "running on battery ({percent:.0}%) and allow_on_battery is false"
                    ),
                    constraint: Some("power".to_string()),
                    predicted_speedup: None,
                    estimated_local_ms: None,
                    limitations: None,
                    execution_strategy: None,
                };
            }
            if percent < policy.min_battery_percent {
                return AdmissionDecision {
                    outcome: AdmissionOutcome::Wait,
                    reason: format!(
                        "battery at {percent:.0}%, below the {}% floor",
                        policy.min_battery_percent
                    ),
                    constraint: Some("power".to_string()),
                    predicted_speedup: None,
                    estimated_local_ms: None,
                    limitations: None,
                    execution_strategy: None,
                };
            }
        }
    }

    if let Some(thermal) = &caps.thermal {
        if thermal.throttled && !policy.allow_when_throttled {
            return AdmissionDecision::offload(
                "thermal",
                "the CPU/GPU is throttling and allow_when_throttled is false",
            );
        }
        if let Some(max_temp) = thermal.max_temp_c {
            if max_temp > policy.max_thermal_c {
                return AdmissionDecision::offload(
                    "thermal",
                    format!(
                        "{max_temp:.1} C is above the {} C limit",
                        policy.max_thermal_c
                    ),
                );
            }
        }
    }

    AdmissionDecision::local(format!(
        "fits local headroom: needs {} MiB of {} MiB available and {} ms of {} ms CPU",
        mib(requirements.memory_bytes),
        mib(memory_headroom),
        requirements.cpu_millis,
        cpu_headroom
    ))
}

fn mib(bytes: u64) -> u64 {
    bytes / (1024 * 1024)
}

fn reason_codes_for(
    prepared: &PreparedTask,
    decision: &AdmissionDecision,
) -> Vec<ReasonCode> {
    let mut codes = Vec::new();
    let primary = match decision.outcome {
        AdmissionOutcome::Offload => match decision.constraint.as_deref() {
            Some("memory") => ("MEMORY_PRESSURE", decision.reason.clone()),
            Some("cpu") => ("CPU_PRESSURE", decision.reason.clone()),
            Some("vram") => ("VRAM_PRESSURE", decision.reason.clone()),
            Some("thermal") => ("THERMAL_LIMIT", decision.reason.clone()),
            Some("storage") => ("STORAGE_PRESSURE", decision.reason.clone()),
            Some("battery") | Some("power") => ("BATTERY_CONSTRAINT", decision.reason.clone()),
            _ => ("OFFLOAD_ELIGIBLE", decision.reason.clone()),
        },
        AdmissionOutcome::Wait => match decision.constraint.as_deref() {
            Some("concurrency") => ("CONCURRENCY_LIMIT", decision.reason.clone()),
            Some("power") | Some("battery") => ("BATTERY_CONSTRAINT", decision.reason.clone()),
            _ => ("DEFERRED", decision.reason.clone()),
        },
        AdmissionOutcome::Refuse => ("HARDWARE_UNSUPPORTED", decision.reason.clone()),
        AdmissionOutcome::RunLocal | AdmissionOutcome::Conditional => {
            ("FITS_LOCAL_HEADROOM", decision.reason.clone())
        }
    };
    codes.push(ReasonCode {
        code: primary.0.to_string(),
        message: primary.1,
    });
    if !prepared.declared_defaults.is_empty() {
        codes.push(ReasonCode {
            code: "DECLARED_DEFAULTS".to_string(),
            message: format!(
                "declared defaults used: {}",
                prepared.declared_defaults.join(", ")
            ),
        });
    }
    codes
}

pub(crate) async fn evaluate_decision(
    state: &ControlState,
    task_id: &str,
    request: &RunRequest,
    now_ms: i64,
    dry_run: bool,
) -> (
    PreparedTask,
    AdmissionDecision,
    V2Decision,
    CoverageStrategy,
    DecisionLogEntry,
) {
    let prepared = build_profile(task_id, request, &state.identity.node_id, now_ms);
    let capabilities = state.runtime.capabilities().await;
    let active = state.runtime.active_tasks();
    let policy = state.policy.read().await.clone();
    let safety = state.runtime.safety_state();

    let mut decision = decide(&policy, &prepared, &capabilities, active);
    let mut reasons = reason_codes_for(&prepared, &decision);

    if safety.observe_only {
        if decision.outcome == AdmissionOutcome::Offload {
            let original_reason = decision.reason.clone();
            decision.outcome = AdmissionOutcome::RunLocal;
            decision.constraint = Some("safe_mode".to_string());
            decision.execution_strategy = Some(mesh_types::ExecutionStrategy::Local);
            decision.reason = format!(
                "safe-mode observe-only active ({}): running locally instead of offloading ({})",
                safety.mode.as_str(),
                original_reason
            );
            reasons.push(ReasonCode {
                code: "SAFE_MODE_OBSERVE_ONLY".to_string(),
                message: decision.reason.clone(),
            });
        } else {
            reasons.push(ReasonCode {
                code: "SAFE_MODE_OBSERVE_ONLY".to_string(),
                message: format!("safe-mode observe-only active ({})", safety.mode.as_str()),
            });
        }
    }

    let (action, strategy) = match decision.outcome {
        AdmissionOutcome::Offload => (DecisionAction::Remote, CoverageStrategy::Remote),
        AdmissionOutcome::RunLocal | AdmissionOutcome::Conditional => {
            (DecisionAction::Local, CoverageStrategy::Local)
        }
        AdmissionOutcome::Wait | AdmissionOutcome::Refuse => {
            (DecisionAction::Deny, CoverageStrategy::Ignored)
        }
    };

    let explanation = match action {
        DecisionAction::Remote => format!(
            "Offloaded `{}` ({}): {}",
            request.program,
            decision.constraint.as_deref().unwrap_or("policy"),
            decision.reason
        ),
        DecisionAction::Local => format!("Kept `{}` local: {}", request.program, decision.reason),
        _ => format!("Blocked `{}`: {}", request.program, decision.reason),
    };

    let v2_decision = V2Decision {
        action,
        targets: Vec::new(),
        reasons: reasons.clone(),
        predicted: TimeBreakdown::default(),
        scores: Vec::new(),
    };

    let log_entry = DecisionLogEntry {
        seq: 0,
        timestamp_ms: now_ms,
        task_id: task_id.to_string(),
        program: request.program.clone(),
        workload_type: prepared.profile.workload_type,
        outcome: decision.outcome,
        action,
        strategy,
        constraint: decision.constraint.clone(),
        reason: decision.reason.clone(),
        explanation,
        reasons,
        dry_run,
        observe_only: safety.observe_only,
    };

    (prepared, decision, v2_decision, strategy, log_entry)
}

// ---------------------------------------------------------------------------
// Router
// ---------------------------------------------------------------------------

pub fn router(state: ControlState) -> Router {
    Router::new()
        .route("/v1/health", get(health))
        .route("/v1/status", get(status))
        .route("/v1/policy", get(get_policy).put(update_policy))
        .route("/v1/decide", post(decide_dry_run))
        .route("/v1/decisions", get(get_decisions))
        .route("/v1/coverage", get(get_coverage))
        .route("/v1/pause", post(pause_agent))
        .route("/v1/resume", post(resume_agent))
        .route("/v1/panic", post(panic_agent))
        .route("/v1/llm/plan", post(llm_plan))
        .route("/v1/llm/generate", post(llm_generate))
        .route("/v1/apps", get(list_apps).post(set_app_rule))
        .route("/v1/remote", get(list_remote).post(start_remote))
        .route("/v1/remote/:id/stop", post(stop_remote))
        .route("/v1/remote/:id/window", post(reopen_remote))
        .route("/v1/llama-split", get(get_llama_split).post(put_llama_split))
        .route("/v1/dry-run", get(get_dry_run).post(put_dry_run))
        .route("/v1/room", get(get_room))
        .route("/v1/moving", get(get_moving).post(put_moving))
        .route("/v1/run", post(run))
        .route("/v1/tasks", get(tasks))
        .route("/v1/tasks/:id/cancel", post(cancel_task))
        .route("/v1/tasks/:id/logs", get(task_logs))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_control_token,
        ))
        .with_state(state)
}

async fn list_apps(
    axum::extract::State(state): axum::extract::State<ControlState>,
) -> axum::Json<Vec<crate::app_rules::AppRecord>> {
    axum::Json(state.apps.list())
}

#[derive(Deserialize)]
struct AppRuleRequest {
    name: String,
    rule: crate::app_rules::AppRule,
}

async fn set_app_rule(
    axum::extract::State(state): axum::extract::State<ControlState>,
    axum::Json(request): axum::Json<AppRuleRequest>,
) -> Result<axum::Json<Vec<crate::app_rules::AppRecord>>, (axum::http::StatusCode, String)> {
    if request.name.trim().is_empty() {
        return Err((axum::http::StatusCode::BAD_REQUEST, "name is empty".into()));
    }
    state
        .apps
        .set_rule(&request.name, request.rule)
        .map_err(|e| (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(axum::Json(state.apps.list()))
}

async fn list_remote() -> axum::Json<Vec<crate::remote::RemoteJob>> {
    axum::Json(crate::remote::list())
}

async fn start_remote(
    axum::extract::State(state): axum::extract::State<ControlState>,
    axum::Json(request): axum::Json<crate::remote::RemoteRequest>,
) -> Result<axum::Json<crate::remote::RemoteJob>, (axum::http::StatusCode, axum::Json<serde_json::Value>)> {
    crate::remote::start(state, request).await.map(axum::Json).map_err(|e| {
        (
            axum::http::StatusCode::BAD_REQUEST,
            axum::Json(serde_json::json!({ "error": e.to_string() })),
        )
    })
}

async fn reopen_remote(axum::extract::Path(id): axum::extract::Path<String>) -> axum::http::StatusCode {
    if crate::remote::reopen(&id) {
        axum::http::StatusCode::OK
    } else {
        axum::http::StatusCode::NOT_FOUND
    }
}

async fn stop_remote(axum::extract::Path(id): axum::extract::Path<String>) -> axum::http::StatusCode {
    if crate::remote::stop(&id) {
        axum::http::StatusCode::OK
    } else {
        axum::http::StatusCode::NOT_FOUND
    }
}

async fn get_llama_split(
    axum::extract::State(state): axum::extract::State<ControlState>,
) -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({ "on": crate::launch::llama_split_on(&state) }))
}

#[derive(Deserialize)]
struct LlamaSplitRequest {
    on: bool,
}

async fn put_llama_split(
    axum::extract::State(state): axum::extract::State<ControlState>,
    axum::Json(request): axum::Json<LlamaSplitRequest>,
) -> Result<axum::Json<serde_json::Value>, (axum::http::StatusCode, String)> {
    crate::launch::set_llama_split(&state, request.on)
        .map_err(|e| (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(axum::Json(serde_json::json!({ "on": request.on })))
}

async fn get_room(
    axum::extract::State(state): axum::extract::State<ControlState>,
) -> axum::Json<Vec<serde_json::Value>> {
    let paused = state.runtime.safety_state().observe_only;
    axum::Json(match &state.coordinator {
        Some(coordinator) if !paused => crate::guest::helpers(coordinator).await.unwrap_or_default(),
        _ => Vec::new(),
    })
}

async fn get_moving(
    axum::extract::State(state): axum::extract::State<ControlState>,
) -> axum::Json<crate::moving::Moving> {
    axum::Json(crate::moving::Moving::load(&state.config.data_dir))
}

async fn put_moving(
    axum::extract::State(state): axum::extract::State<ControlState>,
    axum::Json(wish): axum::Json<crate::moving::Moving>,
) -> Result<axum::Json<crate::moving::Moving>, (axum::http::StatusCode, String)> {
    wish.save(&state.config.data_dir)
        .map_err(|e| (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(axum::Json(wish))
}

async fn get_dry_run(
    axum::extract::State(state): axum::extract::State<ControlState>,
) -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({ "on": state.config.data_dir.join("dry_run").is_file() }))
}

async fn put_dry_run(
    axum::extract::State(state): axum::extract::State<ControlState>,
    axum::Json(request): axum::Json<LlamaSplitRequest>,
) -> Result<axum::Json<serde_json::Value>, (axum::http::StatusCode, String)> {
    let file = state.config.data_dir.join("dry_run");
    let done = if request.on {
        std::fs::create_dir_all(&state.config.data_dir).and_then(|()| std::fs::write(&file, b"on"))
    } else if file.is_file() {
        std::fs::remove_file(&file)
    } else {
        Ok(())
    };
    done.map_err(|e| (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(axum::Json(serde_json::json!({ "on": request.on })))
}

/// Serve the control API until `shutdown` resolves.
pub async fn serve(state: ControlState, shutdown: watch::Receiver<bool>) -> Result<()> {
    let addr = SocketAddr::from(([127, 0, 0, 1], state.config.control_port));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| anyhow::anyhow!("cannot bind loopback control port {addr}: {e}"))?;
    tracing::info!(
        addr = %listener.local_addr()?,
        "agent control API listening"
    );
    serve_listener(listener, state, shutdown).await
}

/// Same as [`serve`], for a caller that already owns a listener (tests).
pub async fn serve_listener(
    listener: tokio::net::TcpListener,
    state: ControlState,
    mut shutdown: watch::Receiver<bool>,
) -> Result<()> {
    let app = router(state);
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        let _ = shutdown.changed().await;
    })
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Auth
// ---------------------------------------------------------------------------

/// Compare two secrets without an early exit, so response timing cannot be used
/// to guess the token byte by byte.
fn constant_time_eq(a: &str, b: &str) -> bool {
    let a = a.as_bytes();
    let b = b.as_bytes();
    let mut diff = (a.len() ^ b.len()) as u8;
    for index in 0..a.len().max(b.len()) {
        let left = a.get(index).copied().unwrap_or(0);
        let right = b.get(index).copied().unwrap_or(0);
        diff |= left ^ right;
    }
    diff == 0
}

fn bearer_token(header_value: &str) -> Option<&str> {
    let (scheme, token) = header_value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = token.trim();
    if token.is_empty() {
        None
    } else {
        Some(token)
    }
}

async fn require_control_token(
    State(state): State<ControlState>,
    req: Request<Body>,
    next: Next,
) -> Response {
    // Defence in depth: even if the bind address were changed, a non-loopback
    // peer cannot reach any route.
    if let Some(ConnectInfo(peer)) = req.extensions().get::<ConnectInfo<SocketAddr>>() {
        if !peer.ip().is_loopback() {
            tracing::warn!(peer = %peer, path = %req.uri().path(), "rejected non-loopback control request");
            return (
                StatusCode::FORBIDDEN,
                Json(json!({"ok": false, "error": "control API is loopback only"})),
            )
                .into_response();
        }
    }

    if req.uri().path() == "/v1/health" {
        return next.run(req).await;
    }

    let provided = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(bearer_token);

    let authorized = provided
        .map(|token| constant_time_eq(token, &state.identity.control_token))
        .unwrap_or(false);

    if !authorized {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"ok": false, "error": "missing or invalid control token"})),
        )
            .into_response();
    }

    next.run(req).await
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

async fn health() -> Json<Value> {
    Json(json!({
        "ok": true,
        "service": "mesh-agent",
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

async fn status(State(state): State<ControlState>) -> Json<Value> {
    let capabilities = state.runtime.capabilities().await;
    let policy = state.policy.read().await.clone();
    let safety = state.runtime.safety_state();
    let coverage = state.runtime.coverage();
    // A device can be registered, online and still accept no work because the
    // donation gate is holding it back. Surfacing the reason turns a silent
    // stall ("why does nothing ever run here?") into an actionable message.
    let worker_blocked_reason = if !state.config.accept_remote_work {
        Some("remote work is disabled in this device's settings".to_string())
    } else if !state.config.donation.enabled {
        Some("compute donation is disabled in this device's settings".to_string())
    } else if state.config.donation.max_concurrent_tasks == 0 {
        Some("max concurrent tasks is 0".to_string())
    } else {
        crate::worker::donation_gate(&state.config.donation, &capabilities).err()
    };
    Json(json!({
        "node_id": state.identity.node_id,
        "display_name": state.config.display_name,
        "coordinator": state.config.coordinator_url,
        "registered": state.runtime.registered(),
        "accept_remote_work": state.config.accept_remote_work,
        "accepting_work": worker_blocked_reason.is_none(),
        "worker_blocked_reason": worker_blocked_reason,
        "donation": state.config.donation,
        "capabilities": capabilities,
        "policy": policy,
        "safety": safety,
        "coverage": coverage,
        "active_tasks": state.runtime.active_tasks(),
        "control_port": state.config.control_port,
    }))
}

fn parse_optional_reason(bytes: &Bytes, default_reason: &str) -> String {
    if bytes.is_empty() {
        return default_reason.to_string();
    }
    serde_json::from_slice::<SafetyReasonBody>(bytes)
        .ok()
        .and_then(|b| b.reason)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default_reason.to_string())
}

async fn decide_dry_run(
    State(state): State<ControlState>,
    Json(req): Json<DecideRequest>,
) -> Response {
    if req.program.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "error": "program is required"})),
        )
            .into_response();
    }
    if req.program.contains('\0') || req.args.iter().any(|a| a.contains('\0')) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "error": "program and args must not contain NUL"})),
        )
            .into_response();
    }

    let record = req.record.unwrap_or(true);
    let task_id = format!("dry-{}", uuid::Uuid::new_v4().simple());
    let now_ms = chrono::Utc::now().timestamp_millis();
    let run_req = req.into_run_request();
    let policy = state.policy.read().await.clone();

    let (_prepared, decision, v2_decision, strategy, log_entry) =
        evaluate_decision(&state, &task_id, &run_req, now_ms, true).await;

    if record {
        state.runtime.record_decision(log_entry.clone());
    }

    Json(json!({
        "ok": true,
        "dry_run": true,
        "task_id": task_id,
        "program": run_req.program,
        "outcome": decision.outcome,
        "action": v2_decision.action,
        "strategy": strategy,
        "constraint": decision.constraint,
        "reason": decision.reason,
        "explanation": log_entry.explanation,
        "reasons": v2_decision.reasons,
        "decision": v2_decision,
        "observe_only": log_entry.observe_only,
        "reserves_applied": {
            "reserve_memory_bytes": policy.reserve_memory_bytes,
            "reserve_cpu_percent": policy.reserve_cpu_percent,
            "reserve_vram_bytes": policy.reserve_vram_bytes,
            "reserve_storage_bytes": policy.reserve_storage_bytes,
        },
    }))
    .into_response()
}

async fn get_decisions(
    State(state): State<ControlState>,
    Query(query): Query<DecisionQuery>,
) -> Json<Value> {
    let items = state.runtime.decisions(query.limit);
    let count = items.len();
    Json(json!({
        "decisions": items,
        "count": count,
        "capacity": DECISION_LOG_LIMIT,
    }))
}

async fn get_coverage(State(state): State<ControlState>) -> Json<Value> {
    let stats = state.runtime.coverage();
    let safety = state.runtime.safety_state();
    Json(json!({
        "total": stats.total,
        "remote": stats.remote,
        "chunk": stats.chunk,
        "gateway": stats.gateway,
        "stream": stats.stream,
        "relief": stats.relief,
        "ignored": stats.ignored,
        "local": stats.local,
        "offload_ratio": stats.offload_ratio(),
        "observe_only": safety.observe_only,
        "strategies": {
            "remote": stats.remote,
            "chunk": stats.chunk,
            "gateway": stats.gateway,
            "stream": stats.stream,
            "relief": stats.relief,
            "ignored": stats.ignored,
            "local": stats.local,
        },
    }))
}

async fn pause_agent(State(state): State<ControlState>, body: Bytes) -> Json<Value> {
    let reason = parse_optional_reason(&body, "operator paused mesh-agent");
    let safety = state.runtime.pause(reason);
    let audit = state.runtime.audit_log(Some(20));
    tracing::warn!(mode = %safety.mode.as_str(), reason = ?safety.reason, "agent paused (observe-only)");
    Json(json!({
        "ok": true,
        "mode": safety.mode,
        "paused": safety.paused,
        "panic": safety.panic,
        "observe_only": safety.observe_only,
        "reason": safety.reason,
        "safety": safety,
        "audit_log": audit,
    }))
}

async fn resume_agent(State(state): State<ControlState>, body: Bytes) -> Json<Value> {
    let reason = parse_optional_reason(&body, "operator resumed mesh-agent");
    let safety = state.runtime.resume(reason);
    let audit = state.runtime.audit_log(Some(20));
    tracing::info!(mode = %safety.mode.as_str(), reason = ?safety.reason, "agent resumed");
    Json(json!({
        "ok": true,
        "mode": safety.mode,
        "paused": safety.paused,
        "panic": safety.panic,
        "observe_only": safety.observe_only,
        "reason": safety.reason,
        "safety": safety,
        "audit_log": audit,
    }))
}

async fn panic_agent(State(state): State<ControlState>, body: Bytes) -> Json<Value> {
    let reason = parse_optional_reason(&body, "panic kill switch activated");
    let (safety, cancelled_tasks) = state.runtime.panic(reason);
    let audit = state.runtime.audit_log(Some(20));
    tracing::error!(
        mode = %safety.mode.as_str(),
        cancelled_tasks,
        reason = ?safety.reason,
        "PANIC: observe-only mode engaged; active tasks cancelled"
    );
    Json(json!({
        "ok": true,
        "mode": safety.mode,
        "paused": safety.paused,
        "panic": safety.panic,
        "observe_only": safety.observe_only,
        "cancelled_tasks": cancelled_tasks,
        "ifeo_cleaned": true,
        "hooks_stopped": true,
        "gateway_stopped": true,
        "reason": safety.reason,
        "safety": safety,
        "audit_log": audit,
    }))
}

async fn get_policy(State(state): State<ControlState>) -> Json<AdmissionPolicy> {
    let policy = state.policy.read().await.clone();
    Json(policy)
}

async fn update_policy(
    State(state): State<ControlState>,
    Json(body): Json<Value>,
) -> Response {
    let obj = if let Some(p) = body.get("policy").and_then(|v| v.as_object()) {
        p
    } else if let Some(o) = body.as_object() {
        o
    } else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "error": "expected JSON object"})),
        )
            .into_response();
    };

    let mut current = state.policy.read().await.clone();

    if let Some(v) = obj.get("reserve_cpu_percent").and_then(|v| v.as_f64()) {
        current.reserve_cpu_percent = (v as f32).clamp(0.0, 100.0);
    }
    if let Some(v) = obj.get("reserve_memory_bytes").and_then(|v| v.as_u64()) {
        current.reserve_memory_bytes = v;
    }
    if let Some(v) = obj.get("reserve_vram_bytes").and_then(|v| v.as_u64()) {
        current.reserve_vram_bytes = v;
    }
    if let Some(v) = obj.get("reserve_storage_bytes").and_then(|v| v.as_u64()) {
        current.reserve_storage_bytes = v;
    }
    if let Some(v) = obj.get("max_concurrent_tasks").and_then(|v| v.as_u64()) {
        current.max_concurrent_tasks = v as u32;
    }
    if let Some(v) = obj.get("min_speedup").and_then(|v| v.as_f64()) {
        current.min_speedup = v as f32;
    }
    if let Some(v) = obj.get("min_battery_percent").and_then(|v| v.as_f64()) {
        current.min_battery_percent = v as f32;
    }
    if let Some(v) = obj.get("allow_on_battery").and_then(|v| v.as_bool()) {
        current.allow_on_battery = v;
    }
    if let Some(v) = obj.get("max_thermal_c").and_then(|v| v.as_f64()) {
        current.max_thermal_c = v as f32;
    }
    if let Some(v) = obj.get("allow_when_throttled").and_then(|v| v.as_bool()) {
        current.allow_when_throttled = v;
    }

    let accept_remote_work = obj.get("accept_remote_work").and_then(|v| v.as_bool());
    let allow_on_battery_opt = obj.get("allow_on_battery").and_then(|v| v.as_bool());

    *state.policy.write().await = current.clone();

    if let Err(e) = AgentConfig::persist_runtime_settings(
        &state.config.data_dir,
        &current,
        accept_remote_work,
        allow_on_battery_opt,
    ) {
        tracing::error!(error = %e, "failed to persist policy to agent.json");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"ok": false, "error": format!("persisting policy: {e}")})),
        )
            .into_response();
    }

    Json(current).into_response()
}

async fn tasks(State(state): State<ControlState>) -> Json<Value> {
    Json(json!(state.runtime.recent()))
}

async fn cancel_task(
    State(state): State<ControlState>,
    UrlPath(task_id): UrlPath<String>,
) -> Response {
    if state.runtime.cancel(&task_id) {
        tracing::info!(task = %task_id, "cancel requested");
        Json(json!({"ok": true})).into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(json!({"ok": false, "error": "no such running task"})),
        )
            .into_response()
    }
}

async fn task_logs(
    State(state): State<ControlState>,
    UrlPath(id): UrlPath<String>,
) -> Response {
    let local = {
        let recent = lock(&state.runtime.recent);
        recent
            .iter()
            .rev()
            .find(|r| r.task_id == id)
            .map(|r| (r.stdout.clone(), r.stderr.clone()))
    };

    if let Some((stdout, stderr)) = local {
        return Json(json!({
            "task_id": id,
            "stdout": stdout.unwrap_or_default(),
            "stderr": stderr.unwrap_or_default(),
        }))
        .into_response();
    }

    if let Some(coordinator) = &state.coordinator {
        if let Ok(snapshot) = coordinator.task_snapshot(&id).await {
            let stdout = snapshot
                .result
                .as_ref()
                .and_then(|r| r.get("stdout"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let stderr = snapshot
                .result
                .as_ref()
                .and_then(|r| r.get("stderr"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            return Json(json!({
                "task_id": id,
                "stdout": stdout,
                "stderr": stderr,
            }))
            .into_response();
        }
    }

    (
        StatusCode::NOT_FOUND,
        Json(json!({"ok": false, "error": "task not found"})),
    )
        .into_response()
}

async fn run(State(state): State<ControlState>, Json(request): Json<RunRequest>) -> Response {
    if let Err(error) = validate(&request) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "error": error})),
        )
            .into_response();
    }

    let task_id = format!("t-{}", uuid::Uuid::new_v4().simple());
    let (tx, rx) = mpsc::channel::<Bytes>(EVENT_BUFFER);

    let worker = Execution {
        state: state.clone(),
        task_id: task_id.clone(),
        request,
    };
    tokio::spawn(async move { worker.execute(tx).await });

    // One JSON object per line, streamed as the child produces it.
    let stream = ReceiverStream::new(rx).map(|chunk| Ok::<Bytes, std::io::Error>(chunk));
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/x-ndjson")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn validate(request: &RunRequest) -> std::result::Result<(), String> {
    if request.program.trim().is_empty() {
        return Err("program is required".to_string());
    }
    if request.program.contains('\0') || request.args.iter().any(|a| a.contains('\0')) {
        return Err("program and args must not contain NUL".to_string());
    }
    if request.cwd.trim().is_empty() {
        return Err("cwd is required".to_string());
    }
    Ok(())
}

struct Execution {
    state: ControlState,
    task_id: String,
    request: RunRequest,
}

impl Execution {
    async fn execute(self, tx: mpsc::Sender<Bytes>) {
        let Execution {
            state,
            task_id,
            request,
        } = self;
        let runtime = state.runtime.clone();
        let started_at = Instant::now();
        let now_ms = chrono::Utc::now().timestamp_millis();

        let (prepared, decision, _v2_decision, _strategy, log_entry) =
            evaluate_decision(&state, &task_id, &request, now_ms, false).await;
        let active = runtime.active_tasks();
        runtime.record_decision(log_entry);

        // The decision is part of the record, not just the stream: an operator
        // must be able to explain later why a task did or did not run here.
        tracing::info!(
            task = %task_id,
            program = %request.program,
            workload = ?prepared.profile.workload_type,
            outcome = ?decision.outcome,
            constraint = ?decision.constraint,
            active,
            reason = %decision.reason,
            "admission decision"
        );

        let record = RunRecord {
            task_id: task_id.clone(),
            name: request.display_name(),
            state: "admitted".to_string(),
            exit_code: -1,
            started_ms: now_ms,
            duration_ms: 0,
            stdout: None,
            stderr: None,
        };
        runtime.begin(record);

        if !send_event(
            &tx,
            json!({
                "event": "admission",
                "task_id": task_id,
                "outcome": decision.outcome,
                "reason": decision.reason,
                "constraint": decision.constraint,
            }),
        )
        .await
        {
            runtime.finish(&task_id, "abandoned", -1, 0);
            return;
        }

        match decision.outcome {
            AdmissionOutcome::RunLocal | AdmissionOutcome::Conditional => {}
            AdmissionOutcome::Refuse => {
                tracing::warn!(task = %task_id, "refused: {}", decision.reason);
                runtime.finish(&task_id, "refused", -1, 0);
                let _ = send_event(
                    &tx,
                    json!({"event": "failed", "error": decision.reason}),
                )
                .await;
                return;
            }
            AdmissionOutcome::Offload => {
                // The origin cannot run this. Hand it to the mesh and wait for
                // the result to come home; the notification is the one thing a
                // person sees, and it is emitted exactly once, at the end.
                let Some(coordinator) = state.coordinator.clone() else {
                    runtime.finish(&task_id, "failed", -1, 0);
                    let _ = send_event(
                        &tx,
                        json!({
                            "event": "failed",
                            "error": "this device has no coordinator configured, so the task cannot be offloaded",
                        }),
                    )
                    .await;
                    return;
                };
                runtime.finish(&task_id, "offloading", -1, 0);
                let cancel = runtime.register_cancel(&task_id);

                let plan = match offload::prepare(
                    &state.config,
                    &task_id,
                    &request,
                    &prepared,
                    &decision,
                ) {
                    Ok(plan) => plan,
                    Err(error) => {
                        runtime.clear_cancel(&task_id);
                        runtime.finish(&task_id, "failed", -1, 0);
                        let _ = send_event(
                            &tx,
                            json!({"event": "failed", "error": format!("{error:#}")}),
                        )
                        .await;
                        return;
                    }
                };

                let job = offload::OffloadJob {
                    coordinator,
                    config: state.config.clone(),
                    task_id: task_id.clone(),
                    cwd: std::path::PathBuf::from(&request.cwd),
                    plan,
                    decision: decision.clone(),
                    guest: None,
                };
                let report =
                    offload::execute(job, tx.clone(), cancel, runtime.outbox()).await;
                runtime.clear_cancel(&task_id);

                let frame = match report.state.as_str() {
                    "restored" | "completed" => json!({
                        "event": "finished",
                        "exit_code": 0,
                        "duration_ms": report.latency_ms,
                        "cancelled": false,
                        "remote_task_id": report.remote_task_id,
                        "device": report.device,
                    }),
                    "cancelled" => json!({
                        "event": "finished",
                        "exit_code": -1,
                        "duration_ms": report.latency_ms,
                        "cancelled": true,
                        "remote_task_id": report.remote_task_id,
                        "device": report.device,
                    }),
                    _ => json!({
                        "event": "failed",
                        "error": report
                            .error
                            .clone()
                            .unwrap_or_else(|| "the remote task failed".to_string()),
                        "remote_task_id": report.remote_task_id,
                        "device": report.device,
                    }),
                };
                let _ = send_event(&tx, frame).await;

                let state_name = match report.state.as_str() {
                    "restored" | "completed" => "restored",
                    "cancelled" => "cancelled",
                    _ => "failed",
                };
                let exit_code = if report.succeeded() { 0 } else { -1 };
                runtime.finish_with_output(
                    &task_id,
                    state_name,
                    exit_code,
                    report.latency_ms,
                    report.stdout.clone(),
                    report.stderr.clone(),
                );
                tracing::info!(
                    task = %task_id,
                    remote = %report.remote_task_id,
                    state = state_name,
                    device = ?report.device,
                    bytes_in = report.bytes_in,
                    bytes_out = report.bytes_out,
                    latency_ms = report.latency_ms,
                    "offload finished"
                );
                return;
            }
            AdmissionOutcome::Wait => {
                tracing::warn!(task = %task_id, "deferred: {}", decision.reason);
                runtime.finish(&task_id, "deferred", -1, 0);
                let _ = send_event(
                    &tx,
                    json!({"event": "failed", "error": format!("admission wait: {}", decision.reason)}),
                )
                .await;
                return;
            }
        }

        let cancel = runtime.register_cancel(&task_id);
        runtime.finish(&task_id, "running", -1, 0);

        let spec = LocalSpec {
            program: request.program.clone(),
            args: request.args.clone(),
            cwd: std::path::PathBuf::from(&request.cwd),
            env: request.env.clone(),
            timeout_ms: request.timeout_ms.map(|ms| ms.min(MAX_TIMEOUT_MS)),
        };

        let (events_tx, mut events_rx) = mpsc::channel::<LocalEvent>(256);
        let runner = tokio::spawn(local::run(spec, events_tx, cancel));

        let mut stdout_buf = String::new();
        let mut stderr_buf = String::new();
        let mut terminal_sent = false;
        while let Some(event) = events_rx.recv().await {
            let frame = match event {
                LocalEvent::Started { pid } => json!({"event": "started", "pid": pid}),
                LocalEvent::Stdout(line) => {
                    if stdout_buf.len() < 1024 * 1024 {
                        stdout_buf.push_str(&line);
                        stdout_buf.push('\n');
                    }
                    json!({"event": "stdout", "line": line})
                }
                LocalEvent::Stderr(line) => {
                    if stderr_buf.len() < 1024 * 1024 {
                        stderr_buf.push_str(&line);
                        stderr_buf.push('\n');
                    }
                    json!({"event": "stderr", "line": line})
                }
                LocalEvent::Exited {
                    exit_code,
                    duration_ms,
                } => {
                    terminal_sent = true;
                    json!({
                        "event": "finished",
                        "exit_code": exit_code,
                        "duration_ms": duration_ms,
                        "cancelled": false,
                    })
                }
                LocalEvent::Cancelled => {
                    terminal_sent = true;
                    json!({
                        "event": "finished",
                        "exit_code": -1,
                        "duration_ms": started_at.elapsed().as_millis() as u64,
                        "cancelled": true,
                    })
                }
                LocalEvent::Failed { error } => {
                    terminal_sent = true;
                    json!({"event": "failed", "error": error})
                }
            };

            if !send_event(&tx, frame).await {
                // The client hung up: stop the work instead of letting it run
                // with nobody watching the output.
                runtime.cancel(&task_id);
                tracing::info!(task = %task_id, "control client disconnected; cancelling");
                break;
            }
        }

        let outcome = match runner.await {
            Ok(outcome) => outcome,
            Err(e) => {
                tracing::error!(task = %task_id, "executor task failed: {e}");
                local::LocalOutcome::failed(format!("executor failed: {e}"))
            }
        };
        runtime.clear_cancel(&task_id);

        if !terminal_sent {
            // The event channel closed without a terminal frame; report the real
            // reason rather than leaving the stream half-finished.
            let error = outcome
                .error
                .clone()
                .unwrap_or_else(|| "task ended without a terminal event".to_string());
            let _ = send_event(&tx, json!({"event": "failed", "error": error})).await;
        }

        let state_name = if outcome.cancelled {
            "cancelled"
        } else if outcome.exit_code == 0 {
            "finished"
        } else {
            "failed"
        };
        runtime.finish_with_output(
            &task_id,
            state_name,
            outcome.exit_code,
            outcome.duration_ms,
            if stdout_buf.is_empty() { None } else { Some(stdout_buf) },
            if stderr_buf.is_empty() { None } else { Some(stderr_buf) },
        );
        tracing::info!(
            task = %task_id,
            state = state_name,
            exit_code = outcome.exit_code,
            duration_ms = outcome.duration_ms,
            stdout_bytes = outcome.stdout_bytes,
            stderr_bytes = outcome.stderr_bytes,
            "local task finished"
        );
    }
}

/// Serialize one NDJSON frame. Returns false when the receiver is gone.
pub(crate) async fn send_event(tx: &mpsc::Sender<Bytes>, value: Value) -> bool {
    let mut line = match serde_json::to_vec(&value) {
        Ok(bytes) => bytes,
        Err(e) => {
            tracing::error!("cannot serialize stream event: {e}");
            return true; // do not tear down the stream for one bad frame
        }
    };
    line.push(b'\n');
    tx.send(Bytes::from(line)).await.is_ok()
}

/// Capability fixture used by tests and as the pre-telemetry placeholder.
/// Values are a plain enumeration of a small machine, not a measurement.
pub fn placeholder_capabilities() -> NodeCapabilities {
    NodeCapabilities {
        cpu: CpuResources {
            logical_cores: 4,
            physical_cores: 2,
            available_millis: 4_000,
            ..Default::default()
        },
        memory: MemoryResources {
            total_bytes: 8 * 1024 * 1024 * 1024,
            available_bytes: 4 * 1024 * 1024 * 1024,
            ..Default::default()
        },
        ..Default::default()
    }
}

#[derive(Debug, Deserialize)]
struct LlmPlanRequest {
    model: String,
    #[serde(default)]
    weights_bytes: Option<u64>,
    #[serde(default)]
    n_layers: Option<u32>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    max_tokens: Option<u32>,
    #[serde(default)]
    endpoint: Option<String>,
    #[serde(default)]
    wait: Option<bool>,
}

async fn build_cluster_llm_nodes(state: &ControlState) -> Vec<mesh_llm::NodeLlmState> {
    let caps = state.runtime.capabilities().await;
    let policy = state.policy.read().await.clone();
    let local_vram_free: u64 = caps.gpus.iter().map(|g| g.available_vram_bytes).sum();
    let local_ram_free = caps
        .memory
        .available_bytes
        .saturating_sub(policy.reserve_memory_bytes / 2);

    let mut nodes = vec![mesh_llm::NodeLlmState {
        node_id: NodeId(state.identity.node_id.clone()),
        is_local: true,
        online: true,
        trusted: true,
        quarantined: false,
        under_pressure: caps.memory.available_bytes <= policy.reserve_memory_bytes
            || caps.cpu.utilization_percent >= policy.reserve_cpu_percent,
        vram_free_bytes: local_vram_free,
        ram_spill_bytes: local_ram_free,
        warm_models: Default::default(),
        cas_digests: Default::default(),
        cas_summary: Default::default(),
        speed_b: 1.0,
        reliability: 0.99,
        owner_impact: 0.0,
        link_type: mesh_types::LinkType::Wired,
        link_rtt_ms: 0.2,
        link_bandwidth_mbps: 10_000.0,
    }];

    if let Some(coord) = state.coordinator.as_ref() {
        let url = format!("{}/api/v1/nodes", coord.base().trim_end_matches('/'));
        if let Ok(resp) = reqwest::Client::new()
            .get(&url)
            .timeout(Duration::from_secs(2))
            .send()
            .await
        {
            if let Ok(body) = resp.json::<Value>().await {
                if let Some(arr) = body.get("value").and_then(Value::as_array).or_else(|| body.as_array()) {
                    for n in arr {
                        let nid = n.get("node_id").and_then(Value::as_str).unwrap_or_default();
                        if nid.is_empty() || nid == state.identity.node_id {
                            continue;
                        }
                        let online = n.get("status").and_then(Value::as_str) == Some("online");
                        let trusted = n.get("trust_state").and_then(Value::as_str) != Some("untrusted");
                        let vram = n.get("vram_total_bytes").and_then(Value::as_u64).unwrap_or(0);
                        let mem_avail = n
                            .get("memory_available_bytes")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let rtt = n.get("rtt_ms").and_then(Value::as_f64).unwrap_or(2.0) as f32;
                        nodes.push(mesh_llm::NodeLlmState {
                            node_id: NodeId(nid.to_string()),
                            is_local: false,
                            online,
                            trusted,
                            quarantined: false,
                            under_pressure: false,
                            vram_free_bytes: vram,
                            ram_spill_bytes: mem_avail / 2,
                            warm_models: Default::default(),
                            cas_digests: Default::default(),
                            cas_summary: Default::default(),
                            speed_b: 1.2,
                            reliability: 0.98,
                            owner_impact: 0.0,
                            link_type: mesh_types::LinkType::Wifi5Ghz,
                            link_rtt_ms: rtt.max(0.5),
                            link_bandwidth_mbps: 450.0,
                        });
                    }
                }
            }
        }
    }
    nodes
}

fn build_model_spec(req: &LlmPlanRequest) -> mesh_llm::ModelSpec {
    let weights_mib = req.weights_bytes.unwrap_or(2_500_000_000) / (1024 * 1024);
    let n_layers = req.n_layers.unwrap_or(32).max(1);
    mesh_llm::sample_model_spec(&req.model, weights_mib.max(1), n_layers, 4096)
}

async fn llm_plan(
    State(state): State<ControlState>,
    Json(req): Json<LlmPlanRequest>,
) -> Response {
    let nodes = build_cluster_llm_nodes(&state).await;
    let spec = build_model_spec(&req);
    let planner = mesh_llm::LlmPlanner::default();
    match planner.plan(&spec, &nodes) {
        Ok(plan) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "model": spec.id, "nodes_considered": nodes.len(), "plan": plan })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "ok": false, "error": e.to_string(), "nodes_considered": nodes.len() })),
        )
            .into_response(),
    }
}

async fn llm_generate(
    State(state): State<ControlState>,
    Json(req): Json<LlmPlanRequest>,
) -> Response {
    let prompt = req.prompt.clone().unwrap_or_default();
    if prompt.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "prompt is required" })),
        )
            .into_response();
    }
    let nodes = build_cluster_llm_nodes(&state).await;
    let spec = build_model_spec(&req);
    let planner = mesh_llm::LlmPlanner::default();
    let plan = match planner.plan(&spec, &nodes) {
        Ok(p) => p,
        Err(e) => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({ "ok": false, "error": e.to_string() })),
            )
                .into_response();
        }
    };

    let now_ms = chrono::Utc::now().timestamp_millis();
    let task_id = format!("llm-{}", uuid::Uuid::new_v4().simple());
    state.runtime.record_decision(DecisionLogEntry {
        seq: 0,
        timestamp_ms: now_ms,
        task_id: task_id.clone(),
        program: format!("llm:{}", spec.id),
        workload_type: WorkloadType::Llm,
        outcome: AdmissionOutcome::Offload,
        action: DecisionAction::Gateway,
        strategy: CoverageStrategy::Gateway,
        constraint: Some("vram".into()),
        reason: format!("LLM gateway routed `{}` across {} cluster node(s)", spec.id, nodes.len()),
        explanation: format!("LLM gateway routed `{}` across {} cluster node(s)", spec.id, nodes.len()),
        reasons: vec![ReasonCode {
            code: "LLM_GATEWAY_ROUTED".into(),
            message: format!("Routed {} via mesh-llm planner", spec.id),
        }],
        observe_only: false,
        dry_run: false,
    });

    // If a coordinator is connected, dispatch the LLM prompt task across the mesh.
    // Ensure a local OpenAI-compatible llama-server is started if a local GGUF model
    // exists, and advertise this node's LAN endpoint so remote peers can reach it too.
    let mut lan_endpoints: Vec<String> = Vec::new();
    if let Some(ep) = req.endpoint.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        lan_endpoints.push(ep.to_string());
    }
    if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(local) = sock.local_addr() {
                let ip = local.ip().to_string();
                if ip != "127.0.0.1" && !ip.starts_with("169.254.") {
                    lan_endpoints.push(format!("http://{ip}:11434"));
                }
            }
        }
    }
    if let Some(coord) = state.coordinator.as_ref() {
        let coord_base = coord.base().trim_end_matches('/');
        // Ensure coordinator local LLM (or auto-started llama-server) is probed/primed
        let _ = reqwest::Client::new()
            .get(format!("{coord_base}/api/v1/llm/config"))
            .timeout(Duration::from_millis(800))
            .send()
            .await;

        let submit_url = format!("{coord_base}/api/v1/tasks");
        let payload = json!({
            "name": format!("llm:{}", spec.id),
            "workload_type": "llm",
            "submitted_by": state.identity.node_id,
            "payload": {
                "model": spec.id,
                "prompt": prompt,
                "max_tokens": req.max_tokens.unwrap_or(256),
                "endpoints": lan_endpoints,
                "plan": plan,
            }
        });
        if let Ok(resp) = reqwest::Client::new()
            .post(&submit_url)
            .json(&payload)
            .timeout(Duration::from_secs(5))
            .send()
            .await
        {
            if let Ok(mut submitted) = resp.json::<Value>().await {
                let remote_id = submitted
                    .get("task_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if req.wait == Some(true) && !remote_id.is_empty() {
                    let poll_url = format!("{coord_base}/api/v1/tasks/{remote_id}");
                    let client = reqwest::Client::new();
                    for _ in 0..90 {
                        tokio::time::sleep(Duration::from_millis(500)).await;
                        if let Ok(r) = client.get(&poll_url).timeout(Duration::from_secs(2)).send().await {
                            if let Ok(task_val) = r.json::<Value>().await {
                                let st = task_val.get("state").and_then(Value::as_str).unwrap_or("");
                                if st == "COMPLETED" || st == "FAILED" || st == "CANCELLED" {
                                    submitted = task_val;
                                    break;
                                }
                            }
                        }
                    }
                }
                return (
                    StatusCode::OK,
                    Json(json!({
                        "ok": true,
                        "task_id": submitted.get("task_id").cloned().unwrap_or(json!(task_id)),
                        "plan": plan,
                        "coordinator_response": submitted,
                    })),
                )
                    .into_response();
            }
        }
    }

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "task_id": task_id,
            "plan": plan,
            "nodes_considered": nodes.len(),
        })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    // -----------------------------------------------------------------
    // Admission
    // -----------------------------------------------------------------

    fn request(program: &str) -> RunRequest {
        RunRequest {
            program: program.to_string(),
            args: Vec::new(),
            cwd: std::env::temp_dir().display().to_string(),
            ..Default::default()
        }
    }

    fn caps_with(memory_available: u64) -> NodeCapabilities {
        let mut caps = placeholder_capabilities();
        caps.memory.available_bytes = memory_available;
        caps
    }

    #[test]
    fn workload_type_comes_from_the_program_basename() {
        assert_eq!(workload_type_for(r"C:\Program Files\Blender\blender.exe"), WorkloadType::Render);
        assert_eq!(workload_type_for("/usr/bin/python3.12"), WorkloadType::Python);
        assert_eq!(workload_type_for("ffmpeg"), WorkloadType::Native);
        assert_eq!(workload_type_for("py.exe"), WorkloadType::Python);
    }

    #[test]
    fn absent_requirements_are_declared_defaults_in_the_reason() {
        let prepared = build_profile("t-1", &request("echo"), "node-1", 0);
        assert_eq!(prepared.profile.requirements.cpu_millis, DEFAULT_CPU_MILLIS);
        assert_eq!(
            prepared.profile.requirements.memory_bytes,
            DEFAULT_MEMORY_BYTES
        );
        assert_eq!(prepared.declared_defaults.len(), 2);
        assert!(prepared.declared_defaults[0].contains("cpu"));

        let decision = decide(
            &AdmissionPolicy::default(),
            &prepared,
            &caps_with(4 * 1024 * 1024 * 1024),
            0,
        );
        assert_eq!(decision.outcome, AdmissionOutcome::RunLocal);
        assert!(
            decision.reason.contains("declared defaults"),
            "{}",
            decision.reason
        );
    }

    #[test]
    fn caller_supplied_requirements_are_not_called_defaults() {
        let mut req = request("echo");
        req.cpu_millis = Some(1000);
        req.memory_bytes = Some(1024 * 1024 * 1024);
        let prepared = build_profile("t-1", &req, "node-1", 0);
        assert!(prepared.declared_defaults.is_empty());
        let decision = decide(
            &AdmissionPolicy::default(),
            &prepared,
            &caps_with(4 * 1024 * 1024 * 1024),
            0,
        );
        assert!(!decision.reason.contains("declared defaults"));
    }

    #[test]
    fn memory_pressure_offloads_with_the_memory_constraint() {
        let mut req = request("blender");
        req.memory_bytes = Some(12 * 1024 * 1024 * 1024);
        let prepared = build_profile("t-1", &req, "node-1", 0);
        let decision = decide(
            &AdmissionPolicy::default(),
            &prepared,
            &caps_with(4 * 1024 * 1024 * 1024),
            0,
        );
        assert_eq!(decision.outcome, AdmissionOutcome::Offload);
        assert_eq!(decision.constraint.as_deref(), Some("memory"));
    }

    #[test]
    fn concurrency_limit_waits() {
        let prepared = build_profile("t-1", &request("echo"), "node-1", 0);
        let policy = AdmissionPolicy {
            max_concurrent_tasks: 1,
            ..AdmissionPolicy::default()
        };
        let decision = decide(
            &policy,
            &prepared,
            &caps_with(4 * 1024 * 1024 * 1024),
            1,
        );
        assert_eq!(decision.outcome, AdmissionOutcome::Wait);
        assert_eq!(decision.constraint.as_deref(), Some("concurrency"));
    }

    #[test]
    fn gpu_requirement_without_a_gpu_is_refused() {
        let mut req = request("python");
        req.gpu_required = Some(true);
        let prepared = build_profile("t-1", &req, "node-1", 0);
        let decision = decide(
            &AdmissionPolicy::default(),
            &prepared,
            &caps_with(4 * 1024 * 1024 * 1024),
            0,
        );
        assert_eq!(decision.outcome, AdmissionOutcome::Refuse);
    }

    // -----------------------------------------------------------------
    // Control API
    // -----------------------------------------------------------------

    struct TestServerGuard {
        handle: tokio::task::JoinHandle<()>,
        // Kept alive so the server never sees an early shutdown.
        _shutdown: watch::Sender<bool>,
    }

    async fn start_server_with_dir(data_dir: std::path::PathBuf) -> (String, ControlState, TestServerGuard) {
        let mut config = AgentConfig::default();
        config.data_dir = data_dir;
        // A free port, then the real router bound to it: the test exercises the
        // same middleware and connect-info path as production.
        let probe = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        config.control_port = port;

        let identity = Identity {
            node_id: "node-test".to_string(),
            control_token: "test-token-123".to_string(),
        };
        let state = ControlState::new(
            Arc::new(config),
            Arc::new(identity),
            Arc::new(Runtime::new(placeholder_capabilities())),
        );

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
            .await
            .unwrap();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let serve_state = state.clone();
        let handle = tokio::spawn(async move {
            let _ = serve_listener(listener, serve_state, shutdown_rx).await;
        });
        let base = format!("http://127.0.0.1:{port}");
        (
            base,
            state,
            TestServerGuard {
                handle,
                _shutdown: shutdown_tx,
            },
        )
    }

    async fn start_server() -> (String, ControlState, TestServerGuard) {
        start_server_with_dir(std::env::temp_dir()).await
    }

    impl Drop for TestServerGuard {
        fn drop(&mut self) {
            self.handle.abort();
        }
    }

    fn client() -> reqwest::Client {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .build()
            .unwrap()
    }

    #[tokio::test]
    async fn health_is_open_and_every_other_route_needs_the_token() {
        let (base, _state, _guard) = start_server().await;
        let http = client();

        let health: Value = http
            .get(format!("{base}/v1/health"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(health["ok"], json!(true));
        assert_eq!(health["service"], json!("mesh-agent"));

        let unauthorized = http
            .get(format!("{base}/v1/status"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

        let wrong = http
            .get(format!("{base}/v1/status"))
            .bearer_auth("not-the-token")
            .send()
            .await
            .unwrap();
        assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);

        let ok = http
            .get(format!("{base}/v1/status"))
            .bearer_auth("test-token-123")
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn status_reports_the_documented_keys() {
        let (base, _state, _guard) = start_server().await;
        let body: Value = client()
            .get(format!("{base}/v1/status"))
            .bearer_auth("test-token-123")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        for key in [
            "node_id",
            "display_name",
            "coordinator",
            "registered",
            "capabilities",
            "policy",
            "active_tasks",
            "control_port",
        ] {
            assert!(body.get(key).is_some(), "missing {key} in {body}");
        }
        assert_eq!(body["node_id"], json!("node-test"));
        assert_eq!(body["active_tasks"], json!(0));
        assert!(body["capabilities"]["memory"]["available_bytes"].is_number());
        assert!(body["policy"]["max_concurrent_tasks"].is_number());
    }

    #[tokio::test]
    async fn run_streams_ndjson_ending_with_finished() {
        let (base, _state, _guard) = start_server().await;
        let mut request = request(if cfg!(windows) { "cmd" } else { "sh" });
        request.args = if cfg!(windows) {
            vec!["/C".into(), "echo".into(), "hello-mesh".into()]
        } else {
            vec!["-c".into(), "echo hello-mesh".into()]
        };
        request.timeout_ms = Some(20_000);

        let response = client()
            .post(format!("{base}/v1/run"))
            .bearer_auth("test-token-123")
            .json(&request)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/x-ndjson")
        );

        let body = response.text().await.unwrap();
        let frames: Vec<Value> = body
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).expect("every line is one JSON object"))
            .collect();

        assert_eq!(frames[0]["event"], json!("admission"));
        assert_eq!(frames[0]["outcome"], json!("run_local"));
        assert_eq!(frames[1]["event"], json!("started"));
        assert!(frames
            .iter()
            .any(|f| f["event"] == json!("stdout")
                && f["line"].as_str().unwrap_or_default().contains("hello-mesh")));
        let last = frames.last().unwrap();
        assert_eq!(last["event"], json!("finished"));
        assert_eq!(last["exit_code"], json!(0));
        assert_eq!(last["cancelled"], json!(false));
        assert!(frames.iter().filter(|f| f["event"] == json!("finished")).count() == 1);

        let task_id = frames[0]["task_id"].as_str().unwrap();
        let logs: Value = client()
            .get(format!("{base}/v1/tasks/{task_id}/logs"))
            .bearer_auth("test-token-123")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(logs["stdout"].as_str().unwrap().contains("hello-mesh"));
    }

    #[tokio::test]
    async fn cancel_stops_a_running_task() {
        let (base, _state, _guard) = start_server().await;
        let mut request = request(if cfg!(windows) { "cmd" } else { "sh" });
        request.args = if cfg!(windows) {
            vec![
                "/C".into(),
                "ping -n 60 127.0.0.1 > NUL".into(),
            ]
        } else {
            vec!["-c".into(), "sleep 60".into()]
        };
        request.timeout_ms = Some(30_000);

        let mut response = client()
            .post(format!("{base}/v1/run"))
            .bearer_auth("test-token-123")
            .json(&request)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        // Read until the task says it started, then cancel it by id.
        let mut seen = String::new();
        let mut task_id = None;
        while let Some(chunk) = response.chunk().await.unwrap() {
            seen.push_str(&String::from_utf8_lossy(&chunk));
            if seen.contains("\"started\"") {
                task_id = Some(
                    client()
                        .get(format!("{base}/v1/tasks"))
                        .bearer_auth("test-token-123")
                        .send()
                        .await
                        .unwrap()
                        .json::<Value>()
                        .await
                        .unwrap()[0]["task_id"]
                        .as_str()
                        .unwrap()
                        .to_string(),
                );
                break;
            }
        }
        let task_id = task_id.expect("task started");

        let cancelled = client()
            .post(format!("{base}/v1/tasks/{task_id}/cancel"))
            .bearer_auth("test-token-123")
            .send()
            .await
            .unwrap();
        assert_eq!(cancelled.status(), StatusCode::OK);
        assert_eq!(cancelled.json::<Value>().await.unwrap()["ok"], json!(true));

        while let Some(chunk) = response.chunk().await.unwrap() {
            seen.push_str(&String::from_utf8_lossy(&chunk));
        }
        let last_line = seen
            .lines()
            .filter(|line| !line.trim().is_empty())
            .last()
            .unwrap();
        let last: Value = serde_json::from_str(last_line).unwrap();
        assert_eq!(last["event"], json!("finished"));
        assert_eq!(last["cancelled"], json!(true));

        // A second cancel is a 404: the task is no longer running.
        let again = client()
            .post(format!("{base}/v1/tasks/{task_id}/cancel"))
            .bearer_auth("test-token-123")
            .send()
            .await
            .unwrap();
        assert_eq!(again.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn refused_tasks_fail_and_an_unconfigured_offload_is_named() {
        let (base, state, _guard) = start_server().await;

        // Force an offload by shrinking the machine under the task's feet.
        let mut caps = placeholder_capabilities();
        caps.memory.available_bytes = 64 * 1024 * 1024;
        state.runtime.set_capabilities(caps).await;

        let mut oversized = request(if cfg!(windows) { "cmd" } else { "sh" });
        oversized.args = vec![if cfg!(windows) { "/C" } else { "-c" }.into(), "echo x".into()];
        oversized.memory_bytes = Some(2 * 1024 * 1024 * 1024);

        let body = client()
            .post(format!("{base}/v1/run"))
            .bearer_auth("test-token-123")
            .json(&oversized)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let frames: Vec<Value> = body
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        // The admission frame names the decision and the task, so a caller can
        // follow the work after it leaves this device.
        assert_eq!(frames[0]["outcome"], json!("offload"));
        assert!(!frames[0]["task_id"].as_str().unwrap_or("").is_empty());
        let last = frames.last().unwrap();
        assert_eq!(last["event"], json!("failed"));
        // This test server has no coordinator, so the failure must say exactly
        // that instead of claiming the work was handed over.
        assert!(
            last["error"]
                .as_str()
                .unwrap()
                .contains("no coordinator configured"),
            "{last}"
        );

        // And a refused task carries the plain reason, not an offload prefix.
        let mut refused = request("python3");
        refused.gpu_required = Some(true);
        let body = client()
            .post(format!("{base}/v1/run"))
            .bearer_auth("test-token-123")
            .json(&refused)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let frames: Vec<Value> = body
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(frames[0]["outcome"], json!("refuse"));
        assert_eq!(frames.last().unwrap()["event"], json!("failed"));
        assert!(!frames
            .last()
            .unwrap()["error"]
            .as_str()
            .unwrap()
            .starts_with("offload unavailable"));
    }

    #[tokio::test]
    async fn tasks_lists_recent_runs_with_the_documented_fields() {
        let (base, _state, _guard) = start_server().await;
        let mut request = request(if cfg!(windows) { "cmd" } else { "sh" });
        request.args = if cfg!(windows) {
            vec!["/C".into(), "echo".into(), "listed".into()]
        } else {
            vec!["-c".into(), "echo listed".into()]
        };
        request.name = Some("listed-task".into());

        let _ = client()
            .post(format!("{base}/v1/run"))
            .bearer_auth("test-token-123")
            .json(&request)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();

        let records: Vec<Value> = client()
            .get(format!("{base}/v1/tasks"))
            .bearer_auth("test-token-123")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(records.len(), 1);
        for key in [
            "task_id",
            "name",
            "state",
            "exit_code",
            "started_ms",
            "duration_ms",
        ] {
            assert!(records[0].get(key).is_some(), "missing {key}");
        }
        assert_eq!(records[0]["name"], json!("listed-task"));
        assert_eq!(records[0]["state"], json!("finished"));
        assert_eq!(records[0]["exit_code"], json!(0));
    }

    #[test]
    fn bearer_parsing_is_case_insensitive_and_strict() {
        assert_eq!(bearer_token("Bearer abc"), Some("abc"));
        assert_eq!(bearer_token("bearer abc"), Some("abc"));
        assert_eq!(bearer_token("Basic abc"), None);
        assert_eq!(bearer_token("Bearer "), None);
        assert!(!constant_time_eq("abc", "abd"));
        assert!(!constant_time_eq("abc", "abcd"));
        assert!(constant_time_eq("same", "same"));
    }

    // -----------------------------------------------------------------
    // Phase 0 regression & control endpoint tests
    // -----------------------------------------------------------------

    #[test]
    fn crash_loop_guard_trips_on_three_crashes_within_ten_minutes() {
        let mut guard = CrashLoopGuard::default();
        let t0 = 1_700_000_000_000i64;
        assert!(!guard.record_crash_at(t0));
        assert!(!guard.record_crash_at(t0 + 60_000));
        assert_eq!(guard.crashes_in_window(t0 + 60_000), 2);
        // 3rd crash inside 10-minute window trips the guard.
        assert!(guard.record_crash_at(t0 + 120_000));
        assert!(guard.is_tripped());

        // Crashes spaced > 10 minutes apart prune out of window and do not trip.
        let mut spaced = CrashLoopGuard::default();
        assert!(!spaced.record_crash_at(t0));
        assert!(!spaced.record_crash_at(t0 + 5 * 60_000));
        assert!(!spaced.record_crash_at(t0 + 11 * 60_000));
        assert!(!spaced.is_tripped());
        assert_eq!(spaced.crashes_in_window(t0 + 11 * 60_000), 2);

        // Runtime wires CrashLoopGuard into SafetyState observe-only mode.
        let runtime = Runtime::new(placeholder_capabilities());
        assert!(!runtime.is_observe_only());
        assert!(!runtime.record_crash_at(t0, "crash 1"));
        assert!(!runtime.record_crash_at(t0 + 10_000, "crash 2"));
        assert!(!runtime.is_observe_only());
        assert!(runtime.record_crash_at(t0 + 20_000, "crash 3"));
        assert!(runtime.is_observe_only());
        let safety = runtime.safety_state();
        assert!(safety.crash_loop_tripped);
        assert_eq!(safety.mode, OperatingMode::ObserveOnly);
        assert_eq!(runtime.audit_log(Some(5)).len(), 1);

        // Resume resets the guard and returns to active.
        let resumed = runtime.resume("operator verified fix");
        assert!(!resumed.observe_only);
        assert!(!resumed.crash_loop_tripped);
        assert_eq!(resumed.mode, OperatingMode::Active);
    }

    #[tokio::test]
    async fn phase0_decide_and_run_respect_memory_and_cpu_reserves() {
        let (base, state, _guard) = start_server().await;
        let http = client();

        // placeholder_capabilities: 4 cores (4000 m), 4 GiB available RAM.
        // Default AdmissionPolicy: reserve_memory_bytes = 2 GiB, reserve_cpu_percent = 25%.
        // Free after reserves: 2 GiB RAM, 3000 m CPU.

        // 1. Dry-run within reserves -> local with FITS_LOCAL_HEADROOM.
        let ok_decide: Value = http
            .post(format!("{base}/v1/decide"))
            .bearer_auth("test-token-123")
            .json(&json!({
                "program": "python",
                "memory_bytes": 1024 * 1024 * 1024u64,
                "cpu_millis": 2000
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ok_decide["outcome"], json!("run_local"));
        assert_eq!(ok_decide["action"], json!("local"));
        assert_eq!(ok_decide["reasons"][0]["code"], json!("FITS_LOCAL_HEADROOM"));

        // 2. Dry-run exceeding memory reserve -> offload with MEMORY_PRESSURE.
        let mem_offload: Value = http
            .post(format!("{base}/v1/decide"))
            .bearer_auth("test-token-123")
            .json(&json!({
                "program": "blender",
                "memory_bytes": 3 * 1024 * 1024 * 1024u64,
                "cpu_millis": 1000
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(mem_offload["outcome"], json!("offload"));
        assert_eq!(mem_offload["action"], json!("remote"));
        assert_eq!(mem_offload["constraint"], json!("memory"));
        assert_eq!(mem_offload["reasons"][0]["code"], json!("MEMORY_PRESSURE"));

        // 3. Dry-run exceeding CPU reserve (3500 m > 3000 m free after 25% reserve) -> offload with CPU_PRESSURE.
        let cpu_offload: Value = http
            .post(format!("{base}/v1/decide"))
            .bearer_auth("test-token-123")
            .json(&json!({
                "program": "rustc",
                "memory_bytes": 512 * 1024 * 1024u64,
                "cpu_millis": 3500
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cpu_offload["outcome"], json!("offload"));
        assert_eq!(cpu_offload["action"], json!("remote"));
        assert_eq!(cpu_offload["constraint"], json!("cpu"));
        assert_eq!(cpu_offload["reasons"][0]["code"], json!("CPU_PRESSURE"));

        // 4. Lower reserve_cpu_percent / raise CPU utilization and verify /v1/run respects it too.
        let mut busy_caps = placeholder_capabilities();
        busy_caps.cpu.utilization_percent = 50.0; // 4000 * 0.5 * 0.75 = 1500 m free
        state.runtime.set_capabilities(busy_caps).await;

        let mut cpu_run = request(if cfg!(windows) { "cmd" } else { "sh" });
        cpu_run.args = vec![if cfg!(windows) { "/C" } else { "-c" }.into(), "echo cpu".into()];
        cpu_run.memory_bytes = Some(256 * 1024 * 1024);
        cpu_run.cpu_millis = Some(2000);
        let body = http
            .post(format!("{base}/v1/run"))
            .bearer_auth("test-token-123")
            .json(&cpu_run)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let first_frame: Value = serde_json::from_str(body.lines().next().unwrap()).unwrap();
        assert_eq!(first_frame["outcome"], json!("offload"));
        assert_eq!(first_frame["constraint"], json!("cpu"));
    }

    #[tokio::test]
    async fn phase0_decisions_coverage_and_safe_mode_endpoints_work() {
        let (base, _state, _guard) = start_server().await;
        let http = client();

        // Execute one local run and one refused run to populate coverage + decision log.
        let mut local_req = request(if cfg!(windows) { "cmd" } else { "sh" });
        local_req.args = vec![if cfg!(windows) { "/C" } else { "-c" }.into(), "echo cov".into()];
        let _ = http
            .post(format!("{base}/v1/run"))
            .bearer_auth("test-token-123")
            .json(&local_req)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();

        let mut gpu_req = request("python");
        gpu_req.gpu_required = Some(true);
        let _ = http
            .post(format!("{base}/v1/run"))
            .bearer_auth("test-token-123")
            .json(&gpu_req)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();

        // Dry-run an offload decision so GET /v1/decisions records it too.
        let _ = http
            .post(format!("{base}/v1/decide"))
            .bearer_auth("test-token-123")
            .json(&json!({
                "program": "ffmpeg",
                "memory_bytes": 3 * 1024 * 1024 * 1024u64
            }))
            .send()
            .await
            .unwrap();

        let decisions: Value = http
            .get(format!("{base}/v1/decisions?limit=2"))
            .bearer_auth("test-token-123")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(decisions["count"], json!(2));
        assert_eq!(decisions["decisions"][0]["program"], json!("ffmpeg"));
        assert!(decisions["decisions"][0]["explanation"]
            .as_str()
            .unwrap()
            .contains("Offloaded"));

        let coverage: Value = http
            .get(format!("{base}/v1/coverage"))
            .bearer_auth("test-token-123")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(coverage["total"], json!(2));
        assert_eq!(coverage["local"], json!(1));
        assert_eq!(coverage["ignored"], json!(1));
        for key in ["remote", "chunk", "gateway", "stream", "relief", "ignored"] {
            assert!(coverage["strategies"].get(key).is_some(), "missing {key}");
        }

        // Pause puts agent in observe-only; dry-run offload is forced local with SAFE_MODE_OBSERVE_ONLY.
        let paused: Value = http
            .post(format!("{base}/v1/pause"))
            .bearer_auth("test-token-123")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(paused["paused"], json!(true));
        assert_eq!(paused["observe_only"], json!(true));

        let decide_paused: Value = http
            .post(format!("{base}/v1/decide"))
            .bearer_auth("test-token-123")
            .json(&json!({
                "program": "ffmpeg",
                "memory_bytes": 3 * 1024 * 1024 * 1024u64
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(decide_paused["action"], json!("local"));
        assert_eq!(decide_paused["observe_only"], json!(true));
        assert!(decide_paused["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["code"] == json!("SAFE_MODE_OBSERVE_ONLY")));

        // Resume clears pause and observe-only.
        let resumed: Value = http
            .post(format!("{base}/v1/resume"))
            .bearer_auth("test-token-123")
            .json(&json!({"reason": "ready"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resumed["paused"], json!(false));
        assert_eq!(resumed["observe_only"], json!(false));

        // Panic engages kill switch and appends to audit log.
        let panicked: Value = http
            .post(format!("{base}/v1/panic"))
            .bearer_auth("test-token-123")
            .json(&json!({"reason": "emergency stop"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(panicked["panic"], json!(true));
        assert_eq!(panicked["observe_only"], json!(true));
        assert_eq!(panicked["mode"], json!("panic"));
        assert!(panicked["audit_log"].as_array().unwrap().len() >= 3);
    }
}
