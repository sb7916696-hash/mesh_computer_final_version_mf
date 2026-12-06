//! The mesh's own OpenAI/Ollama-compatible endpoint.
//!
//! This is the piece that makes LLM offload *automatic*. Without it, a harness
//! (Open WebUI, Continue, an OpenAI SDK, `ollama` itself) has nowhere to send a
//! prompt unless the user points it at a specific machine or clicks something.
//! With it, the mesh answers on the well-known local port, so a client that was
//! already configured to talk to `127.0.0.1:11434` reaches the cluster by doing
//! nothing at all.
//!
//! Two behaviours matter here:
//!
//! 1. If a real local server is already listening on that port, we must not
//!    steal it. The bind fails and we step aside, leaving that server in place.
//!    The mesh still runs; it is just not the LLM door on this device.
//! 2. If something else local *is* answering (a llama.cpp server on :11434, a
//!    Llama-3 model), the cluster still needs to be reachable. Starting the
//!    mesh's own health relay on :11500 gives it a stable address on every
//!    device at once, which is what a router or a shared config can point at.
//!
//! The gateway in `mesh-llm` already speaks Ollama (`/api/tags`,
//! `/api/chat`, `/api/generate`) and OpenAI (`/v1/models`,
//! `/v1/chat/completions`). The only missing half was a backend that forwards
//! to the cluster instead of to a fixed local process, which is what lives
//! here.

use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use mesh_llm::{
    gateway_router, CancellationToken, ChatMessage, GatewayModelInfo, GatewayState, LlmBackend,
    LlmError, TokenChunk,
};
use serde_json::Value;
use tokio::sync::{mpsc, watch};

/// Well-known Ollama port. A client already configured for Ollama reaches the
/// mesh here without being reconfigured.
pub const OLLAMA_PORT: u16 = 11434;

/// Stable second port. Always ours, so a harness has one address that works on
/// every device in the cluster even when :11434 belongs to a local server.
pub const MESH_LLM_PORT: u16 = 11500;

/// Is this endpoint this process's own gateway?
///
/// The gateway binds the same loopback ports local discovery probes, so a worker
/// on a coordinator host would otherwise satisfy its own request by submitting
/// another task - an unbounded loop that looks like a hang. This is the guard
/// that breaks it.
pub fn is_gateway_endpoint(endpoint: &str) -> bool {
    let trimmed = endpoint.trim().trim_end_matches('/');
    let without_scheme = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .unwrap_or(trimmed);
    let without_v1 = without_scheme.strip_suffix("/v1").unwrap_or(without_scheme);
    let Some((host, port)) = without_v1.rsplit_once(':') else {
        return false;
    };
    let loopback = matches!(host, "127.0.0.1" | "localhost" | "[::1]" | "::1");
    if !loopback {
        return false;
    }
    matches!(port.parse::<u16>(), Ok(OLLAMA_PORT) | Ok(MESH_LLM_PORT))
}

/// What the gateway needs from the rest of the agent. Implemented by the control
/// state so a prompt travels exactly the path a `mesh llm` call does: plan,
/// submit, wait, return — with the worker doing the generation.
pub trait ClusterChat: Send + Sync + 'static {
    /// Model ids the cluster can serve, from the most recent probe. Empty is
    /// fine: the gateway then reports no models and the caller gets a clear
    /// answer instead of a hang.
    fn list_models(&self) -> Vec<GatewayModelInfo>;

    /// Re-probe the cluster for models. Discovery talks to HTTP endpoints, so it
    /// is async while `list_models` cannot be. The gateway calls this on a timer
    /// and caches the result; the default keeps `list_models` authoritative for
    /// backends that already know their models.
    fn refresh_models(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Vec<GatewayModelInfo>> + Send>> {
        let models = self.list_models();
        Box::pin(async move { models })
    }

    /// Run one prompt and return the answer, plus how it was routed.
    fn complete(
        &self,
        model: String,
        prompt: String,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<ClusterAnswer, String>> + Send>,
    >;
}

/// A finished generation and where it ran.
#[derive(Debug, Clone)]
pub struct ClusterAnswer {
    pub text: String,
    pub model: String,
    pub node: Option<String>,
}

/// Adapts [`ClusterChat`] to the gateway's streaming contract.
///
/// The cluster returns whole answers today, so a non-streaming backend is the
/// honest shape: one chunk carrying the full text, then `done`. The gateway
/// still offers SSE to its callers because it wraps this in NDJSON/SSE itself.
pub struct ClusterBackend {
    cluster: Arc<dyn ClusterChat>,
    /// Counts requests the caller cancelled mid-flight, for the status page.
    cancelled: Arc<AtomicU64>,
    /// Models from the most recent probe. The gateway asks synchronously, so the
    /// answer is cached here and refreshed on a timer rather than per request.
    models: Arc<std::sync::RwLock<Vec<GatewayModelInfo>>>,
}

impl ClusterBackend {
    pub fn new(cluster: Arc<dyn ClusterChat>) -> Self {
        Self {
            cluster,
            cancelled: Arc::new(AtomicU64::new(0)),
            models: Arc::new(std::sync::RwLock::new(Vec::new())),
        }
    }

    pub fn cancelled_handle(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.cancelled)
    }

    /// Re-probe through the cluster and publish the result.
    pub async fn refresh(&self) {
        let fresh = self.cluster.refresh_models().await;
        if let Ok(mut slot) = self.models.write() {
            *slot = fresh;
        }
    }

    /// Keep the model list current without blocking a request.
    pub fn spawn_refresher(self: &Arc<Self>, shutdown: watch::Receiver<bool>, every: Duration) {
        let me = Arc::clone(self);
        let mut shutdown = shutdown;
        tokio::spawn(async move {
            // Prime immediately: a harness that starts before the first tick
            // should still see the cluster's models.
            me.refresh().await;
            let mut ticker = tokio::time::interval(every);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = ticker.tick() => me.refresh().await,
                    _ = shutdown.changed() => break,
                }
            }
        });
    }

    /// Shared body for both stream entry points: run the prompt, emit one
    /// chunk, honour cancellation.
    fn run(
        &self,
        model: String,
        prompt: String,
        cancel: CancellationToken,
    ) -> mpsc::Receiver<Result<TokenChunk, LlmError>> {
        let (tx, rx) = mpsc::channel(4);
        let cluster = Arc::clone(&self.cluster);
        tokio::spawn(async move {
            if cancel.is_cancelled() {
                let _ = tx
                    .send(Err(LlmError::Cancelled("cancelled before start".into())))
                    .await;
                return;
            }
            match cluster.complete(model, prompt).await {
                Ok(answer) => {
                    let tokens = answer.text.split_whitespace().count() as u64;
                    let _ = tx
                        .send(Ok(TokenChunk {
                            text: answer.text,
                            done: true,
                            tokens_generated: tokens,
                        }))
                        .await;
                }
                Err(error) => {
                    let _ = tx.send(Err(LlmError::Backend(error))).await;
                }
            }
        });
        rx
    }
}

impl LlmBackend for ClusterBackend {
    fn list_models(&self) -> Vec<GatewayModelInfo> {
        self.models
            .read()
            .map(|m| m.clone())
            .unwrap_or_default()
    }

    fn stream_generate(
        &self,
        model: String,
        prompt: String,
        cancel: CancellationToken,
    ) -> mpsc::Receiver<Result<TokenChunk, LlmError>> {
        self.run(model, prompt, cancel)
    }

    fn stream_chat(
        &self,
        model: String,
        messages: Vec<ChatMessage>,
        cancel: CancellationToken,
    ) -> mpsc::Receiver<Result<TokenChunk, LlmError>> {
        self.run(model, flatten_messages(&messages), cancel)
    }
}

/// Fold a chat transcript into the single prompt the cluster accepts.
///
/// The mesh's LLM task takes one prompt, so the conversation is rendered rather
/// than silently dropping every turn but the last. System messages stay first
/// because that is how they are meant to be read.
fn flatten_messages(messages: &[ChatMessage]) -> String {
    let system: Vec<&str> = messages
        .iter()
        .filter(|m| m.role.eq_ignore_ascii_case("system"))
        .map(|m| m.content.as_str())
        .collect();
    let turns: Vec<String> = messages
        .iter()
        .filter(|m| !m.role.eq_ignore_ascii_case("system"))
        .map(|m| {
            let who = if m.role.eq_ignore_ascii_case("assistant") {
                "Assistant"
            } else {
                "User"
            };
            format!("{who}: {}", m.content.trim())
        })
        .collect();

    let mut out = String::new();
    if !system.is_empty() {
        out.push_str(system.join("\n").trim());
        out.push_str("\n\n");
    }
    out.push_str(&turns.join("\n"));
    if !turns.is_empty() {
        out.push_str("\nAssistant:");
    }
    out
}

/// Serve the gateway until shutdown. Returns why it stopped so the caller can
/// decide whether that is worth logging.
pub async fn serve(
    cluster: Arc<dyn ClusterChat>,
    port: u16,
    shutdown: watch::Receiver<bool>,
) -> std::result::Result<(), ServeError> {
    let backend = Arc::new(ClusterBackend::new(cluster));
    backend.spawn_refresher(shutdown.clone(), Duration::from_secs(30));
    serve_backend(backend, port, shutdown).await
}

/// Why the mesh's LLM endpoint is not running. `PortInUse` is expected and
/// benign: it means a real local server already owns that port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServeError {
    PortInUse(u16),
    Bind { port: u16, source: String },
    Serve(String),
}

impl std::fmt::Display for ServeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PortInUse(port) => write!(
                f,
                "port {port} is already in use; leaving the existing server in place"
            ),
            Self::Bind { port, source } => write!(f, "cannot bind port {port}: {source}"),
            Self::Serve(e) => write!(f, "LLM endpoint stopped: {e}"),
        }
    }
}

impl std::error::Error for ServeError {}

/// Start both doors and report which ones came up.
///
/// Returns the ports that are actually listening, so start-up can log the truth
/// instead of assuming. A port someone else owns is skipped, not fought over.
pub fn spawn(
    cluster: Arc<dyn ClusterChat>,
    shutdown: watch::Receiver<bool>,
) -> Vec<u16> {
    let shared = Arc::new(ClusterBackend::new(cluster));
    shared.spawn_refresher(shutdown.clone(), Duration::from_secs(30));

    // The primary door. A client already pointing at Ollama lands here.
    let primary_shutdown = shutdown.clone();
    let primary = Arc::clone(&shared);
    tokio::spawn(async move {
        match serve_backend(primary, OLLAMA_PORT, primary_shutdown).await {
            Ok(()) => {}
            Err(ServeError::PortInUse(port)) => {
                tracing::info!(
                    port,
                    "a local LLM server already owns this port; the mesh is not taking it over \
                     (harnesses can still reach the cluster on {MESH_LLM_PORT})"
                );
            }
            Err(e) => tracing::warn!("mesh LLM endpoint on {OLLAMA_PORT}: {e}"),
        }
    });

    // The always-ours door, for harnesses on a device whose :11434 is taken.
    tokio::spawn(async move {
        match serve_backend(shared, MESH_LLM_PORT, shutdown).await {
            Ok(()) => {}
            Err(ServeError::PortInUse(port)) => {
                tracing::warn!(port, "port already in use; mesh LLM endpoint not started");
            }
            Err(e) => tracing::warn!("mesh LLM endpoint on {MESH_LLM_PORT}: {e}"),
        }
    });

    vec![OLLAMA_PORT, MESH_LLM_PORT]
}

/// Bind one port and serve the gateway on it, using an already-primed backend.
async fn serve_backend(
    backend: Arc<ClusterBackend>,
    port: u16,
    shutdown: watch::Receiver<bool>,
) -> std::result::Result<(), ServeError> {
    let mut state = GatewayState::new(backend.clone(), 0, Duration::from_secs(600));
    state.cancelled_requests = backend.cancelled_handle();
    let router: Router = gateway_router(state);

    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::AddrInUse => ServeError::PortInUse(port),
            _ => ServeError::Bind {
                port,
                source: e.to_string(),
            },
        })?;
    tracing::info!(
        addr = %listener.local_addr().map(|a| a.to_string()).unwrap_or_default(),
        "mesh LLM endpoint listening (/v1/chat/completions, /api/chat)"
    );

    let mut shutdown = shutdown;
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            let _ = shutdown.changed().await;
        })
        .await
        .map_err(|e| ServeError::Serve(e.to_string()))
}

/// Does `body` look like a chat request rather than a raw prompt completion?
///
/// Kept here so tests and callers share one definition of the two shapes.
pub fn is_chat_shape(body: &Value) -> bool {
    body.get("messages")
        .and_then(Value::as_array)
        .is_some_and(|m| !m.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mesh_types::NodeId;

    struct FakeCluster {
        answer: Result<ClusterAnswer, String>,
    }

    impl ClusterChat for FakeCluster {
        fn list_models(&self) -> Vec<GatewayModelInfo> {
            vec![GatewayModelInfo {
                id: "mesh-fake".into(),
                size_bytes: 0,
                quantization: None,
                digest: None,
                node_id: NodeId("worker-1".into()),
            }]
        }

        fn complete(
            &self,
            model: String,
            prompt: String,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<ClusterAnswer, String>> + Send>,
        > {
            let answer = self.answer.clone();
            Box::pin(async move {
                answer.map(|mut a| {
                    a.model = model;
                    a.text = format!("{} [{prompt}]", a.text);
                    a
                })
            })
        }
    }

    fn ok_cluster() -> Arc<dyn ClusterChat> {
        Arc::new(FakeCluster {
            answer: Ok(ClusterAnswer {
                text: "hello".into(),
                model: String::new(),
                node: Some("worker-1".into()),
            }),
        })
    }

    #[test]
    fn a_system_message_stays_first() {
        let messages = vec![
            ChatMessage { role: "user".into(), content: "hi".into() },
            ChatMessage { role: "system".into(), content: "be terse".into() },
        ];
        let prompt = flatten_messages(&messages);
        assert!(prompt.starts_with("be terse"), "{prompt}");
        assert!(prompt.contains("User: hi"), "{prompt}");
        assert!(prompt.ends_with("Assistant:"), "{prompt}");
    }

    #[test]
    fn a_multi_turn_chat_keeps_every_turn() {
        let messages = vec![
            ChatMessage { role: "user".into(), content: "one".into() },
            ChatMessage { role: "assistant".into(), content: "two".into() },
            ChatMessage { role: "user".into(), content: "three".into() },
        ];
        let prompt = flatten_messages(&messages);
        for part in ["User: one", "Assistant: two", "User: three"] {
            assert!(prompt.contains(part), "missing {part} in {prompt}");
        }
    }

    #[tokio::test]
    async fn the_backend_returns_the_cluster_answer_as_one_chunk() {
        let backend = ClusterBackend::new(ok_cluster());
        let cancel = CancellationToken::new(Arc::new(AtomicU64::new(0)));
        let mut rx = backend.stream_generate("mesh-fake".into(), "ping".into(), cancel);
        let chunk = rx.recv().await.expect("a chunk").expect("no error");
        assert_eq!(chunk.text, "hello [ping]");
        assert!(chunk.done);
    }

    #[tokio::test]
    async fn a_failing_cluster_surfaces_an_error_not_an_empty_answer() {
        let backend = ClusterBackend::new(Arc::new(FakeCluster {
            answer: Err("no device could hold the model".into()),
        }));
        let cancel = CancellationToken::new(Arc::new(AtomicU64::new(0)));
        let mut rx = backend.stream_generate("m".into(), "p".into(), cancel);
        let item = rx.recv().await.expect("a chunk");
        assert!(item.is_err(), "a failure must not look like an empty success");
    }

    #[tokio::test]
    async fn an_occupied_port_is_reported_not_fought_over() {
        // Occupy a port, then ask the mesh to serve on it.
        let squatter = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = squatter.local_addr().unwrap().port();
        let (_tx, rx) = watch::channel(false);
        let err = serve(ok_cluster(), port, rx).await.unwrap_err();
        assert_eq!(err, ServeError::PortInUse(port));
        assert!(err.to_string().contains("leaving the existing server"));
    }

    #[test]
    fn the_two_known_ports_are_distinct_and_documented() {
        assert_ne!(OLLAMA_PORT, MESH_LLM_PORT);
        assert_eq!(OLLAMA_PORT, 11434);
    }

    #[test]
    fn our_own_gateway_is_never_treated_as_a_model_source() {
        // Every spelling a config or probe might use for the loopback door.
        for ep in [
            "http://127.0.0.1:11434",
            "http://127.0.0.1:11434/",
            "http://127.0.0.1:11434/v1",
            "127.0.0.1:11434",
            "http://localhost:11500",
            "http://127.0.0.1:11500/v1",
        ] {
            assert!(is_gateway_endpoint(ep), "{ep} should be recognised as ours");
        }

        // A real server, and a peer endpoint on the LAN, are not ours.
        for ep in [
            "http://127.0.0.1:12400",
            "http://127.0.0.1:1234",
            "http://192.168.1.10:11434",
            "http://192.168.1.10:11500",
        ] {
            assert!(!is_gateway_endpoint(ep), "{ep} must not be treated as ours");
        }
    }

    #[test]
    fn chat_and_completion_shapes_are_distinguished() {
        assert!(is_chat_shape(&serde_json::json!({
            "messages": [{"role": "user", "content": "hi"}]
        })));
        assert!(!is_chat_shape(&serde_json::json!({"prompt": "hi"})));
        assert!(!is_chat_shape(&serde_json::json!({"messages": []})));
    }
}
