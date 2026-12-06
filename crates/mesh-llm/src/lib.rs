//! Phase 5 Class B LLM tier (`mesh-llm`).
//!
//! - [`planner`]: Model resolution, `mesh-profile::llm_memory` single-node fit,
//!   Class B worker scoring, and multi-node layer-split integer-repair planner.
//! - [`tunnel`]: Strictly loopback-bound `llama.cpp` `rpc-server` supervisor and
//!   mTLS `mesh/rpc/1` session descriptor & ephemeral token manager.
//! - [`gateway`]: `axum` HTTP gateway for Ollama & OpenAI endpoints with SSE,
//!   cancellation hooks, 10-minute warm LRU eviction, and tokens/s telemetry.

pub mod gateway;
pub mod planner;
pub mod tunnel;

use thiserror::Error;

pub use gateway::{
    gateway_router, CancellationToken, ChatMessage, GatewayModelInfo, GatewayState, LlmBackend,
    NodeLlmSpeed, SpeedTracker, TokenChunk, WarmModelCache, WarmModelEntry, DEFAULT_WARM_TTL,
};
pub use planner::{
    extract_quantization, resolve_model, sample_model_spec, LayerAssignment, LlmPlanner,
    ModelSpec, NodeLlmState, PlannerConfig, RoutingPlan,
};
pub use tunnel::{
    build_ephemeral_mtls_pair, dial_mtls_rpc_tunnel, start_mtls_rpc_tunnel,
    validate_loopback_bind, EphemeralMtlsPair, EphemeralTokenManager, MtlsRpcSessionDescriptor,
    RpcServerConfig, RpcServerSupervisor, RpcTunnelHandle, MESH_RPC_ALPN, MESH_RPC_ALPN_STR,
};

/// Errors produced by `mesh-llm`.
#[derive(Debug, Error)]
pub enum LlmError {
    #[error("invalid model specification: {0}")]
    InvalidModel(String),
    #[error("model not found: {0}")]
    ModelNotFound(String),
    #[error("non-loopback rpc-server bind address rejected: {0}")]
    NonLoopbackRpcRejected(String),
    #[error("split rejected: peer links slower than minimum {min_mbps} Mbps")]
    SplitLinkTooSlow { min_mbps: u32 },
    #[error("insufficient cluster memory: need {required_bytes} bytes ({required_layers} layers), available {available_layers} layers")]
    InsufficientClusterMemory {
        required_bytes: u64,
        available_layers: u32,
        required_layers: u32,
    },
    #[error("unauthorized rpc tunnel access: {0}")]
    Unauthorized(String),
    #[error("rpc tunnel error: {0}")]
    Tunnel(String),
    /// An inference backend failed while serving a request. The gateway turns
    /// this into a `502` for the caller rather than an empty answer, so a
    /// cluster that could not run the prompt is never reported as success.
    #[error("backend error: {0}")]
    Backend(String),
    /// The caller went away before the answer arrived.
    #[error("cancelled: {0}")]
    Cancelled(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}
