//! Phase 6 Class C interactive stream tier (`mesh-stream`).
//!
//! Orchestrates Sunshine / Apollo + SudoVDA virtual displays and Moonlight
//! launches with strict worker readiness, link gates, anti-cheat safeguards,
//! degradation warnings, and clean teardown.

pub mod orchestrator;

use thiserror::Error;
use uuid::Uuid;

pub use orchestrator::{
    detect_kernel_anticheat, match_virtual_display, AntiCheatKind, DegradeWarning,
    DisplayGeometry, HardwareEncoder, MoonlightLaunchSpec, SessionLifecycleState, StreamCodec,
    StreamHostKind, StreamLaunchRequest, StreamOrchestrator, StreamSession, TeardownReport,
    VirtualDisplaySpec, WorkerReadinessReport, WorkerStreamCapabilities, MAX_STREAM_RTT_MS,
    MIN_STREAM_BANDWIDTH_MBPS, WARN_ENCODE_LATENCY_MS,
};

/// Errors produced by `mesh-stream`.
#[derive(Debug, Error)]
pub enum StreamError {
    #[error("kernel anti-cheat '{engine}' blocked by default: {reason}")]
    KernelAntiCheatBlocked { engine: String, reason: String },
    #[error("no stream-ready worker found: {0}")]
    NoReadyWorker(String),
    #[error("stream session not found: {0}")]
    SessionNotFound(Uuid),
    #[error("stream session already stopped: {0}")]
    SessionAlreadyStopped(Uuid),
}
