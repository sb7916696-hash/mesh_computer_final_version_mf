//! Distributed LLM runtime adapter.
//!
//! Manages distributed inference sessions across multiple nodes, with support
//! for tensor and pipeline parallelism. Also provides Prima.cpp detection and
//! memory estimation helpers.

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use thiserror::Error;
use tracing::info;

/// Errors produced by the distributed LLM runtime.
#[derive(Debug, Error)]
pub enum DistributedLlmError {
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),
    #[error("prima.cpp not detected: {0}")]
    PrimaNotFound(String),
    #[error("incompatible prima.cpp version: {0}")]
    IncompatiblePrima(String),
    #[error("insufficient memory on node {node}: need {need} bytes, have {have} bytes")]
    InsufficientMemory { node: String, need: u64, have: u64 },
    #[error("session not found: {0}")]
    SessionNotFound(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

/// Strategy used to partition a model across nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PartitionStrategy {
    SingleNode,
    TensorParallel,
    PipelineParallel,
}

/// Configuration for a distributed LLM runtime.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DistributedLlmConfig {
    pub model_path: String,
    pub node_endpoints: Vec<String>,
    pub partition_strategy: PartitionStrategy,
}

impl DistributedLlmConfig {
    pub fn validate(&self) -> Result<(), DistributedLlmError> {
        if self.model_path.is_empty() {
            return Err(DistributedLlmError::InvalidConfig("model_path is empty".into()));
        }
        if self.node_endpoints.is_empty() {
            return Err(DistributedLlmError::InvalidConfig(
                "node_endpoints is empty".into(),
            ));
        }
        if matches!(self.partition_strategy, PartitionStrategy::SingleNode)
            && self.node_endpoints.len() > 1
        {
            return Err(DistributedLlmError::InvalidConfig(
                "SingleNode strategy requires exactly one node endpoint".into(),
            ));
        }
        Ok(())
    }
}

/// Metrics collected for a distributed LLM session.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DistributedLlmMetrics {
    pub tokens_per_second: f64,
    pub first_token_ms: u64,
    pub total_tokens: u64,
}

/// State of a distributed LLM session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionState {
    Created,
    Loading,
    Ready,
    Running,
    Finished,
    Failed,
}

/// A distributed inference session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DistributedLlmSession {
    pub session_id: String,
    pub model: String,
    pub nodes: Vec<String>,
    pub state: SessionState,
    pub metrics: DistributedLlmMetrics,
}

impl DistributedLlmSession {
    pub fn new(session_id: impl Into<String>, model: impl Into<String>, nodes: Vec<String>) -> Self {
        Self {
            session_id: session_id.into(),
            model: model.into(),
            nodes,
            state: SessionState::Created,
            metrics: DistributedLlmMetrics::default(),
        }
    }
}

/// Prima.cpp detection result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrimaInfo {
    pub detected: bool,
    pub version: Option<String>,
    pub compatible: bool,
    pub path: Option<String>,
}

/// Detect Prima.cpp availability and compatibility.
pub fn detect_prima() -> PrimaInfo {
    // Best-effort detection: look for a `prima`/`primacpp` binary on PATH.
    let candidates = ["prima", "primacpp", "prima.cpp"];
    for c in candidates {
        if let Ok(path) = which(c) {
            info!(path = %path, "prima.cpp detected");
            return PrimaInfo {
                detected: true,
                version: None,
                compatible: true,
                path: Some(path),
            };
        }
    }
    PrimaInfo {
        detected: false,
        version: None,
        compatible: false,
        path: None,
    }
}

fn which(bin: &str) -> Result<String, DistributedLlmError> {
    // Simple PATH lookup without external deps.
    let path_var = std::env::var("PATH").unwrap_or_default();
    for dir in path_var.split(';') {
        let candidate = std::path::Path::new(dir).join(format!("{}.exe", bin));
        if candidate.exists() {
            return Ok(candidate.to_string_lossy().to_string());
        }
        let candidate = std::path::Path::new(dir).join(bin);
        if candidate.exists() {
            return Ok(candidate.to_string_lossy().to_string());
        }
    }
    Err(DistributedLlmError::PrimaNotFound(format!(
        "{} not found on PATH",
        bin
    )))
}

/// Check Prima.cpp compatibility against a required version.
pub fn check_prima_compatibility(info: &PrimaInfo, required: &str) -> Result<(), DistributedLlmError> {
    if !info.detected {
        return Err(DistributedLlmError::PrimaNotFound("prima.cpp not detected".into()));
    }
    if !info.compatible {
        return Err(DistributedLlmError::IncompatiblePrima(
            "prima.cpp marked incompatible".into(),
        ));
    }
    // Version comparison is best-effort; if version unknown, accept.
    if let Some(v) = &info.version {
        if v != required {
            // Allow prefix matches (e.g. "1.2" matches "1.2.3").
            if !v.starts_with(required) && !required.starts_with(v) {
                return Err(DistributedLlmError::IncompatiblePrima(format!(
                    "required {}, found {}",
                    required, v
                )));
            }
        }
    }
    Ok(())
}

/// Estimate memory (bytes) required per node for a model of given size.
pub fn estimate_memory_per_node(model_bytes: u64, num_nodes: usize, strategy: PartitionStrategy) -> u64 {
    if num_nodes == 0 {
        return model_bytes;
    }
    match strategy {
        PartitionStrategy::SingleNode => model_bytes,
        PartitionStrategy::TensorParallel => model_bytes / num_nodes as u64,
        PartitionStrategy::PipelineParallel => model_bytes / num_nodes as u64,
    }
}

/// Manager for distributed LLM inference sessions.
pub struct DistributedLlmManager {
    config: DistributedLlmConfig,
    sessions: Arc<tokio::sync::Mutex<std::collections::HashMap<String, DistributedLlmSession>>>,
    counter: AtomicU64,
}

impl DistributedLlmManager {
    pub fn new(config: DistributedLlmConfig) -> Result<Self, DistributedLlmError> {
        config.validate()?;
        Ok(Self {
            config,
            sessions: Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new())),
            counter: AtomicU64::new(0),
        })
    }

    pub fn config(&self) -> &DistributedLlmConfig {
        &self.config
    }

    pub async fn create_session(&self, model: impl Into<String>) -> DistributedLlmSession {
        let id = self.counter.fetch_add(1, Ordering::SeqCst);
        let session_id = format!("dist-llm-{}", id);
        let nodes = self.config.node_endpoints.clone();
        let session = DistributedLlmSession::new(session_id.clone(), model, nodes);
        let mut guard = self.sessions.lock().await;
        guard.insert(session_id, session.clone());
        session
    }

    pub async fn get_session(&self, session_id: &str) -> Option<DistributedLlmSession> {
        let guard = self.sessions.lock().await;
        guard.get(session_id).cloned()
    }

    pub async fn remove_session(&self, session_id: &str) -> bool {
        let mut guard = self.sessions.lock().await;
        guard.remove(session_id).is_some()
    }

    pub async fn session_count(&self) -> usize {
        let guard = self.sessions.lock().await;
        guard.len()
    }

    pub async fn update_metrics(
        &self,
        session_id: &str,
        metrics: DistributedLlmMetrics,
    ) -> Result<(), DistributedLlmError> {
        let mut guard = self.sessions.lock().await;
        let session = guard
            .get_mut(session_id)
            .ok_or_else(|| DistributedLlmError::SessionNotFound(session_id.to_string()))?;
        session.metrics = metrics;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partition_strategy_serde() {
        let s = PartitionStrategy::TensorParallel;
        let j = serde_json::to_string(&s).unwrap();
        let back: PartitionStrategy = serde_json::from_str(&j).unwrap();
        assert_eq!(s, back);
    }

    #[test]
    fn config_validate_ok() {
        let cfg = DistributedLlmConfig {
            model_path: "/models/m.gguf".into(),
            node_endpoints: vec!["http://n1".into()],
            partition_strategy: PartitionStrategy::SingleNode,
        };
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn config_validate_empty_model() {
        let cfg = DistributedLlmConfig {
            model_path: "".into(),
            node_endpoints: vec!["http://n1".into()],
            partition_strategy: PartitionStrategy::SingleNode,
        };
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn config_single_node_multi_endpoint_invalid() {
        let cfg = DistributedLlmConfig {
            model_path: "/m.gguf".into(),
            node_endpoints: vec!["a".into(), "b".into()],
            partition_strategy: PartitionStrategy::SingleNode,
        };
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn memory_estimation() {
        assert_eq!(
            estimate_memory_per_node(1000, 4, PartitionStrategy::TensorParallel),
            250
        );
        assert_eq!(
            estimate_memory_per_node(1000, 4, PartitionStrategy::SingleNode),
            1000
        );
        assert_eq!(estimate_memory_per_node(1000, 0, PartitionStrategy::TensorParallel), 1000);
    }

    #[tokio::test]
    async fn manager_session_lifecycle() {
        let cfg = DistributedLlmConfig {
            model_path: "/m.gguf".into(),
            node_endpoints: vec!["n1".into(), "n2".into()],
            partition_strategy: PartitionStrategy::TensorParallel,
        };
        let mgr = DistributedLlmManager::new(cfg).unwrap();
        let s = mgr.create_session("m").await;
        assert_eq!(s.state, SessionState::Created);
        assert_eq!(s.nodes.len(), 2);
        assert_eq!(mgr.session_count().await, 1);
        let got = mgr.get_session(&s.session_id).await.unwrap();
        assert_eq!(got.session_id, s.session_id);
        mgr.update_metrics(
            &s.session_id,
            DistributedLlmMetrics {
                tokens_per_second: 10.0,
                first_token_ms: 50,
                total_tokens: 100,
            },
        )
        .await
        .unwrap();
        let got = mgr.get_session(&s.session_id).await.unwrap();
        assert_eq!(got.metrics.total_tokens, 100);
        assert!(mgr.remove_session(&s.session_id).await);
        assert_eq!(mgr.session_count().await, 0);
    }

    #[test]
    fn prima_compatibility() {
        let info = PrimaInfo {
            detected: true,
            version: Some("1.2.3".into()),
            compatible: true,
            path: None,
        };
        assert!(check_prima_compatibility(&info, "1.2").is_ok());
        let info2 = PrimaInfo {
            detected: false,
            version: None,
            compatible: false,
            path: None,
        };
        assert!(check_prima_compatibility(&info2, "1.0").is_err());
    }

    #[test]
    fn detect_prima_runs() {
        // Should not panic.
        let _ = detect_prima();
    }
}
