//! Phase 6 Class C Interactive Stream Tier orchestrator (`mesh-stream`).
//!
//! Handles worker readiness checks (Sunshine/Apollo, NVENC/AMF/QSV hardware
//! encoder, unlocked interactive session, app installed, explicit stream
//! consent), link gate (RTT < 20 ms, BW >= 30 Mbit/s), anti-cheat safeguard
//! (skips kernel anti-cheat by default, overridable), SudoVDA virtual display
//! resolution matching, Moonlight client launch specification, degradation
//! warnings (no silent mid-session migration), and clean teardown.

use std::collections::HashMap;

use mesh_classifier::{classify, ClassifyInput};
use mesh_types::v2::{NodeAd, TaskClass};
use mesh_types::NodeId;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use uuid::Uuid;

use crate::StreamError;

/// Maximum RTT allowed for Class C interactive streaming (< 20 ms).
pub const MAX_STREAM_RTT_MS: f32 = 20.0;

/// Minimum link bandwidth required for Class C interactive streaming (>= 30 Mbit/s).
pub const MIN_STREAM_BANDWIDTH_MBPS: f64 = 30.0;

/// Encode latency threshold above which a degradation warning is raised.
pub const WARN_ENCODE_LATENCY_MS: f32 = 16.0;

/// Supported streaming host servers on workers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamHostKind {
    Apollo,
    Sunshine,
}

/// Supported hardware video encoders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HardwareEncoder {
    Nvenc,
    Amf,
    Qsv,
}

impl HardwareEncoder {
    pub fn parse_label(raw: &str) -> Option<Self> {
        let lower = raw.trim().to_ascii_lowercase();
        if lower.contains("nvenc") || lower.contains("nvidia") {
            Some(Self::Nvenc)
        } else if lower.contains("amf") || lower.contains("vce") || lower.contains("amd") {
            Some(Self::Amf)
        } else if lower.contains("qsv") || lower.contains("quicksync") || lower.contains("intel") {
            Some(Self::Qsv)
        } else {
            None
        }
    }

    pub fn preference_rank(self) -> u8 {
        match self {
            Self::Nvenc => 3,
            Self::Amf => 2,
            Self::Qsv => 1,
        }
    }
}

/// Video codec preference for Moonlight / Sunshine / Apollo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum StreamCodec {
    H264,
    #[default]
    Hevc,
    Av1,
}

impl StreamCodec {
    pub fn moonlight_flag(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::Hevc => "HEVC",
            Self::Av1 => "AV1",
        }
    }
}

/// Known kernel anti-cheat engines that may fail or flag a machine when streamed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AntiCheatKind {
    None,
    EasyAntiCheat,
    BattlEye,
    Vanguard,
    Ricochet,
    GameGuard,
    CustomKernel(String),
}

impl AntiCheatKind {
    pub fn is_kernel(&self) -> bool {
        !matches!(self, Self::None)
    }

    pub fn display_name(&self) -> &str {
        match self {
            Self::None => "none",
            Self::EasyAntiCheat => "EasyAntiCheat",
            Self::BattlEye => "BattlEye",
            Self::Vanguard => "Riot Vanguard",
            Self::Ricochet => "RICOCHET",
            Self::GameGuard => "nProtect GameGuard",
            Self::CustomKernel(name) => name.as_str(),
        }
    }
}

/// Detect known kernel anti-cheat signatures from app name, executable, or manifest tags.
pub fn detect_kernel_anticheat(
    app_name: &str,
    exe_name: Option<&str>,
    tags: &[String],
) -> AntiCheatKind {
    let mut haystacks = vec![app_name.to_ascii_lowercase()];
    if let Some(exe) = exe_name {
        haystacks.push(exe.to_ascii_lowercase());
    }
    for tag in tags {
        haystacks.push(tag.to_ascii_lowercase());
    }

    let joined = haystacks.join(" ");
    if joined.contains("easyanticheat") || joined.contains("eac") {
        return AntiCheatKind::EasyAntiCheat;
    }
    if joined.contains("battleye") || joined.contains("beservice") {
        return AntiCheatKind::BattlEye;
    }
    if joined.contains("vanguard") || joined.contains("vgk") || joined.contains("valorant") {
        return AntiCheatKind::Vanguard;
    }
    if joined.contains("ricochet") {
        return AntiCheatKind::Ricochet;
    }
    if joined.contains("gameguard") || joined.contains("nprotect") {
        return AntiCheatKind::GameGuard;
    }
    if joined.contains("kernel-anticheat") || joined.contains("kernel_anticheat") {
        return AntiCheatKind::CustomKernel("kernel anti-cheat".into());
    }
    AntiCheatKind::None
}

/// Initiator display geometry requested for virtual display matching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayGeometry {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub hdr: bool,
}

impl Default for DisplayGeometry {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            refresh_hz: 60,
            hdr: false,
        }
    }
}

/// SudoVDA (or Sunshine display) virtual display profile matched to the initiator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualDisplaySpec {
    pub backend: String,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub hdr: bool,
    pub matched_initiator_exactly: bool,
}

/// Build a SudoVDA virtual display configuration matched to the initiator's display.
pub fn match_virtual_display(
    initiator: DisplayGeometry,
    host_kind: StreamHostKind,
    sudovda_available: bool,
) -> VirtualDisplaySpec {
    let width = initiator.width.clamp(640, 7680);
    let height = initiator.height.clamp(480, 4320);
    let refresh_hz = initiator.refresh_hz.clamp(30, 240);
    let exact = width == initiator.width && height == initiator.height && refresh_hz == initiator.refresh_hz;

    let backend = match (host_kind, sudovda_available) {
        (StreamHostKind::Apollo, true) => "SudoVDA".to_string(),
        (StreamHostKind::Apollo, false) => "ApolloFallbackDisplay".to_string(),
        (StreamHostKind::Sunshine, true) => "SudoVDA-Shim".to_string(),
        (StreamHostKind::Sunshine, false) => "PhysicalOrVirtualDisplay".to_string(),
    };

    VirtualDisplaySpec {
        backend,
        width,
        height,
        refresh_hz,
        hdr: initiator.hdr,
        matched_initiator_exactly: exact,
    }
}

/// Readiness & capability snapshot for a candidate stream worker.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerStreamCapabilities {
    pub node_id: NodeId,
    pub endpoint_host: String,
    pub online: bool,
    pub trusted: bool,
    pub quarantined: bool,
    pub host_kind: Option<StreamHostKind>,
    pub host_healthy: bool,
    pub sudovda_available: bool,
    pub encoders: Vec<HardwareEncoder>,
    pub session_unlocked: bool,
    pub explicit_stream_consent: bool,
    pub installed_apps: Vec<String>,
    pub active_virtual_displays: u32,
    pub max_virtual_displays: u32,
    pub rtt_ms: f32,
    pub bandwidth_mbps: f64,
    pub reliability: f32,
    pub owner_impact: f32,
}

/// Host-side streaming server probe metadata passed to [`WorkerStreamCapabilities::from_node_ad`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerHostProbe {
    pub endpoint_host: String,
    pub host_kind: Option<StreamHostKind>,
    pub host_healthy: bool,
    pub sudovda_available: bool,
    pub installed_apps: Vec<String>,
    pub active_virtual_displays: u32,
}

impl WorkerStreamCapabilities {
    /// Construct worker stream readiness view from a `NodeAd` plus host probe metadata.
    pub fn from_node_ad(
        ad: &NodeAd,
        origin_node_id: &NodeId,
        probe: WorkerHostProbe,
    ) -> Self {
        let mut encoders = Vec::new();
        for gpu in &ad.gpus {
            for label in &gpu.encoders {
                if let Some(enc) = HardwareEncoder::parse_label(label) {
                    if !encoders.contains(&enc) {
                        encoders.push(enc);
                    }
                }
            }
        }

        let (rtt_ms, bandwidth_mbps) = if let Some(link) = ad
            .net
            .peer_links
            .iter()
            .find(|l| &l.peer_id == origin_node_id)
        {
            (link.rtt_ms, link.bandwidth_bps as f64 / 1_000_000.0)
        } else {
            (999.0, 0.0)
        };

        let owner_impact = if ad.owner.fullscreen || ad.owner.idle_secs < 15 {
            0.8
        } else {
            0.1
        };

        Self {
            node_id: ad.node_id.clone(),
            endpoint_host: probe.endpoint_host,
            online: ad.online,
            trusted: ad.trusted,
            quarantined: ad.quarantined,
            host_kind: probe.host_kind,
            host_healthy: probe.host_healthy,
            sudovda_available: probe.sudovda_available,
            encoders,
            session_unlocked: !ad.owner.locked,
            explicit_stream_consent: ad.owner.allow_stream_sessions,
            installed_apps: probe.installed_apps,
            active_virtual_displays: probe.active_virtual_displays,
            max_virtual_displays: 1,
            rtt_ms,
            bandwidth_mbps,
            reliability: ad.reliability.clamp(0.0, 1.0),
            owner_impact,
        }
    }
}

/// Detailed readiness report for a single worker.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerReadinessReport {
    pub node_id: NodeId,
    pub ready: bool,
    pub failure_reasons: Vec<String>,
    pub selected_encoder: Option<HardwareEncoder>,
    pub score: f32,
}

/// Incoming Class C stream orchestration request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamLaunchRequest {
    pub app_name: String,
    pub executable_name: Option<String>,
    pub app_tags: Vec<String>,
    pub anti_cheat_override: Option<AntiCheatKind>,
    /// Default `false`: kernel anti-cheat titles are skipped unless explicitly overridden.
    pub allow_kernel_anticheat: bool,
    pub initiator_display: DisplayGeometry,
    pub preferred_codec: StreamCodec,
    pub moonlight_binary: Option<String>,
}

/// Moonlight client launch command specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoonlightLaunchSpec {
    pub binary: String,
    pub host_endpoint: String,
    pub app_name: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub codec: StreamCodec,
    pub args: Vec<String>,
}

impl MoonlightLaunchSpec {
    pub fn build(
        binary: impl Into<String>,
        host_endpoint: impl Into<String>,
        app_name: impl Into<String>,
        display: &VirtualDisplaySpec,
        bandwidth_mbps: f64,
        codec: StreamCodec,
    ) -> Self {
        let binary = binary.into();
        let host_endpoint = host_endpoint.into();
        let app_name = app_name.into();
        // Reserve ~30% link headroom, cap at 80 Mbps for LAN streams.
        let bitrate_kbps = ((bandwidth_mbps * 0.70 * 1000.0) as u32).clamp(10_000, 80_000);
        let args = vec![
            "stream".to_string(),
            host_endpoint.clone(),
            app_name.clone(),
            "--resolution".to_string(),
            format!("{}x{}", display.width, display.height),
            "--fps".to_string(),
            display.refresh_hz.to_string(),
            "--bitrate".to_string(),
            bitrate_kbps.to_string(),
            "--video-codec".to_string(),
            codec.moonlight_flag().to_string(),
            "--quit-after".to_string(),
        ];
        Self {
            binary,
            host_endpoint,
            app_name,
            width: display.width,
            height: display.height,
            fps: display.refresh_hz,
            bitrate_kbps,
            codec,
            args,
        }
    }
}

/// Runtime warning emitted when stream link or encode quality degrades.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DegradeWarning {
    pub reason: String,
    pub rtt_ms: f32,
    pub bandwidth_mbps: f64,
    pub encode_latency_ms: f32,
    pub dropped_frames_pct: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SessionLifecycleState {
    Active,
    Degraded(DegradeWarning),
    Stopped,
}

/// Active or completed Class C streaming session tracked by `StreamOrchestrator`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamSession {
    pub session_id: Uuid,
    pub worker_node_id: NodeId,
    pub host_kind: StreamHostKind,
    pub encoder: HardwareEncoder,
    pub app_name: String,
    pub virtual_display: VirtualDisplaySpec,
    pub moonlight: MoonlightLaunchSpec,
    pub state: SessionLifecycleState,
    pub anti_cheat_bypassed: bool,
    pub worker_score: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeardownReport {
    pub session_id: Uuid,
    pub worker_node_id: NodeId,
    pub released_virtual_display: bool,
    pub host_stop_command: String,
}

/// Orchestrates Phase 6 Class C streaming sessions.
#[derive(Debug, Default)]
pub struct StreamOrchestrator {
    sessions: HashMap<Uuid, StreamSession>,
    active_displays_by_worker: HashMap<String, u32>,
}

impl StreamOrchestrator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Check all readiness and link gates for a single worker without side effects.
    pub fn check_worker_readiness(
        &self,
        worker: &WorkerStreamCapabilities,
        app_name: &str,
    ) -> WorkerReadinessReport {
        let mut reasons = Vec::new();

        if !worker.online {
            reasons.push("worker is offline".into());
        }
        if !worker.trusted {
            reasons.push("worker is not trusted".into());
        }
        if worker.quarantined {
            reasons.push("worker is quarantined".into());
        }
        match (worker.host_kind, worker.host_healthy) {
            (None, _) => reasons.push("neither Apollo nor Sunshine is installed".into()),
            (Some(kind), false) => {
                reasons.push(format!("{kind:?} stream host service is not healthy"))
            }
            (Some(_), true) => {}
        }

        let selected_encoder = worker
            .encoders
            .iter()
            .copied()
            .max_by_key(|e| e.preference_rank());
        if selected_encoder.is_none() {
            reasons.push("no hardware encoder available (requires NVENC, AMF, or QSV)".into());
        }

        if !worker.session_unlocked {
            reasons.push("worker interactive session is locked".into());
        }
        if !worker.explicit_stream_consent {
            reasons.push("worker owner has not granted explicit stream consent".into());
        }

        let app_norm = app_name.trim().to_ascii_lowercase();
        let has_app = worker
            .installed_apps
            .iter()
            .any(|a| a.trim().to_ascii_lowercase() == app_norm);
        if !has_app {
            reasons.push(format!("application '{app_name}' is not installed on worker"));
        }

        let active_tracked = self
            .active_displays_by_worker
            .get(&worker.node_id.0)
            .copied()
            .unwrap_or(0)
            .max(worker.active_virtual_displays);
        if active_tracked >= worker.max_virtual_displays.max(1) {
            reasons.push("worker virtual display slot already occupied".into());
        }

        if worker.rtt_ms >= MAX_STREAM_RTT_MS {
            reasons.push(format!(
                "link RTT {:.1} ms exceeds limit (< {:.0} ms)",
                worker.rtt_ms, MAX_STREAM_RTT_MS
            ));
        }
        if worker.bandwidth_mbps < MIN_STREAM_BANDWIDTH_MBPS {
            reasons.push(format!(
                "link bandwidth {:.1} Mbps below minimum ({:.0} Mbps)",
                worker.bandwidth_mbps, MIN_STREAM_BANDWIDTH_MBPS
            ));
        }

        let ready = reasons.is_empty();
        let score = if ready {
            score_stream_worker(worker, selected_encoder.unwrap_or(HardwareEncoder::Qsv))
        } else {
            0.0
        };

        WorkerReadinessReport {
            node_id: worker.node_id.clone(),
            ready,
            failure_reasons: reasons,
            selected_encoder,
            score,
        }
    }

    /// Evaluate anti-cheat, readiness, and link gates across workers, then start a stream session.
    pub fn plan_and_start(
        &mut self,
        req: &StreamLaunchRequest,
        workers: &[WorkerStreamCapabilities],
    ) -> Result<StreamSession, StreamError> {
        // 1. Anti-cheat compatibility safeguard (skipped by default, overridable via flag).
        let anti_cheat = req.anti_cheat_override.clone().unwrap_or_else(|| {
            let detected = detect_kernel_anticheat(
                &req.app_name,
                req.executable_name.as_deref(),
                &req.app_tags,
            );
            if detected.is_kernel() {
                detected
            } else if let Some(exe) = req.executable_name.as_deref() {
                let res = classify(&ClassifyInput::for_exe(exe));
                if res.class == TaskClass::D && res.reason.contains("anti-cheat") {
                    AntiCheatKind::CustomKernel(res.reason)
                } else {
                    AntiCheatKind::None
                }
            } else {
                AntiCheatKind::None
            }
        });
        if anti_cheat.is_kernel() && !req.allow_kernel_anticheat {
            return Err(StreamError::KernelAntiCheatBlocked {
                engine: anti_cheat.display_name().to_string(),
                reason: format!(
                    "Skipped by default: '{}' uses kernel anti-cheat ({}) which may refuse to run or flag the machine; override with allow_kernel_anticheat=true",
                    req.app_name,
                    anti_cheat.display_name()
                ),
            });
        }

        // 2. Check readiness + link gate across all workers and rank by Class C weights.
        let mut reports: Vec<(WorkerReadinessReport, &WorkerStreamCapabilities)> = workers
            .iter()
            .map(|w| (self.check_worker_readiness(w, &req.app_name), w))
            .collect();

        let ready: Vec<(WorkerReadinessReport, &WorkerStreamCapabilities)> = reports
            .drain(..)
            .filter(|(r, _)| r.ready)
            .collect();

        if ready.is_empty() {
            let diagnostics: Vec<String> = workers
                .iter()
                .map(|w| {
                    let rep = self.check_worker_readiness(w, &req.app_name);
                    format!("{}: {}", w.node_id.0, rep.failure_reasons.join("; "))
                })
                .collect();
            return Err(StreamError::NoReadyWorker(diagnostics.join(" | ")));
        }

        let mut sorted = ready;
        sorted.sort_by(|a, b| {
            b.0.score
                .total_cmp(&a.0.score)
                .then_with(|| a.1.node_id.0.cmp(&b.1.node_id.0))
        });

        let (best_report, best_worker) = sorted.remove(0);
        let host_kind = best_worker.host_kind.unwrap_or(StreamHostKind::Sunshine);
        let encoder = best_report
            .selected_encoder
            .unwrap_or(HardwareEncoder::Nvenc);

        let virtual_display = match_virtual_display(
            req.initiator_display,
            host_kind,
            best_worker.sudovda_available,
        );
        let moonlight_bin = req
            .moonlight_binary
            .clone()
            .unwrap_or_else(|| "Moonlight.exe".to_string());
        let moonlight = MoonlightLaunchSpec::build(
            moonlight_bin,
            best_worker.endpoint_host.clone(),
            req.app_name.clone(),
            &virtual_display,
            best_worker.bandwidth_mbps,
            req.preferred_codec,
        );

        let session_id = Uuid::new_v4();
        let session = StreamSession {
            session_id,
            worker_node_id: best_worker.node_id.clone(),
            host_kind,
            encoder,
            app_name: req.app_name.clone(),
            virtual_display,
            moonlight,
            state: SessionLifecycleState::Active,
            anti_cheat_bypassed: anti_cheat.is_kernel() && req.allow_kernel_anticheat,
            worker_score: best_report.score,
        };

        *self
            .active_displays_by_worker
            .entry(best_worker.node_id.0.clone())
            .or_insert(0) += 1;
        self.sessions.insert(session_id, session.clone());

        info!(
            session_id = %session_id,
            worker = %session.worker_node_id,
            app = %session.app_name,
            host = ?session.host_kind,
            encoder = ?session.encoder,
            display = %format!("{}x{}@{}Hz", session.virtual_display.width, session.virtual_display.height, session.virtual_display.refresh_hz),
            "started Class C stream session"
        );

        Ok(session)
    }

    /// Evaluate live telemetry for an active stream session and emit a warning on degradation.
    /// Never silently switches machines (Section 11.5).
    pub fn record_telemetry(
        &mut self,
        session_id: Uuid,
        rtt_ms: f32,
        bandwidth_mbps: f64,
        encode_latency_ms: f32,
        dropped_frames_pct: f32,
    ) -> Result<Option<DegradeWarning>, StreamError> {
        let session = self
            .sessions
            .get_mut(&session_id)
            .ok_or(StreamError::SessionNotFound(session_id))?;

        if matches!(session.state, SessionLifecycleState::Stopped) {
            return Err(StreamError::SessionAlreadyStopped(session_id));
        }

        let mut problems = Vec::new();
        if rtt_ms >= MAX_STREAM_RTT_MS {
            problems.push(format!("RTT {:.1} ms >= 20 ms", rtt_ms));
        }
        if bandwidth_mbps < MIN_STREAM_BANDWIDTH_MBPS {
            problems.push(format!("bandwidth {:.1} Mbps < 30 Mbps", bandwidth_mbps));
        }
        if encode_latency_ms > WARN_ENCODE_LATENCY_MS {
            problems.push(format!(
                "encode latency {:.1} ms > {:.0} ms",
                encode_latency_ms, WARN_ENCODE_LATENCY_MS
            ));
        }
        if dropped_frames_pct > 2.0 {
            problems.push(format!("dropped frames {:.1}% > 2%", dropped_frames_pct));
        }

        if problems.is_empty() {
            session.state = SessionLifecycleState::Active;
            return Ok(None);
        }

        let warning = DegradeWarning {
            reason: problems.join("; "),
            rtt_ms,
            bandwidth_mbps,
            encode_latency_ms,
            dropped_frames_pct,
        };
        warn!(
            session_id = %session_id,
            worker = %session.worker_node_id,
            reason = %warning.reason,
            "Class C stream degraded (no silent migration)"
        );
        session.state = SessionLifecycleState::Degraded(warning.clone());
        Ok(Some(warning))
    }

    /// Tear down an active stream session and release the worker's virtual display slot.
    pub fn teardown(&mut self, session_id: Uuid) -> Result<TeardownReport, StreamError> {
        let session = self
            .sessions
            .get_mut(&session_id)
            .ok_or(StreamError::SessionNotFound(session_id))?;

        if matches!(session.state, SessionLifecycleState::Stopped) {
            return Err(StreamError::SessionAlreadyStopped(session_id));
        }

        session.state = SessionLifecycleState::Stopped;
        if let Some(cnt) = self.active_displays_by_worker.get_mut(&session.worker_node_id.0) {
            *cnt = cnt.saturating_sub(1);
        }

        let host_stop_command = match session.host_kind {
            StreamHostKind::Apollo => format!("apollo-cli stop-app \"{}\"", session.app_name),
            StreamHostKind::Sunshine => format!("sunshine-cli close-app \"{}\"", session.app_name),
        };

        Ok(TeardownReport {
            session_id,
            worker_node_id: session.worker_node_id.clone(),
            released_virtual_display: true,
            host_stop_command,
        })
    }

    pub fn session(&self, session_id: Uuid) -> Option<&StreamSession> {
        self.sessions.get(&session_id)
    }
}

fn score_stream_worker(worker: &WorkerStreamCapabilities, encoder: HardwareEncoder) -> f32 {
    // Section 10.4 Class C weights:
    // w_time = 0.20, w_owner = 0.20, w_reliability = 0.10, w_latency_encoder = 0.50
    let rtt_score = (1.0 - (worker.rtt_ms / MAX_STREAM_RTT_MS)).clamp(0.0, 1.0);
    let bw_score = ((worker.bandwidth_mbps / 150.0) as f32).clamp(0.0, 1.0);
    let enc_score = match encoder {
        HardwareEncoder::Nvenc => 1.0,
        HardwareEncoder::Amf => 0.85,
        HardwareEncoder::Qsv => 0.75,
    };
    let vda_bonus = if worker.host_kind == Some(StreamHostKind::Apollo) && worker.sudovda_available {
        0.10
    } else {
        0.0
    };

    let s_time = 0.5 * rtt_score + 0.5 * bw_score;
    let s_owner = (1.0 - worker.owner_impact).clamp(0.0, 1.0);
    let s_reliability = worker.reliability.clamp(0.0, 1.0);
    let s_latency_enc = (0.45 * rtt_score + 0.25 * bw_score + 0.20 * enc_score + vda_bonus).clamp(0.0, 1.0);

    0.20 * s_time + 0.20 * s_owner + 0.10 * s_reliability + 0.50 * s_latency_enc
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready_worker(id: &str) -> WorkerStreamCapabilities {
        WorkerStreamCapabilities {
            node_id: NodeId(id.into()),
            endpoint_host: "192.168.1.25".into(),
            online: true,
            trusted: true,
            quarantined: false,
            host_kind: Some(StreamHostKind::Apollo),
            host_healthy: true,
            sudovda_available: true,
            encoders: vec![HardwareEncoder::Nvenc],
            session_unlocked: true,
            explicit_stream_consent: true,
            installed_apps: vec!["Blender".into(), "Cyberpunk 2077".into(), "Valorant".into()],
            active_virtual_displays: 0,
            max_virtual_displays: 1,
            rtt_ms: 4.5,
            bandwidth_mbps: 120.0,
            reliability: 0.99,
            owner_impact: 0.1,
        }
    }

    fn base_req(app: &str) -> StreamLaunchRequest {
        StreamLaunchRequest {
            app_name: app.into(),
            executable_name: None,
            app_tags: vec![],
            anti_cheat_override: None,
            allow_kernel_anticheat: false,
            initiator_display: DisplayGeometry {
                width: 2560,
                height: 1440,
                refresh_hz: 120,
                hdr: true,
            },
            preferred_codec: StreamCodec::Hevc,
            moonlight_binary: None,
        }
    }

    #[test]
    fn enforces_all_readiness_and_link_gates() {
        let orch = StreamOrchestrator::new();

        // Missing consent, locked session, missing encoder, slow RTT, low BW, missing app.
        let mut bad = ready_worker("bad-worker");
        bad.explicit_stream_consent = false;
        bad.session_unlocked = false;
        bad.encoders.clear();
        bad.rtt_ms = 25.0;
        bad.bandwidth_mbps = 20.0;
        bad.installed_apps.clear();

        let rep = orch.check_worker_readiness(&bad, "Blender");
        assert!(!rep.ready);
        assert!(rep.failure_reasons.len() >= 6, "{:?}", rep.failure_reasons);
    }

    #[test]
    fn skips_kernel_anticheat_by_default_and_allows_explicit_override() {
        let mut orch = StreamOrchestrator::new();
        let w = ready_worker("gpu-rig");
        let mut req = base_req("Valorant");

        let err = orch
            .plan_and_start(&req, std::slice::from_ref(&w))
            .unwrap_err();
        match err {
            StreamError::KernelAntiCheatBlocked { engine, reason } => {
                assert_eq!(engine, "Riot Vanguard");
                assert!(reason.contains("allow_kernel_anticheat=true"));
            }
            other => panic!("expected KernelAntiCheatBlocked, got {other:?}"),
        }

        req.allow_kernel_anticheat = true;
        let session = orch.plan_and_start(&req, &[w]).unwrap();
        assert!(session.anti_cheat_bypassed);
        assert_eq!(session.virtual_display.backend, "SudoVDA");
        assert_eq!(session.virtual_display.width, 2560);
        assert_eq!(session.virtual_display.height, 1440);
        assert_eq!(session.virtual_display.refresh_hz, 120);
        assert!(session.moonlight.args.contains(&"2560x1440".to_string()));
    }

    #[test]
    fn handles_degradation_warnings_and_clean_teardown() {
        let mut orch = StreamOrchestrator::new();
        let w = ready_worker("gpu-rig");
        let req = base_req("Blender");

        let session = orch
            .plan_and_start(&req, std::slice::from_ref(&w))
            .unwrap();
        // Second concurrent session on same 1-display host is blocked until teardown.
        assert!(orch
            .plan_and_start(&req, std::slice::from_ref(&w))
            .is_err());

        // Degraded link triggers explicit warning without migrating machines.
        let warn = orch
            .record_telemetry(session.session_id, 28.0, 22.0, 21.0, 4.0)
            .unwrap()
            .expect("degrade warning expected");
        assert!(warn.reason.contains("RTT"));
        assert!(warn.reason.contains("bandwidth"));
        assert_eq!(
            orch.session(session.session_id).unwrap().worker_node_id,
            NodeId("gpu-rig".into())
        );

        let teardown = orch.teardown(session.session_id).unwrap();
        assert!(teardown.released_virtual_display);
        assert!(orch.plan_and_start(&req, &[w]).is_ok());
    }
}
