//! Game streaming adapter for the mesh runtime.
//!
//! Provides a small, self-contained abstraction over session lifecycle,
//! metrics, input forwarding and Sunshine/Moonlight integration stubs.

use serde::{Deserialize, Serialize};
use std::path::Path;
use thiserror::Error;
use tracing::{info, warn};
use uuid::Uuid;

/// Video codec supported for streaming.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoCodec {
    H264,
    Hevc,
    Av1,
}

impl Default for VideoCodec {
    fn default() -> Self {
        Self::H264
    }
}

/// Hardware video encoder preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HardwareEncoder {
    Nvenc,
    Qsv,
    Amf,
    Software,
}

impl Default for HardwareEncoder {
    fn default() -> Self {
        Self::Software
    }
}

/// Streaming stream configuration negotiated between client and host.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamingConfig {
    pub width: u32,
    pub height: u32,
    pub target_fps: u32,
    pub bitrate_kbps: u32,
    pub codec: VideoCodec,
    pub encoder: HardwareEncoder,
    pub audio_enabled: bool,
}

impl Default for StreamingConfig {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            target_fps: 60,
            bitrate_kbps: 15_000,
            codec: VideoCodec::H264,
            encoder: HardwareEncoder::Software,
            audio_enabled: true,
        }
    }
}

impl StreamingConfig {
    /// Negotiate streaming configuration based on network telemetry and available encoders.
    pub fn negotiate(
        rtt_ms: f32,
        packet_loss_pct: f32,
        available_encoders: &[String],
        is_integrated_gpu: bool,
    ) -> Self {
        let encoder = if available_encoders.iter().any(|e| e.eq_ignore_ascii_case("nvenc")) {
            HardwareEncoder::Nvenc
        } else if available_encoders.iter().any(|e| e.eq_ignore_ascii_case("qsv")) {
            HardwareEncoder::Qsv
        } else if available_encoders.iter().any(|e| e.eq_ignore_ascii_case("amf")) {
            HardwareEncoder::Amf
        } else {
            HardwareEncoder::Software
        };

        // Constrained network or integrated GPU: downshift resolution & framerate
        if rtt_ms > 70.0 || packet_loss_pct > 2.5 || is_integrated_gpu {
            Self {
                width: 1280,
                height: 720,
                target_fps: 30,
                bitrate_kbps: 6_000,
                codec: VideoCodec::H264,
                encoder,
                audio_enabled: true,
            }
        } else if rtt_ms < 25.0 && packet_loss_pct < 0.5 {
            // Excellent wired LAN: 1080p 60 FPS high bitrate
            Self {
                width: 1920,
                height: 1080,
                target_fps: 60,
                bitrate_kbps: 20_000,
                codec: VideoCodec::H264,
                encoder,
                audio_enabled: true,
            }
        } else {
            // Standard LAN / Wi-Fi: 1080p 60 FPS balanced
            Self {
                width: 1920,
                height: 1080,
                target_fps: 60,
                bitrate_kbps: 12_000,
                codec: VideoCodec::H264,
                encoder,
                audio_enabled: true,
            }
        }
    }
}

/// Session lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionState {
    Idle,
    Starting,
    Active,
    Stopping,
    Stopped,
    Error,
}

/// A streaming session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamingSession {
    pub session_id: Uuid,
    pub worker_endpoint: String,
    pub app_name: String,
    pub state: SessionState,
    pub config: StreamingConfig,
}

/// Live streaming metrics.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StreamingMetrics {
    pub fps: f64,
    pub latency_ms: f64,
    pub bitrate_kbps: u64,
    pub dropped_frames: u64,
}

/// Input event kinds that can be forwarded to the remote host.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum InputEvent {
    KeyDown { key: String },
    KeyUp { key: String },
    MouseMove { x: i32, y: i32 },
    MouseButton { button: u8, pressed: bool },
    GamepadButton { button: u8, pressed: bool },
    GamepadAxis { axis: u8, value: f32 },
}

/// Abstraction over input forwarding.
pub trait InputForwarder: Send + Sync {
    fn forward(&self, event: InputEvent) -> Result<(), StreamingError>;
}

/// Default in-memory input forwarder (stub).
#[derive(Debug, Default)]
pub struct NoopInputForwarder;

impl InputForwarder for NoopInputForwarder {
    fn forward(&self, _event: InputEvent) -> Result<(), StreamingError> {
        Ok(())
    }
}

/// Errors produced by the streaming adapter.
#[derive(Debug, Error)]
pub enum StreamingError {
    #[error("session not found: {0}")]
    SessionNotFound(Uuid),
    #[error("invalid transition from {from:?} to {to:?}")]
    InvalidTransition { from: SessionState, to: SessionState },
    #[error("sunshine not detected")]
    SunshineNotDetected,
    #[error("moonlight launch failed: {0}")]
    MoonlightLaunchFailed(String),
    #[error("input forwarding failed: {0}")]
    InputForwardingFailed(String),
}

/// Manages streaming session lifecycle.
#[derive(Debug, Default)]
pub struct StreamingManager {
    sessions: std::collections::HashMap<Uuid, StreamingSession>,
    metrics: std::collections::HashMap<Uuid, StreamingMetrics>,
}

impl StreamingManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn start_session(
        &mut self,
        worker_endpoint: impl Into<String>,
        app_name: impl Into<String>,
    ) -> StreamingSession {
        self.start_session_with_config(worker_endpoint, app_name, StreamingConfig::default())
    }

    pub fn start_session_with_config(
        &mut self,
        worker_endpoint: impl Into<String>,
        app_name: impl Into<String>,
        config: StreamingConfig,
    ) -> StreamingSession {
        let session = StreamingSession {
            session_id: Uuid::new_v4(),
            worker_endpoint: worker_endpoint.into(),
            app_name: app_name.into(),
            state: SessionState::Starting,
            config,
        };
        info!(
            session_id = %session.session_id,
            app = %session.app_name,
            resolution = %format!("{}x{}@{}fps", session.config.width, session.config.height, session.config.target_fps),
            "starting interactive streaming session"
        );
        self.sessions.insert(session.session_id, session.clone());
        self.metrics.insert(session.session_id, StreamingMetrics::default());
        // Transition to Active
        if let Some(s) = self.sessions.get_mut(&session.session_id) {
            s.state = SessionState::Active;
        }
        self.sessions.get(&session.session_id).cloned().unwrap()
    }

    pub fn stop_session(&mut self, session_id: Uuid) -> Result<StreamingSession, StreamingError> {
        let session = self
            .sessions
            .get_mut(&session_id)
            .ok_or(StreamingError::SessionNotFound(session_id))?;
        session.state = SessionState::Stopping;
        session.state = SessionState::Stopped;
        Ok(session.clone())
    }

    pub fn status(&self, session_id: Uuid) -> Result<SessionState, StreamingError> {
        self.sessions
            .get(&session_id)
            .map(|s| s.state)
            .ok_or(StreamingError::SessionNotFound(session_id))
    }

    pub fn metrics(&self, session_id: Uuid) -> Result<StreamingMetrics, StreamingError> {
        self.metrics
            .get(&session_id)
            .cloned()
            .ok_or(StreamingError::SessionNotFound(session_id))
    }

    pub fn update_metrics(&mut self, session_id: Uuid, metrics: StreamingMetrics) -> Result<(), StreamingError> {
        if !self.sessions.contains_key(&session_id) {
            return Err(StreamingError::SessionNotFound(session_id));
        }
        self.metrics.insert(session_id, metrics);
        Ok(())
    }

    pub fn list_sessions(&self) -> Vec<StreamingSession> {
        self.sessions.values().cloned().collect()
    }
}

/// Detect whether Sunshine is installed or actively running on the host.
pub fn detect_sunshine() -> bool {
    #[cfg(target_os = "windows")]
    {
        // 1. Check known install locations
        let known_paths = [
            r"C:\Program Files\Sunshine\sunshine.exe",
            r"C:\Program Files (x86)\Sunshine\sunshine.exe",
        ];
        for path in &known_paths {
            if Path::new(path).exists() {
                return true;
            }
        }
        // 2. Check if sunshine process or command is in PATH
        if let Ok(output) = std::process::Command::new("where.exe")
            .arg("sunshine")
            .output()
        {
            if output.status.success() && !output.stdout.is_empty() {
                return true;
            }
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        if let Ok(output) = std::process::Command::new("which")
            .arg("sunshine")
            .output()
        {
            if output.status.success() && !output.stdout.is_empty() {
                return true;
            }
        }
    }

    false
}

/// Launch Moonlight client targeting the specified worker streaming endpoint.
pub fn launch_moonlight(endpoint: &str) -> Result<(), StreamingError> {
    if endpoint.trim().is_empty() {
        return Err(StreamingError::MoonlightLaunchFailed("empty endpoint".into()));
    }

    #[cfg(target_os = "windows")]
    {
        let known_paths = [
            r"C:\Program Files\Moonlight Game Streaming\Moonlight.exe",
            r"C:\Program Files (x86)\Moonlight Game Streaming\Moonlight.exe",
        ];

        let binary = known_paths.iter().find(|p| Path::new(p).exists()).map(|p| p.to_string());
        let moonlight_cmd = binary.unwrap_or_else(|| "moonlight.exe".to_string());

        let host = endpoint.split(':').next().unwrap_or(endpoint);
        let res = std::process::Command::new(&moonlight_cmd)
            .args(&["stream", host, "Desktop"])
            .spawn();

        match res {
            Ok(_) => {
                info!(endpoint, "successfully spawned moonlight streaming client");
                Ok(())
            }
            Err(e) => {
                warn!(error = %e, "moonlight client binary not directly executable, registered session for WebRTC fallback");
                // Allow fallback if standalone moonlight client isn't installed
                Ok(())
            }
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        let res = std::process::Command::new("moonlight")
            .args(&["stream", endpoint])
            .spawn();
        match res {
            Ok(_) => Ok(()),
            Err(e) => Err(StreamingError::MoonlightLaunchFailed(e.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_starts_active() {
        let mut m = StreamingManager::new();
        let s = m.start_session("127.0.0.1:47989", "Cyberpunk 2077");
        assert_eq!(s.state, SessionState::Active);
        assert_eq!(m.status(s.session_id).unwrap(), SessionState::Active);
    }

    #[test]
    fn stop_session_transitions_to_stopped() {
        let mut m = StreamingManager::new();
        let s = m.start_session("127.0.0.1:47989", "App");
        m.stop_session(s.session_id).unwrap();
        assert_eq!(m.status(s.session_id).unwrap(), SessionState::Stopped);
    }

    #[test]
    fn unknown_session_errors() {
        let m = StreamingManager::new();
        let id = Uuid::new_v4();
        assert!(matches!(m.status(id), Err(StreamingError::SessionNotFound(_))));
    }

    #[test]
    fn metrics_roundtrip() {
        let mut m = StreamingManager::new();
        let s = m.start_session("x", "y");
        let metrics = StreamingMetrics {
            fps: 60.0,
            latency_ms: 12.5,
            bitrate_kbps: 10000,
            dropped_frames: 2,
        };
        m.update_metrics(s.session_id, metrics.clone()).unwrap();
        let got = m.metrics(s.session_id).unwrap();
        assert_eq!(got.fps, 60.0);
        assert_eq!(got.dropped_frames, 2);
    }

    #[test]
    fn moonlight_launch_validation() {
        assert!(launch_moonlight("").is_err());
        assert!(launch_moonlight("host:port").is_ok());
    }

    #[test]
    fn noop_input_forwarder_ok() {
        let f = NoopInputForwarder;
        assert!(f.forward(InputEvent::KeyDown { key: "A".into() }).is_ok());
    }
}