//! Phase 5 `axum` HTTP LLM gateway supporting Ollama (`/api/generate`,
//! `/api/chat`, `/api/tags`) and OpenAI (`/v1/chat/completions`, `/v1/models`)
//! endpoints with SSE/NDJSON streaming, cancellation hooks, 10-min warm LRU
//! eviction cache, and tokens/s speed measurement.

use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use mesh_types::v2::LlmSettings;
use mesh_types::NodeId;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, Notify};
use tokio_stream::wrappers::ReceiverStream;

use crate::LlmError;

/// Default warm-model retention window (10 minutes).
pub const DEFAULT_WARM_TTL: Duration = Duration::from_secs(10 * 60);

/// Cooperative cancellation signal triggered when an HTTP client disconnects or cancels.
#[derive(Debug, Clone)]
pub struct CancellationToken {
    cancelled: Arc<AtomicBool>,
    notify: Arc<Notify>,
    cancel_counter: Arc<AtomicU64>,
}

impl CancellationToken {
    pub fn new(cancel_counter: Arc<AtomicU64>) -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            notify: Arc::new(Notify::new()),
            cancel_counter,
        }
    }

    pub fn cancel(&self) {
        if !self.cancelled.swap(true, Ordering::SeqCst) {
            self.cancel_counter.fetch_add(1, Ordering::SeqCst);
            self.notify.notify_waiters();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub async fn cancelled(&self) {
        if self.is_cancelled() {
            return;
        }
        self.notify.notified().await;
    }
}

/// Drop guard attached to streaming responses so client disconnect cancels generation.
struct CancelOnDrop {
    token: CancellationToken,
    completed: bool,
}

impl CancelOnDrop {
    fn new(token: CancellationToken) -> Self {
        Self {
            token,
            completed: false,
        }
    }

    fn mark_completed(&mut self) {
        self.completed = true;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if !self.completed {
            self.token.cancel();
        }
    }
}

/// Entry tracked in the warm-model LRU cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WarmModelEntry {
    pub model_id: String,
    pub node_id: NodeId,
    pub vram_bytes: u64,
    pub loaded_at: Instant,
    pub last_used: Instant,
    pub use_count: u64,
}

/// 10-minute LRU eviction cache for warm loaded models.
#[derive(Debug)]
pub struct WarmModelCache {
    warm_ttl: Duration,
    max_vram_bytes: u64,
    entries: HashMap<String, WarmModelEntry>,
    lru_order: VecDeque<String>,
}

impl WarmModelCache {
    pub fn new(warm_ttl: Duration, max_vram_bytes: u64) -> Self {
        Self {
            warm_ttl,
            max_vram_bytes,
            entries: HashMap::new(),
            lru_order: VecDeque::new(),
        }
    }

    pub fn from_settings(settings: &LlmSettings, max_vram_bytes: u64) -> Self {
        Self::new(
            Duration::from_secs(u64::from(settings.warm_minutes.max(1)) * 60),
            max_vram_bytes,
        )
    }

    /// Touch or insert a model at `now`, evicting expired entries and LRU models if VRAM budget is exceeded.
    pub fn touch(
        &mut self,
        model_id: impl Into<String>,
        node_id: NodeId,
        vram_bytes: u64,
        now: Instant,
    ) -> Vec<WarmModelEntry> {
        let model_id = model_id.into();
        let mut evicted = self.evict_expired(now);

        if let Some(entry) = self.entries.get_mut(&model_id) {
            entry.last_used = now;
            entry.use_count += 1;
            entry.node_id = node_id;
            entry.vram_bytes = vram_bytes;
            self.promote_mru(&model_id);
        } else {
            // Evict least recently used until budget fits (if max_vram_bytes > 0).
            while self.max_vram_bytes > 0
                && self.total_vram_bytes().saturating_add(vram_bytes) > self.max_vram_bytes
            {
                let Some(oldest_key) = self.lru_order.pop_front() else {
                    break;
                };
                if let Some(removed) = self.entries.remove(&oldest_key) {
                    evicted.push(removed);
                }
            }
            self.entries.insert(
                model_id.clone(),
                WarmModelEntry {
                    model_id: model_id.clone(),
                    node_id,
                    vram_bytes,
                    loaded_at: now,
                    last_used: now,
                    use_count: 1,
                },
            );
            self.lru_order.push_back(model_id);
        }

        evicted
    }

    /// Evict all models idle for >= `warm_ttl`.
    pub fn evict_expired(&mut self, now: Instant) -> Vec<WarmModelEntry> {
        let ttl = self.warm_ttl;
        let expired_keys: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, e)| now.saturating_duration_since(e.last_used) >= ttl)
            .map(|(k, _)| k.clone())
            .collect();

        let mut evicted = Vec::with_capacity(expired_keys.len());
        for k in expired_keys {
            if let Some(e) = self.entries.remove(&k) {
                self.lru_order.retain(|item| item != &k);
                evicted.push(e);
            }
        }
        evicted
    }

    pub fn is_warm(&self, model_id: &str, now: Instant) -> bool {
        self.entries
            .get(model_id)
            .is_some_and(|e| now.saturating_duration_since(e.last_used) < self.warm_ttl)
    }

    pub fn total_vram_bytes(&self) -> u64 {
        self.entries.values().map(|e| e.vram_bytes).sum()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn promote_mru(&mut self, key: &str) {
        self.lru_order.retain(|k| k != key);
        self.lru_order.push_back(key.to_string());
    }
}

/// Per-node tokens/sec measurement feeding `speed(node, B)`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeLlmSpeed {
    pub last_tokens_per_sec: f64,
    pub ewma_tokens_per_sec: f64,
    pub speed_factor_b: f32,
    pub total_tokens: u64,
    pub requests: u64,
}

#[derive(Debug)]
pub struct SpeedTracker {
    baseline_tok_per_sec: f64,
    nodes: HashMap<String, NodeLlmSpeed>,
}

impl Default for SpeedTracker {
    fn default() -> Self {
        Self::new(30.0)
    }
}

impl SpeedTracker {
    pub fn new(baseline_tok_per_sec: f64) -> Self {
        Self {
            baseline_tok_per_sec: baseline_tok_per_sec.max(1.0),
            nodes: HashMap::new(),
        }
    }

    pub fn record(&mut self, node_id: &NodeId, tokens: u64, elapsed: Duration) -> NodeLlmSpeed {
        let secs = elapsed.as_secs_f64().max(0.001);
        let tps = (tokens as f64) / secs;
        let entry = self
            .nodes
            .entry(node_id.0.clone())
            .or_insert_with(|| NodeLlmSpeed {
                last_tokens_per_sec: tps,
                ewma_tokens_per_sec: tps,
                speed_factor_b: (tps / self.baseline_tok_per_sec).clamp(0.05, 20.0) as f32,
                total_tokens: 0,
                requests: 0,
            });
        entry.last_tokens_per_sec = tps;
        entry.ewma_tokens_per_sec = if entry.requests == 0 {
            tps
        } else {
            0.8 * entry.ewma_tokens_per_sec + 0.2 * tps
        };
        entry.speed_factor_b =
            (entry.ewma_tokens_per_sec / self.baseline_tok_per_sec).clamp(0.05, 20.0) as f32;
        entry.total_tokens = entry.total_tokens.saturating_add(tokens);
        entry.requests = entry.requests.saturating_add(1);
        entry.clone()
    }

    pub fn get(&self, node_id: &NodeId) -> Option<&NodeLlmSpeed> {
        self.nodes.get(&node_id.0)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewayModelInfo {
    pub id: String,
    pub size_bytes: u64,
    pub quantization: Option<String>,
    pub digest: Option<String>,
    pub node_id: NodeId,
}

/// Chunk emitted by an `LlmBackend` stream.
#[derive(Debug, Clone)]
pub struct TokenChunk {
    pub text: String,
    pub done: bool,
    pub tokens_generated: u64,
}

/// Abstract inference backend used by the HTTP gateway.
pub trait LlmBackend: Send + Sync + 'static {
    fn list_models(&self) -> Vec<GatewayModelInfo>;

    fn stream_generate(
        &self,
        model: String,
        prompt: String,
        cancel: CancellationToken,
    ) -> mpsc::Receiver<Result<TokenChunk, LlmError>>;

    fn stream_chat(
        &self,
        model: String,
        messages: Vec<ChatMessage>,
        cancel: CancellationToken,
    ) -> mpsc::Receiver<Result<TokenChunk, LlmError>>;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

/// Shared state for the `axum` gateway router.
#[derive(Clone)]
pub struct GatewayState {
    pub backend: Arc<dyn LlmBackend>,
    pub warm_cache: Arc<Mutex<WarmModelCache>>,
    pub speed_tracker: Arc<Mutex<SpeedTracker>>,
    pub cancelled_requests: Arc<AtomicU64>,
}

impl GatewayState {
    pub fn new(backend: Arc<dyn LlmBackend>, max_vram_bytes: u64, warm_ttl: Duration) -> Self {
        Self {
            backend,
            warm_cache: Arc::new(Mutex::new(WarmModelCache::new(warm_ttl, max_vram_bytes))),
            speed_tracker: Arc::new(Mutex::new(SpeedTracker::default())),
            cancelled_requests: Arc::new(AtomicU64::new(0)),
        }
    }
}

pub fn gateway_router(state: GatewayState) -> Router {
    Router::new()
        .route("/health", get(health_handler))
        .route("/api/tags", get(ollama_tags_handler))
        .route("/api/generate", post(ollama_generate_handler))
        .route("/api/chat", post(ollama_chat_handler))
        .route("/v1/models", get(openai_models_handler))
        .route("/v1/chat/completions", post(openai_chat_completions_handler))
        .with_state(state)
}

async fn health_handler() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "status": "ok" }))
}

// ---- Ollama endpoints ----

async fn ollama_tags_handler(State(state): State<GatewayState>) -> Json<serde_json::Value> {
    let models: Vec<serde_json::Value> = state
        .backend
        .list_models()
        .into_iter()
        .map(|m| {
            serde_json::json!({
                "name": m.id,
                "model": m.id,
                "size": m.size_bytes,
                "digest": m.digest.unwrap_or_default(),
                "details": {
                    "quantization_level": m.quantization.unwrap_or_else(|| "Q4_K_M".into()),
                }
            })
        })
        .collect();
    Json(serde_json::json!({ "models": models }))
}

#[derive(Debug, Deserialize)]
struct OllamaGenerateRequest {
    model: String,
    #[serde(default)]
    prompt: String,
    #[serde(default = "default_true")]
    stream: bool,
}

#[derive(Debug, Deserialize)]
struct OllamaChatRequest {
    model: String,
    #[serde(default)]
    messages: Vec<ChatMessage>,
    #[serde(default = "default_true")]
    stream: bool,
}

fn default_true() -> bool {
    true
}

async fn ollama_generate_handler(
    State(state): State<GatewayState>,
    Json(req): Json<OllamaGenerateRequest>,
) -> Response {
    let info = state
        .backend
        .list_models()
        .into_iter()
        .find(|m| m.id == req.model);
    let node_id = info
        .as_ref()
        .map(|m| m.node_id.clone())
        .unwrap_or_else(|| NodeId("local".into()));
    let size = info.as_ref().map(|m| m.size_bytes).unwrap_or(0);

    if let Ok(mut cache) = state.warm_cache.lock() {
        cache.touch(req.model.clone(), node_id.clone(), size, Instant::now());
    }

    let cancel = CancellationToken::new(state.cancelled_requests.clone());
    let mut rx = state
        .backend
        .stream_generate(req.model.clone(), req.prompt, cancel.clone());
    let started = Instant::now();

    if !req.stream {
        let mut full = String::new();
        let mut tokens = 0u64;
        while let Some(item) = rx.recv().await {
            match item {
                Ok(chunk) => {
                    full.push_str(&chunk.text);
                    tokens = tokens.max(chunk.tokens_generated);
                    if chunk.done {
                        break;
                    }
                }
                Err(e) => {
                    return (StatusCode::BAD_GATEWAY, e.to_string()).into_response();
                }
            }
        }
        record_speed(&state, &node_id, tokens, started.elapsed());
        return Json(serde_json::json!({
            "model": req.model,
            "response": full,
            "done": true,
            "eval_count": tokens,
        }))
        .into_response();
    }

    let (tx, out_rx) = mpsc::channel::<Result<String, Infallible>>(32);
    let model = req.model;
    tokio::spawn(async move {
        let mut guard = CancelOnDrop::new(cancel);
        let mut tokens = 0u64;
        while let Some(item) = rx.recv().await {
            let line = match item {
                Ok(chunk) => {
                    tokens = tokens.max(chunk.tokens_generated);
                    let payload = serde_json::json!({
                        "model": model,
                        "response": chunk.text,
                        "done": chunk.done,
                    });
                    let done = chunk.done;
                    let s = format!("{payload}\n");
                    if tx.send(Ok(s)).await.is_err() {
                        return; // Client disconnected -> CancelOnDrop fires!
                    }
                    if done {
                        guard.mark_completed();
                        record_speed(&state, &node_id, tokens, started.elapsed());
                        return;
                    }
                    continue;
                }
                Err(e) => format!("{{\"error\":\"{e}\",\"done\":true}}\n"),
            };
            let _ = tx.send(Ok(line)).await;
            return;
        }
    });

    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/x-ndjson")
        .body(axum::body::Body::from_stream(ReceiverStream::new(out_rx)))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn ollama_chat_handler(
    State(state): State<GatewayState>,
    Json(req): Json<OllamaChatRequest>,
) -> Response {
    let info = state
        .backend
        .list_models()
        .into_iter()
        .find(|m| m.id == req.model);
    let node_id = info
        .as_ref()
        .map(|m| m.node_id.clone())
        .unwrap_or_else(|| NodeId("local".into()));
    let size = info.as_ref().map(|m| m.size_bytes).unwrap_or(0);

    if let Ok(mut cache) = state.warm_cache.lock() {
        cache.touch(req.model.clone(), node_id.clone(), size, Instant::now());
    }

    let cancel = CancellationToken::new(state.cancelled_requests.clone());
    let mut rx = state
        .backend
        .stream_chat(req.model.clone(), req.messages, cancel.clone());
    let started = Instant::now();

    if !req.stream {
        let mut full = String::new();
        let mut tokens = 0u64;
        while let Some(item) = rx.recv().await {
            match item {
                Ok(chunk) => {
                    full.push_str(&chunk.text);
                    tokens = tokens.max(chunk.tokens_generated);
                    if chunk.done {
                        break;
                    }
                }
                Err(e) => {
                    return (StatusCode::BAD_GATEWAY, e.to_string()).into_response();
                }
            }
        }
        record_speed(&state, &node_id, tokens, started.elapsed());
        return Json(serde_json::json!({
            "model": req.model,
            "message": { "role": "assistant", "content": full },
            "done": true,
            "eval_count": tokens,
        }))
        .into_response();
    }

    let (tx, out_rx) = mpsc::channel::<Result<String, Infallible>>(32);
    let model = req.model;
    tokio::spawn(async move {
        let mut guard = CancelOnDrop::new(cancel);
        let mut tokens = 0u64;
        while let Some(item) = rx.recv().await {
            if let Ok(chunk) = item {
                tokens = tokens.max(chunk.tokens_generated);
                let payload = serde_json::json!({
                    "model": model,
                    "message": { "role": "assistant", "content": chunk.text },
                    "done": chunk.done,
                });
                let done = chunk.done;
                if tx.send(Ok(format!("{payload}\n"))).await.is_err() {
                    return;
                }
                if done {
                    guard.mark_completed();
                    record_speed(&state, &node_id, tokens, started.elapsed());
                    return;
                }
            } else {
                return;
            }
        }
    });

    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/x-ndjson")
        .body(axum::body::Body::from_stream(ReceiverStream::new(out_rx)))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

// ---- OpenAI endpoints ----

async fn openai_models_handler(State(state): State<GatewayState>) -> Json<serde_json::Value> {
    let data: Vec<serde_json::Value> = state
        .backend
        .list_models()
        .into_iter()
        .map(|m| {
            serde_json::json!({
                "id": m.id,
                "object": "model",
                "owned_by": format!("mesh-node:{}", m.node_id.0),
            })
        })
        .collect();
    Json(serde_json::json!({ "object": "list", "data": data }))
}

#[derive(Debug, Deserialize)]
struct OpenAiChatRequest {
    model: String,
    #[serde(default)]
    messages: Vec<ChatMessage>,
    #[serde(default)]
    stream: bool,
}

async fn openai_chat_completions_handler(
    State(state): State<GatewayState>,
    Json(req): Json<OpenAiChatRequest>,
) -> Response {
    let info = state
        .backend
        .list_models()
        .into_iter()
        .find(|m| m.id == req.model);
    let node_id = info
        .as_ref()
        .map(|m| m.node_id.clone())
        .unwrap_or_else(|| NodeId("local".into()));
    let size = info.as_ref().map(|m| m.size_bytes).unwrap_or(0);

    if let Ok(mut cache) = state.warm_cache.lock() {
        cache.touch(req.model.clone(), node_id.clone(), size, Instant::now());
    }

    let cancel = CancellationToken::new(state.cancelled_requests.clone());
    let mut rx = state
        .backend
        .stream_chat(req.model.clone(), req.messages, cancel.clone());
    let started = Instant::now();
    let completion_id = format!("chatcmpl-{}", uuid::Uuid::new_v4());

    if !req.stream {
        let mut full = String::new();
        let mut tokens = 0u64;
        while let Some(item) = rx.recv().await {
            match item {
                Ok(chunk) => {
                    full.push_str(&chunk.text);
                    tokens = tokens.max(chunk.tokens_generated);
                    if chunk.done {
                        break;
                    }
                }
                Err(e) => {
                    return (StatusCode::BAD_GATEWAY, e.to_string()).into_response();
                }
            }
        }
        record_speed(&state, &node_id, tokens, started.elapsed());
        return Json(serde_json::json!({
            "id": completion_id,
            "object": "chat.completion",
            "model": req.model,
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": full },
                "finish_reason": "stop"
            }],
            "usage": {
                "completion_tokens": tokens
            }
        }))
        .into_response();
    }

    let (tx, out_rx) = mpsc::channel::<Result<Event, Infallible>>(32);
    let model = req.model;
    tokio::spawn(async move {
        let mut guard = CancelOnDrop::new(cancel);
        let mut tokens = 0u64;
        while let Some(item) = rx.recv().await {
            match item {
                Ok(chunk) => {
                    tokens = tokens.max(chunk.tokens_generated);
                    let finish_reason = if chunk.done {
                        serde_json::json!("stop")
                    } else {
                        serde_json::Value::Null
                    };
                    let payload = serde_json::json!({
                        "id": completion_id,
                        "object": "chat.completion.chunk",
                        "model": model,
                        "choices": [{
                            "index": 0,
                            "delta": { "content": chunk.text },
                            "finish_reason": finish_reason
                        }]
                    });
                    if tx
                        .send(Ok(Event::default().data(payload.to_string())))
                        .await
                        .is_err()
                    {
                        return; // SSE drop triggers cancellation hook!
                    }
                    if chunk.done {
                        if tx.send(Ok(Event::default().data("[DONE]"))).await.is_ok() {
                            guard.mark_completed();
                            record_speed(&state, &node_id, tokens, started.elapsed());
                        }
                        return;
                    }
                }
                Err(_) => return,
            }
        }
    });

    Sse::new(ReceiverStream::new(out_rx))
        .keep_alive(KeepAlive::default())
        .into_response()
}

fn record_speed(state: &GatewayState, node_id: &NodeId, tokens: u64, elapsed: Duration) {
    if tokens == 0 {
        return;
    }
    if let Ok(mut tracker) = state.speed_tracker.lock() {
        tracker.record(node_id, tokens, elapsed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockBackend {
        models: Vec<GatewayModelInfo>,
        delay_per_token: Duration,
    }

    impl LlmBackend for MockBackend {
        fn list_models(&self) -> Vec<GatewayModelInfo> {
            self.models.clone()
        }

        fn stream_generate(
            &self,
            _model: String,
            _prompt: String,
            cancel: CancellationToken,
        ) -> mpsc::Receiver<Result<TokenChunk, LlmError>> {
            let (tx, rx) = mpsc::channel(8);
            let delay = self.delay_per_token;
            tokio::spawn(async move {
                let words = ["hello", " ", "mesh", "!"];
                for (i, w) in words.iter().enumerate() {
                    if cancel.is_cancelled() {
                        return;
                    }
                    tokio::time::sleep(delay).await;
                    let done = i + 1 == words.len();
                    if tx
                        .send(Ok(TokenChunk {
                            text: (*w).to_string(),
                            done,
                            tokens_generated: (i + 1) as u64,
                        }))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            });
            rx
        }

        fn stream_chat(
            &self,
            model: String,
            messages: Vec<ChatMessage>,
            cancel: CancellationToken,
        ) -> mpsc::Receiver<Result<TokenChunk, LlmError>> {
            let prompt = messages
                .last()
                .map(|m| m.content.clone())
                .unwrap_or_default();
            self.stream_generate(model, prompt, cancel)
        }
    }

    #[test]
    fn warm_cache_evicts_expired_and_lru_entries() {
        let mut cache = WarmModelCache::new(Duration::from_secs(600), 10_000);
        let t0 = Instant::now();
        let node = NodeId("n1".into());

        assert!(cache.touch("m1", node.clone(), 4_000, t0).is_empty());
        assert!(cache
            .touch("m2", node.clone(), 4_000, t0 + Duration::from_secs(10))
            .is_empty());
        // Promote m1 so m2 is LRU.
        assert!(cache
            .touch("m1", node.clone(), 4_000, t0 + Duration::from_secs(20))
            .is_empty());

        // Adding 4_000 exceeds 10_000 -> evicts m2 (LRU).
        let evicted = cache.touch("m3", node.clone(), 4_000, t0 + Duration::from_secs(30));
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].model_id, "m2");
        assert!(cache.is_warm("m1", t0 + Duration::from_secs(30)));
        assert!(cache.is_warm("m3", t0 + Duration::from_secs(30)));

        // After 10 minutes idle, remaining entries expire.
        let expired = cache.evict_expired(t0 + Duration::from_secs(631));
        assert_eq!(expired.len(), 2);
        assert!(cache.is_empty());
    }

    #[tokio::test]
    async fn gateway_serves_ollama_and_openai_with_sse_and_cancellation() {
        let backend = Arc::new(MockBackend {
            models: vec![GatewayModelInfo {
                id: "llama3.2:3b".into(),
                size_bytes: 2_000_000_000,
                quantization: Some("Q4_K_M".into()),
                digest: Some("sha256:deadbeef".into()),
                node_id: NodeId("worker-1".into()),
            }],
            delay_per_token: Duration::from_millis(10),
        });
        let state = GatewayState::new(backend, 16 * 1024 * 1024 * 1024, DEFAULT_WARM_TTL);
        let app = gateway_router(state.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. /api/tags
        let tags: serde_json::Value = client
            .get(format!("{base}/api/tags"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(tags["models"][0]["name"], "llama3.2:3b");

        // 2. /v1/models
        let models: serde_json::Value = client
            .get(format!("{base}/v1/models"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(models["data"][0]["id"], "llama3.2:3b");

        // 3. /api/generate (non-streaming) + speed measurement
        let gen: serde_json::Value = client
            .post(format!("{base}/api/generate"))
            .json(&serde_json::json!({
                "model": "llama3.2:3b",
                "prompt": "hi",
                "stream": false
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(gen["response"], "hello mesh!");
        assert_eq!(gen["done"], true);

        {
            let tracker = state.speed_tracker.lock().unwrap();
            let spd = tracker.get(&NodeId("worker-1".into())).unwrap();
            assert_eq!(spd.total_tokens, 4);
            assert!(spd.ewma_tokens_per_sec > 0.0);
        }

        // 4. /v1/chat/completions (SSE)
        let sse_body = client
            .post(format!("{base}/v1/chat/completions"))
            .json(&serde_json::json!({
                "model": "llama3.2:3b",
                "messages": [{"role": "user", "content": "hi"}],
                "stream": true
            }))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(sse_body.contains("data: "));
        assert!(sse_body.contains("[DONE]"));

        // 5. Client disconnect mid-SSE triggers cancellation hook.
        let slow_backend = Arc::new(MockBackend {
            models: vec![GatewayModelInfo {
                id: "slow-model".into(),
                size_bytes: 1_000,
                quantization: None,
                digest: None,
                node_id: NodeId("worker-2".into()),
            }],
            delay_per_token: Duration::from_millis(80),
        });
        let slow_state = GatewayState::new(slow_backend, 1024 * 1024, DEFAULT_WARM_TTL);
        let slow_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let slow_addr = slow_listener.local_addr().unwrap();
        let slow_app = gateway_router(slow_state.clone());
        tokio::spawn(async move {
            axum::serve(slow_listener, slow_app).await.unwrap();
        });

        let mut resp = client
            .post(format!("http://{slow_addr}/v1/chat/completions"))
            .json(&serde_json::json!({
                "model": "slow-model",
                "messages": [{"role": "user", "content": "hi"}],
                "stream": true
            }))
            .send()
            .await
            .unwrap();
        let _first_chunk = resp.chunk().await.unwrap();
        drop(resp); // Drop SSE client early.
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(slow_state.cancelled_requests.load(Ordering::SeqCst) >= 1);
    }
}
