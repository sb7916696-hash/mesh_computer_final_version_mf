//! Mesh-Compute control plane library.
//!
//! Used by the standalone `mesh-daemon` binary and embedded directly by the
//! Tauri desktop application.

pub mod adapters;
pub mod api;
pub mod artifacts;
pub mod control;
pub mod events;
pub mod grpc;
pub mod harness;
pub mod jobs;
pub mod llm;
pub mod llm_cluster;
pub mod llm_gateway;
pub mod state;
pub mod transfer;
pub mod worker;

pub use control::{ControlOptions, ControlPlane};
pub use state::{
    AppState, ClusterView, CompleteTaskRequest, CreateNetworkRequest, HeartbeatRequest,
    JoinNetworkRequest, JoinNetworkResponse, MetricsView, NetworkSession, NodeView, PairingCodeView,
    ProgressRequest, RegisterNodeRequest, SubmitTaskRequest, SubmitTaskResponse, TaskView,
};
pub use worker::{execute_task, AgentConfig, AgentHandle, ExecOutcome};
