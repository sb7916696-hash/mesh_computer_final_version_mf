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
/// Running a model whose layers are divided between devices.
pub mod llm_split;
/// This node's llama.cpp RPC device, which is what a layer split places
/// layers on.
pub mod guest_view;
pub mod router;
pub mod rpc_device;
pub mod state;
/// "Stream with mesh": run a game here and let the room play it.
pub mod stream;
pub mod stream_controls;
pub mod stream_relay;
pub mod transfer;
pub mod worker;

pub use control::{ControlOptions, ControlPlane};
pub use state::{
    AppState, ClusterView, CompleteTaskRequest, CreateNetworkRequest, HeartbeatRequest,
    JoinNetworkRequest, JoinNetworkResponse, MetricsView, NetworkSession, NodeView, PairingCodeView,
    ProgressRequest, RegisterNodeRequest, SubmitTaskRequest, SubmitTaskResponse, TaskView,
};
pub use worker::{execute_task, AgentConfig, AgentHandle, ExecOutcome};
