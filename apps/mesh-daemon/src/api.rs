//! REST surface for the Mesh-Compute daemon.
//!
//! The desktop application talks to this same surface through Tauri IPC, and
//! remote workers/clients talk to it over loopback or the LAN. Every handler
//! reads or mutates the shared [`AppState`]; there are no stub responses.

use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use tower_http::cors::CorsLayer;

use crate::state::{
    AppState, CompleteTaskRequest, CreateNetworkRequest, HarnessModelView, HeartbeatRequest,
    JoinNetworkRequest, ProgressRequest, RegisterNodeRequest, SubmitTaskRequest,
};

#[derive(Debug)]
pub struct ApiError(pub StatusCode, pub String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
    }
}

type ApiResult<T> = Result<Json<T>, ApiError>;

/// One template plus a list of per-shard overrides.
#[derive(Debug, Deserialize)]
pub struct BatchSubmitRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub workload_type: Option<String>,
    #[serde(default)]
    pub priority: Option<String>,
    /// Shared payload; each shard object is merged over it.
    #[serde(default)]
    pub payload: Option<Value>,
    #[serde(default)]
    pub shards: Vec<Value>,
    #[serde(default)]
    pub requirements: Option<mesh_types::TaskRequirements>,
    #[serde(default)]
    pub estimated_ms: Option<u64>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub submitted_by: Option<String>,
}

/// The folder of the web app, when this daemon was started as a test server
/// that devices open in a browser (`MESH_WEB_DIR`).
fn web_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("MESH_WEB_DIR")
        .map(std::path::PathBuf::from)
        .filter(|dir| dir.join("index.html").is_file())
}

/// Serve one file of the web app. Only plain relative names are accepted.
async fn web_file(uri: axum::http::Uri) -> Response {
    let not_found = || (StatusCode::NOT_FOUND, "not found").into_response();
    let Some(root) = web_dir() else {
        return not_found();
    };
    let name = uri.path().trim_start_matches('/');
    let name = if name.is_empty() { "index.html" } else { name };
    let safe = !name.starts_with("api/")
        && !name.contains('\\')
        && !name.contains(':')
        && name.split('/').all(|part| !part.is_empty() && part != "..");
    if !safe {
        return not_found();
    }
    let path = root.join(name);
    let Ok(bytes) = tokio::fs::read(&path).await else {
        return not_found();
    };
    let kind = match path.extension().and_then(|e| e.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript",
        Some("css") => "text/css",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("json") => "application/json",
        _ => "application/octet-stream",
    };
    ([(axum::http::header::CONTENT_TYPE, kind)], bytes).into_response()
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(root))
        .route("/health", get(health))
        .route("/api/v1/cluster", get(cluster))
        .route("/api/v1/cluster/session", get(cluster_session))
        .route("/api/v1/cluster/create", post(cluster_create))
        .route("/api/v1/cluster/join", post(cluster_join))
        .route("/api/v1/cluster/reset", post(cluster_reset))
        .route("/api/v1/network/session", get(cluster_session))
        .route("/api/v1/network/endpoints", get(network_endpoints))
        .route("/api/v1/network/create", post(cluster_create))
        .route("/api/v1/network/join", post(cluster_join))
        .route("/api/v1/network/reset", post(cluster_reset))
        .route("/api/v1/network/room", delete(cluster_reset))
        .route("/api/v1/stream/probe", get(stream_probe_handler))
        .route("/api/v1/stream/summary", get(stream_summary))
        .route("/api/v1/stream/library", get(stream_library))
        .route("/api/v1/stream/scan", post(stream_scan))
        .route("/api/v1/stream/library/add", post(stream_library_add))
        .route("/api/v1/stream/library/remove", post(stream_library_remove))
        .route("/api/v1/stream/session", get(stream_session))
        .route("/api/v1/stream/start", post(stream_start))
        .route("/api/v1/stream/play", post(stream_play))
        .route("/api/v1/stream/stop", post(stream_stop))
        .route("/api/v1/stream/leave", post(stream_leave))
        .route("/api/v1/stream/controller", post(stream_controller))
        .route("/api/v1/stream/bindings", get(stream_bindings_get).post(stream_bindings_save))
        .route("/api/v1/stream/browse", get(stream_browse))
        .route("/api/v1/stream/media", get(stream_media))
        .route("/api/v1/stream/mjpeg", get(stream_mjpeg))
        .route("/api/v1/stream/input", post(stream_input))
        .route("/api/v1/blocked", get(blocked_list).post(blocked_set))
        .route("/api/v1/nodes", get(nodes))
        .route("/api/v1/nodes/:id", get(node).delete(node_delete))
        .route("/api/v1/tasks", get(tasks).post(submit))
        .route("/api/v1/tasks/batch", post(submit_batch))
        .route("/api/v1/tasks/:id", get(task))
        .route("/api/v1/tasks/:id/cancel", post(cancel))
        .route("/api/v1/tasks/:id/schedule", post(schedule))
        .route("/api/v1/tasks/:id/artifacts", get(task_artifact_list))
        .route("/api/v1/tasks/:id/restored", post(task_restored))
        .route("/api/v1/tasks/:id/manifest", get(task_manifest))
        .route(
            "/api/v1/tasks/:id/artifacts/:role/*name",
            get(task_artifact_get)
                .put(task_artifact_put)
                .layer(DefaultBodyLimit::max(
                    crate::artifacts::MAX_ARTIFACT_BYTES as usize,
                )),
        )
        .route("/api/v1/metrics", get(metrics))
        .route("/api/v1/system", get(system))
        .route("/api/v1/harness", get(harness_status))
        .route("/api/v1/harness/models", get(harness_models))
        .route("/api/v1/llm/config", get(llm_config).post(llm_config_set))
        .route("/api/v1/llm/announce", post(llm_announce))
        .route("/api/v1/llm/chat", post(llm_chat))
        .route("/api/v1/events", get(events_feed))
        .route("/api/v1/jobs/sources", get(jobs_sources))
        .route("/api/v1/jobs/scan", post(jobs_scan))
        .route("/api/v1/pairing", post(pairing))
        .route("/api/v1/pairing/verify", post(pairing_verify))
        .route("/api/v1/worker/register", post(worker_register))
        .route("/api/v1/worker/heartbeat", post(worker_heartbeat))
        .route("/api/v1/worker/next", post(worker_next))
        .route("/api/v1/worker/complete", post(worker_complete))
        .route("/api/v1/worker/progress", post(worker_progress))
        .route("/api/v1/worker/reject", post(worker_reject))
        .fallback(web_file)
        .layer(CorsLayer::permissive())
        .with_state(state)
}

// ---------------------------------------------------------------------------
// Read endpoints
// ---------------------------------------------------------------------------

/// The landing route. There is no worker page any more: workers are native
/// agents that speak `/api/v1/worker/*`, so the root reports what this port is
/// serving instead of a 404.
/// The web app when serving one, otherwise the service status.
async fn root(state: State<Arc<AppState>>, uri: axum::http::Uri) -> Response {
    if web_dir().is_some() {
        return web_file(uri).await;
    }
    service_status(state).await.into_response()
}

async fn service_status(State(s): State<Arc<AppState>>) -> ApiResult<Value> {
    let cluster = s.cluster_view();
    Ok(Json(json!({
        "service": "mesh-coordinator",
        "room": cluster.room_name,
        "tasks": cluster.task_count,
        "nodes": cluster.node_count,
    })))
}

async fn health() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

async fn cluster(
    State(s): State<Arc<AppState>>,
    Query(q): Query<TasksQuery>,
) -> ApiResult<Value> {
    // Counted for the caller: a device that just joined must not be shown a
    // task total its own list does not contain.
    let c = s.cluster_view_scoped(q.node_id.as_deref());
    Ok(Json(serde_json::to_value(c).map_err(|e| anyhow::anyhow!(e))?))
}

async fn cluster_session(
    State(s): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> ApiResult<Value> {
    let caller = params.get("node_id").map(String::as_str);
    Ok(Json(
        serde_json::to_value(s.network_session_for(caller)).map_err(|e| anyhow::anyhow!(e))?,
    ))
}

async fn network_endpoints() -> Json<Value> {
    let ips = crate::control::local_lan_ips();
    Json(json!({
        "status": "ok",
        "ips": ips,
        "port": 8080
    }))
}

// -- stream with mesh ------------------------------------------------------

async fn stream_probe_handler() -> ApiResult<Value> {
    Ok(Json(
        serde_json::to_value(crate::stream::probe()).map_err(|e| anyhow::anyhow!(e))?,
    ))
}

async fn stream_summary(State(s): State<Arc<AppState>>) -> ApiResult<Value> {
    let games = s.stream.library();
    let session = s.stream.session();
    Ok(Json(json!({
        "revision": s.stream.revision(),
        "game_count": games.len(),
        "games": games,
        "session": session,
        "sessions": s.stream.sessions(),
        "ready": crate::stream::can_host_here(),
    })))
}

async fn stream_library(State(s): State<Arc<AppState>>) -> ApiResult<Value> {
    Ok(Json(json!({
        "games": s.stream.library(),
        "revision": s.stream.revision(),
    })))
}

async fn stream_scan(
    State(s): State<Arc<AppState>>,
    connect: Option<axum::extract::ConnectInfo<std::net::SocketAddr>>,
    Query(params): Query<HashMap<String, String>>,
) -> ApiResult<Value> {
    host_only(connect, params.get("node_id").map(String::as_str), &s)?;
    let games = s.stream.scan_games();
    Ok(Json(json!({
        "games": games,
        "revision": s.stream.revision(),
    })))
}

/// Gate the stream actions that run a program or read the disk.
///
/// These routes launch an executable as the logged-in user and enumerate the
/// filesystem, so they must never answer a joined device. The desktop shell
/// hides them from a worker, but the shell is not the trust boundary: a device
/// could call them directly. Only the host itself (loopback) or a node the
/// coordinator registered as admin may call them.
fn host_only(
    connect: Option<axum::extract::ConnectInfo<std::net::SocketAddr>>,
    caller: Option<&str>,
    s: &Arc<AppState>,
) -> Result<(), ApiError> {
    let from_loopback = connect
        .map(|axum::extract::ConnectInfo(addr)| addr.ip().is_loopback())
        .unwrap_or(false);
    let caller_is_admin = caller.map(|id| s.is_admin_node(id)).unwrap_or(false);
    if from_loopback || caller_is_admin {
        Ok(())
    } else {
        Err(ApiError(
            StatusCode::FORBIDDEN,
            "only the host that runs the game can do this".into(),
        ))
    }
}

fn member_or_host(
    connect: Option<axum::extract::ConnectInfo<std::net::SocketAddr>>,
    caller: Option<&str>,
    s: &Arc<AppState>,
) -> Result<(), ApiError> {
    let from_loopback = connect
        .map(|axum::extract::ConnectInfo(addr)| addr.ip().is_loopback())
        .unwrap_or(false);
    let caller_is_member = caller
        .map(|id| s.is_member_node(id) && !s.blocked().iter().any(|b| b == id))
        .unwrap_or(false);
    if from_loopback || caller_is_member {
        Ok(())
    } else {
        Err(ApiError(
            StatusCode::FORBIDDEN,
            "join this room before accessing the game stream".into(),
        ))
    }
}

async fn stream_library_add(
    State(s): State<Arc<AppState>>,
    connect: Option<axum::extract::ConnectInfo<std::net::SocketAddr>>,
    Query(params): Query<HashMap<String, String>>,
    Json(req): Json<Value>,
) -> ApiResult<Value> {
    host_only(connect, params.get("node_id").map(String::as_str), &s)?;
    let path = req
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let app = req.get("app").and_then(Value::as_bool).unwrap_or(false);
    match s.stream.add_game(&path).map(|game| {
        s.stream.set_desktop_app(&game.id, app).unwrap_or(game)
    }) {
        Ok(game) => Ok(Json(json!({ "game": game, "games": s.stream.library() }))),
        Err(e) => Err(ApiError(StatusCode::BAD_REQUEST, e.to_string())),
    }
}

async fn stream_library_remove(
    State(s): State<Arc<AppState>>,
    connect: Option<axum::extract::ConnectInfo<std::net::SocketAddr>>,
    Query(params): Query<HashMap<String, String>>,
    Json(req): Json<Value>,
) -> ApiResult<Value> {
    host_only(connect, params.get("node_id").map(String::as_str), &s)?;
    let id = req.get("id").and_then(Value::as_str).unwrap_or_default();
    if !s.stream.remove_game(id) {
        return Err(ApiError(StatusCode::NOT_FOUND, "game not found".into()));
    }
    Ok(Json(json!({ "games": s.stream.library() })))
}

/// Which seat a request belongs to. The host's own machine (and its own node
/// id) is the `host` seat; any other room member is their node id.
async fn blocked_list(State(s): State<Arc<AppState>>) -> ApiResult<Value> {
    Ok(Json(json!({ "blocked": s.blocked() })))
}

/// Only the host's own machine may change who is blocked.
async fn blocked_set(
    State(s): State<Arc<AppState>>,
    connect: Option<axum::extract::ConnectInfo<std::net::SocketAddr>>,
    Json(req): Json<Value>,
) -> ApiResult<Value> {
    if !connect.is_some_and(|c| c.0.ip().is_loopback()) {
        return Err(ApiError(StatusCode::FORBIDDEN, "only the host can do this".into()));
    }
    let node = req["node_id"].as_str().unwrap_or_default();
    if node.is_empty() || node == s.local_node_id {
        return Err(ApiError(StatusCode::BAD_REQUEST, "choose another device".into()));
    }
    let list = s
        .set_blocked(node, req["blocked"].as_bool().unwrap_or(true))
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "blocked": list })))
}

fn player_of(s: &Arc<AppState>, params: &HashMap<String, String>) -> String {
    match params.get("node_id").map(String::as_str) {
        Some(id) if !id.is_empty() && id != s.local_node_id => id.to_string(),
        _ => crate::stream::HOST_PLAYER.to_string(),
    }
}

async fn stream_session(
    State(s): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> ApiResult<Value> {
    let mine = params
        .get("node_id")
        .map(|_| player_of(&s, &params))
        .and_then(|player| s.stream.session_for(&player));
    Ok(Json(json!({
        "session": mine.or_else(|| s.stream.session()),
        "sessions": s.stream.sessions(),
    })))
}

async fn stream_start(
    State(s): State<Arc<AppState>>,
    connect: Option<axum::extract::ConnectInfo<std::net::SocketAddr>>,
    Query(params): Query<HashMap<String, String>>,
    Json(req): Json<Value>,
) -> ApiResult<Value> {
    host_only(connect, params.get("node_id").map(String::as_str), &s)?;
    let game_id = req
        .get("game_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let spec = crate::stream::parse_client(
        req.get("client").cloned().unwrap_or(Value::Null),
    );
    match s.stream.start(&game_id, &spec) {
        Ok(session) => Ok(Json(json!({ "session": session }))),
        Err(e) => Err(ApiError(StatusCode::BAD_REQUEST, e.to_string())),
    }
}

/// Joined room members (such as the phone app) can tap Play on any game the
/// host exposed in its library: joins if already live, or starts it on-demand.
async fn stream_play(
    State(s): State<Arc<AppState>>,
    connect: Option<axum::extract::ConnectInfo<std::net::SocketAddr>>,
    Query(params): Query<HashMap<String, String>>,
    Json(req): Json<Value>,
) -> ApiResult<Value> {
    let caller = params
        .get("node_id")
        .map(String::as_str)
        .or_else(|| req.get("node_id").and_then(Value::as_str));
    member_or_host(connect, caller, &s)?;
    let game_id = req
        .get("game_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let spec = crate::stream::parse_client(
        req.get("client").cloned().unwrap_or(Value::Null),
    );
    let player = player_of(&s, &params);
    match s.stream.play(&game_id, &spec, &player) {
        Ok(session) => {
            let controls = s.stream.bindings_for_game(&session.game_id, None);
            Ok(Json(json!({ "session": session, "controls": controls })))
        }
        Err(e) => Err(ApiError(StatusCode::BAD_REQUEST, e.to_string())),
    }
}

async fn stream_bindings_get(
    State(s): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> ApiResult<Value> {
    let game_id = params.get("game_id").map(String::as_str).unwrap_or("");
    let profile = params.get("profile").map(String::as_str);
    let map = s.stream.bindings_for_game(game_id, profile);
    Ok(Json(json!({
        "controls": map,
        "profiles": crate::stream_controls::available_profiles(),
    })))
}

async fn stream_bindings_save(
    State(s): State<Arc<AppState>>,
    connect: Option<axum::extract::ConnectInfo<std::net::SocketAddr>>,
    Query(params): Query<HashMap<String, String>>,
    Json(req): Json<Value>,
) -> ApiResult<Value> {
    let caller = params
        .get("node_id")
        .map(String::as_str)
        .or_else(|| req.get("node_id").and_then(Value::as_str));
    member_or_host(connect, caller, &s)?;

    if req.get("reset").and_then(Value::as_bool).unwrap_or(false) {
        let gid = req.get("game_id").and_then(Value::as_str).unwrap_or("");
        s.stream.controls.clear_custom(gid);
        let map = s.stream.bindings_for_game(gid, None);
        return Ok(Json(json!({ "controls": map })));
    }

    if let Some(controls_val) = req.get("controls") {
        let map: crate::stream_controls::GameControlMap =
            serde_json::from_value(controls_val.clone())
                .map_err(|e| ApiError(StatusCode::BAD_REQUEST, e.to_string()))?;
        let saved = s.stream.controls.save_custom(map);
        return Ok(Json(json!({ "controls": saved })));
    }

    let gid = req.get("game_id").and_then(Value::as_str).unwrap_or("");
    let profile = req.get("profile_id").and_then(Value::as_str);
    let map = s.stream.bindings_for_game(gid, profile);
    let saved = s.stream.controls.save_custom(map);
    Ok(Json(json!({ "controls": saved })))
}

struct ByteChannelStream(tokio::sync::mpsc::Receiver<Result<Bytes, std::io::Error>>);

impl tokio_stream::Stream for ByteChannelStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

fn parse_capture_spec(params: &HashMap<String, String>) -> crate::stream_relay::CaptureSpec {
    let w = params.get("w").and_then(|v| v.parse().ok()).unwrap_or(1280);
    let h = params.get("h").and_then(|v| v.parse().ok()).unwrap_or(720);
    let fps = params.get("fps").and_then(|v| v.parse().ok()).unwrap_or(30);
    let q = params.get("q").and_then(|v| v.parse().ok()).unwrap_or(62);
    crate::stream_relay::CaptureSpec::clamped(w, h, fps, q)
}

async fn stream_media(
    State(s): State<Arc<AppState>>,
    connect: Option<axum::extract::ConnectInfo<std::net::SocketAddr>>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    member_or_host(connect, params.get("node_id").map(String::as_str), &s)?;
    let spec = parse_capture_spec(&params);
    let want_audio = params.get("audio").map(|v| v != "0").unwrap_or(true);
    let Some(relay) = s.stream.relay_for(&player_of(&s, &params)) else {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "no game is streaming right now".into(),
        ));
    };
    let mut guard = relay.subscribe_viewer(Some(spec));
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(6);

    tokio::spawn(async move {
        let mut last_seq = 0u64;
        // Send initial frame immediately if one is already buffered.
        let init_frame = guard.video_rx.borrow().clone();
        if let Some(frame) = init_frame {
            last_seq = frame.seq;
            let pkt = crate::stream_relay::encode_media_packet(
                crate::stream_relay::PACKET_VIDEO_JPEG,
                frame.width as u16,
                frame.height as u16,
                &frame.jpeg,
            );
            if tx.send(Ok(Bytes::from(pkt))).await.is_err() {
                return;
            }
        }
        loop {
            tokio::select! {
                changed = guard.video_rx.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let maybe = guard.video_rx.borrow_and_update().clone();
                    if let Some(frame) = maybe {
                        if frame.seq > last_seq {
                            last_seq = frame.seq;
                            let pkt = crate::stream_relay::encode_media_packet(
                                crate::stream_relay::PACKET_VIDEO_JPEG,
                                frame.width as u16,
                                frame.height as u16,
                                &frame.jpeg,
                            );
                            if tx.send(Ok(Bytes::from(pkt))).await.is_err() {
                                break;
                            }
                        }
                    }
                }
                audio_res = guard.audio_rx.recv(), if want_audio => {
                    match audio_res {
                        Ok(audio) => {
                            let pkt = crate::stream_relay::encode_media_packet(
                                crate::stream_relay::PACKET_AUDIO_PCM16,
                                (audio.sample_rate / 10) as u16,
                                audio.channels,
                                &audio.pcm_le,
                            );
                            if tx.try_send(Ok(Bytes::from(pkt))).is_err() {
                                // Drop audio chunk on backpressure rather than delaying video
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    });

    Ok(Response::builder()
        .status(StatusCode::OK)
        .header("Content-Type", "application/octet-stream")
        .header("Cache-Control", "no-store")
        .body(axum::body::Body::from_stream(ByteChannelStream(rx)))
        .unwrap())
}

async fn stream_mjpeg(
    State(s): State<Arc<AppState>>,
    connect: Option<axum::extract::ConnectInfo<std::net::SocketAddr>>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    member_or_host(connect, params.get("node_id").map(String::as_str), &s)?;
    let spec = parse_capture_spec(&params);
    let Some(relay) = s.stream.relay_for(&player_of(&s, &params)) else {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "no game is streaming right now".into(),
        ));
    };
    let mut guard = relay.subscribe_viewer(Some(spec));
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(4);

    tokio::spawn(async move {
        let mut last_seq = 0u64;
        loop {
            if guard.video_rx.changed().await.is_err() {
                break;
            }
            let maybe = guard.video_rx.borrow_and_update().clone();
            if let Some(frame) = maybe {
                if frame.seq > last_seq {
                    last_seq = frame.seq;
                    let header = format!(
                        "--meshframe\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
                        frame.jpeg.len()
                    );
                    let mut buf = Vec::with_capacity(header.len() + frame.jpeg.len() + 2);
                    buf.extend_from_slice(header.as_bytes());
                    buf.extend_from_slice(&frame.jpeg);
                    buf.extend_from_slice(b"\r\n");
                    if tx.send(Ok(Bytes::from(buf))).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(
            "Content-Type",
            "multipart/x-mixed-replace; boundary=meshframe",
        )
        .header("Cache-Control", "no-store")
        .body(axum::body::Body::from_stream(ByteChannelStream(rx)))
        .unwrap())
}

async fn stream_input(
    State(s): State<Arc<AppState>>,
    connect: Option<axum::extract::ConnectInfo<std::net::SocketAddr>>,
    Query(params): Query<HashMap<String, String>>,
    Json(payload): Json<crate::stream_relay::InputPayload>,
) -> ApiResult<Value> {
    member_or_host(connect, params.get("node_id").map(String::as_str), &s)?;
    let events = payload.into_events();
    let count = events.len();
    // Input for a stream that has already ended (a late key-up, a release-all
    // on the way out) is harmless, so it is not an error.
    let Some(relay) = s.stream.relay_for(&player_of(&s, &params)) else {
        return Ok(Json(json!({ "ok": true, "applied": 0, "streaming": false })));
    };
    relay.apply_events(&events);
    s.stream.log_input(&player_of(&s, &params), &events);
    Ok(Json(json!({ "ok": true, "applied": count })))
}

async fn stream_stop(
    State(s): State<Arc<AppState>>,
    connect: Option<axum::extract::ConnectInfo<std::net::SocketAddr>>,
    Query(params): Query<HashMap<String, String>>,
) -> ApiResult<Value> {
    // Stopping kills the host's game. A joined device may watch the stream,
    // but ending it is the host's decision.
    host_only(connect, params.get("node_id").map(String::as_str), &s)?;
    match s.stream.stop() {
        Ok(session) => Ok(Json(json!({ "session": session }))),
        Err(e) => Err(ApiError(StatusCode::BAD_REQUEST, e.to_string())),
    }
}

/// A joined player gives up their own seat. The host's game and everyone
/// else's stay up.
async fn stream_leave(
    State(s): State<Arc<AppState>>,
    connect: Option<axum::extract::ConnectInfo<std::net::SocketAddr>>,
    Query(params): Query<HashMap<String, String>>,
) -> ApiResult<Value> {
    member_or_host(connect, params.get("node_id").map(String::as_str), &s)?;
    let player = player_of(&s, &params);
    match s.stream.leave(&player) {
        Ok(session) => Ok(Json(json!({ "session": session }))),
        Err(e) => Err(ApiError(StatusCode::BAD_REQUEST, e.to_string())),
    }
}

async fn stream_browse(
    State(s): State<Arc<AppState>>,
    connect: Option<axum::extract::ConnectInfo<std::net::SocketAddr>>,
    Query(params): Query<HashMap<String, String>>,
) -> ApiResult<Value> {
    // The picker walks the host's disk; a joined device has no business there.
    host_only(connect, params.get("node_id").map(String::as_str), &s)?;
    let path = params.get("path").map(String::as_str).unwrap_or("");
    match crate::stream::browse(path) {
        Ok(result) => Ok(Json(
            serde_json::to_value(result).map_err(|e| anyhow::anyhow!(e))?,
        )),
        Err(e) => Err(ApiError(StatusCode::BAD_REQUEST, e.to_string())),
    }
}

async fn stream_controller(Json(req): Json<Value>) -> ApiResult<Value> {    // Accept either `{ "client": {...} }` or the spec on its own.
    let spec = crate::stream::parse_client(
        req.get("client").cloned().unwrap_or_else(|| req.clone()),
    );
    Ok(Json(
        serde_json::to_value(crate::stream::controller_layout(&spec))
            .map_err(|e| anyhow::anyhow!(e))?,
    ))
}

async fn cluster_create(
    State(s): State<Arc<AppState>>,
    connect: Option<axum::extract::ConnectInfo<std::net::SocketAddr>>,
    Query(params): Query<HashMap<String, String>>,
    Json(mut req): Json<CreateNetworkRequest>,
) -> ApiResult<Value> {
    // Creating a room renames it, starts a fresh ledger and confers admin on
    // the creator. A joined device must not be able to do that to the host's
    // room, so this is restricted the same way as a reset.
    let caller = params.get("node_id").map(String::as_str);
    let from_loopback = connect
        .map(|axum::extract::ConnectInfo(addr)| addr.ip().is_loopback())
        .unwrap_or(false);
    host_only(connect, caller, &s)?;
    if !from_loopback {
        // A remote administrator may only make itself administrator. Accepting
        // an arbitrary `admin_node_id` would let one admin hand the room to a
        // third party that never asked for it.
        req.admin_node_id = caller.map(str::to_string);
    }
    let session = s.create_network(req)?;
    Ok(Json(
        serde_json::to_value(session).map_err(|e| anyhow::anyhow!(e))?,
    ))
}

async fn cluster_join(
    State(s): State<Arc<AppState>>,
    Json(req): Json<JoinNetworkRequest>,
) -> ApiResult<Value> {
    match s.join_network(req) {
        Ok(resp) => Ok(Json(
            serde_json::to_value(resp).map_err(|e| anyhow::anyhow!(e))?,
        )),
        Err(e) => Err(ApiError(StatusCode::FORBIDDEN, e.to_string())),
    }
}

async fn cluster_reset(
    State(s): State<Arc<AppState>>,
    connect: Option<axum::extract::ConnectInfo<std::net::SocketAddr>>,
    Query(params): Query<HashMap<String, String>>,
) -> ApiResult<Value> {
    // Resetting the room deletes every paired node, so it must never be
    // reachable from a joined worker. The desktop shell already hides the
    // control, but the shell is not the trust boundary: a worker could call
    // this endpoint directly. Only the host itself (loopback) or a node the
    // coordinator has registered as admin may reset.
    let caller = params.get("node_id").map(String::as_str);
    let from_loopback = connect
        .map(|axum::extract::ConnectInfo(addr)| addr.ip().is_loopback())
        .unwrap_or(false);
    let caller_is_admin = caller.map(|id| s.is_admin_node(id)).unwrap_or(false);
    if !from_loopback && !caller_is_admin {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "only the host administrator can reset the network room".into(),
        ));
    }
    let session = s.reset_network().map_err(|e| anyhow::anyhow!(e))?;
    Ok(Json(
        serde_json::to_value(session).map_err(|e| anyhow::anyhow!(e))?,
    ))
}

async fn nodes(State(s): State<Arc<AppState>>) -> ApiResult<Value> {
    Ok(Json(serde_json::to_value(s.list_nodes()).map_err(|e| anyhow::anyhow!(e))?))
}

async fn node(State(s): State<Arc<AppState>>, Path(id): Path<String>) -> ApiResult<Value> {
    match s.get_node(&id) {
        Some(n) => Ok(Json(serde_json::to_value(n).map_err(|e| anyhow::anyhow!(e))?)),
        None => Err(ApiError(StatusCode::NOT_FOUND, "node not found".into())),
    }
}

async fn node_delete(State(s): State<Arc<AppState>>, Path(id): Path<String>) -> ApiResult<Value> {
    let ok = s.remove_node(&id);
    Ok(Json(json!({ "ok": ok })))
}

#[derive(Debug, Deserialize, Default)]
struct TasksQuery {
    /// The device asking. Omit for the host itself. A device sees only tasks
    /// created at or after it joined the room.
    #[serde(default)]
    node_id: Option<String>,
}

async fn tasks(
    State(s): State<Arc<AppState>>,
    Query(q): Query<TasksQuery>,
) -> ApiResult<Value> {
    Ok(Json(
        serde_json::to_value(s.list_tasks_scoped(q.node_id.as_deref()))
            .map_err(|e| anyhow::anyhow!(e))?,
    ))
}

async fn task(
    State(s): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<TasksQuery>,
) -> ApiResult<Value> {
    if !s.task_visible_to(&id, q.node_id.as_deref()) {
        return Err(ApiError(StatusCode::NOT_FOUND, "task not found".into()));
    }
    match s.get_task(&id) {
        Some(t) => {
            let mut value = serde_json::to_value(t).map_err(|e| anyhow::anyhow!(e))?;
            if let Some(obj) = value.as_object_mut() {
                obj.insert(
                    "artifacts".into(),
                    serde_json::to_value(s.task_artifacts(&id)).map_err(|e| anyhow::anyhow!(e))?,
                );
            }
            Ok(Json(value))
        }
        None => Err(ApiError(StatusCode::NOT_FOUND, "task not found".into())),
    }
}

async fn metrics(
    State(s): State<Arc<AppState>>,
    Query(q): Query<TasksQuery>,
) -> ApiResult<Value> {
    Ok(Json(
        serde_json::to_value(s.metrics_scoped(q.node_id.as_deref()))
            .map_err(|e| anyhow::anyhow!(e))?,
    ))
}

async fn system(State(s): State<Arc<AppState>>) -> ApiResult<Value> {
    let nodes = s.list_nodes();
    let local = nodes
        .into_iter()
        .find(|n| n.node_id == s.local_node_id)
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "local node missing".into()))?;
    Ok(Json(serde_json::to_value(local).map_err(|e| anyhow::anyhow!(e))?))
}

async fn harness_status() -> ApiResult<Value> {
    let status = crate::harness::status().await;
    Ok(Json(
        serde_json::to_value(status).map_err(|e| anyhow::anyhow!(e))?,
    ))
}

async fn harness_models() -> ApiResult<Vec<HarnessModelView>> {
    // Real models only: whatever the configured endpoint actually serves, plus
    // any other local server that answered the discovery probe.
    let view = crate::llm::view().await;
    let out: Vec<HarnessModelView> = view
        .models
        .into_iter()
        .map(|m| HarnessModelView {
            id: m.id,
            name: m.name,
            service: m.service,
            endpoint: m.endpoint,
            quantization: m.quantization,
            context_limit: m.context_limit,
            size_bytes: m.size_bytes,
        })
        .collect();
    tracing::debug!("harness models discovered: {}", out.len());
    Ok(Json(out))
}

// ---------------------------------------------------------------------------
// Local LLM endpoints
// ---------------------------------------------------------------------------

async fn llm_config() -> ApiResult<Value> {
    let view = crate::llm::view().await;
    Ok(Json(
        serde_json::to_value(view).map_err(|e| anyhow::anyhow!(e))?,
    ))
}

#[derive(Debug, Deserialize)]
struct LlmConfigRequest {
    endpoint: String,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    model: Option<String>,
}

async fn llm_config_set(Json(req): Json<LlmConfigRequest>) -> ApiResult<Value> {
    match crate::llm::apply(&req.endpoint, req.api_key.as_deref(), req.model.as_deref()).await {
        Ok(view) => Ok(Json(serde_json::to_value(view).map_err(|e| anyhow::anyhow!(e))?)),
        Err(e) => Err(ApiError(StatusCode::BAD_REQUEST, e.to_string())),
    }
}

async fn llm_announce(Json(body): Json<Value>) -> ApiResult<Value> {
    match crate::llm::apply_descriptor(&body).await {
        Ok(view) => Ok(Json(
            serde_json::to_value(view).map_err(|e| anyhow::anyhow!(e))?,
        )),
        Err(e) => Err(ApiError(StatusCode::BAD_REQUEST, e.to_string())),
    }
}

async fn llm_chat(Json(body): Json<Value>) -> ApiResult<Value> {
    let prompt = body
        .get("prompt")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    if prompt.trim().is_empty() {
        return Err(ApiError(StatusCode::BAD_REQUEST, "prompt is required".into()));
    }
    let model = body.get("model").and_then(|v| v.as_str());
    let max_tokens = body
        .get("max_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(512)
        .clamp(1, 8192) as u32;
    match crate::llm::chat(prompt, model, max_tokens).await {
        Ok(v) => Ok(Json(v)),
        Err(e) => Err(ApiError(StatusCode::BAD_GATEWAY, e.to_string())),
    }
}

// ---------------------------------------------------------------------------
// Events and automatic job sources
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct EventQuery {
    #[serde(default)]
    since: u64,
    /// The device asking. Task events it may not see are withheld, the same
    /// way the task list withholds the tasks themselves.
    #[serde(default)]
    node_id: Option<String>,
}

async fn events_feed(
    State(s): State<Arc<AppState>>,
    Query(q): Query<EventQuery>,
) -> ApiResult<Value> {
    let bus = crate::events::bus();
    let caller = q.node_id.as_deref();
    // An event feed is a second way to read the ledger. Anything that names a
    // task the caller cannot see is dropped, and so is anything older than the
    // caller's watermark — otherwise a device that just joined receives the
    // names, states and results of work that happened before it arrived.
    let since = s.visible_since(caller);
    let events: Vec<_> = bus
        .since(q.since)
        .into_iter()
        .filter(|e| e.ts_ms >= since)
        .filter(|e| match e.task_id.as_deref() {
            Some(id) => s.task_visible_to(id, caller),
            None => true,
        })
        .collect();
    Ok(Json(json!({
        "latest": bus.latest(),
        "events": events,
    })))
}

async fn jobs_sources() -> ApiResult<Value> {
    Ok(Json(crate::jobs::sources()))
}

async fn jobs_scan(State(s): State<Arc<AppState>>) -> ApiResult<Value> {
    let accepted = crate::jobs::scan_once(&s);
    Ok(Json(json!({ "accepted": accepted })))
}

// ---------------------------------------------------------------------------
// Task endpoints
// ---------------------------------------------------------------------------

async fn submit(
    State(s): State<Arc<AppState>>,
    Json(req): Json<SubmitTaskRequest>,
) -> ApiResult<Value> {
    match s.submit_task(req) {
        Ok(resp) => Ok(Json(serde_json::to_value(resp).map_err(|e| anyhow::anyhow!(e))?)),
        Err(e) => {
            let message = e.to_string();
            let status = if message.contains("single mode") {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::BAD_REQUEST
            };
            Err(ApiError(status, message))
        }
    }
}

async fn cancel(State(s): State<Arc<AppState>>, Path(id): Path<String>) -> ApiResult<Value> {
    let cancelled = s.cancel_task(&id);
    if !cancelled {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "task not found or already finished".into(),
        ));
    }
    Ok(Json(json!({ "task_id": id, "cancelled": true })))
}

/// Place a task whose origin submitted it with `schedule: false`.
///
/// The answer is the task's post-attempt view: `PENDING` means no worker was
/// eligible yet and the normal scheduling tick will keep trying, which is not
/// an error the origin has to handle.
async fn schedule(State(s): State<Arc<AppState>>, Path(id): Path<String>) -> ApiResult<Value> {
    match s.schedule_task(&id) {
        Ok(Some(task)) => Ok(Json(json!({
            "task_id": task.task_id,
            "state": task.state,
            "assigned_node_id": task.assigned_node_id,
            "assigned_node_name": task.assigned_node_name,
            "plan_reason": task.plan_reason,
        }))),
        Ok(None) => Err(ApiError(StatusCode::NOT_FOUND, "task not found".into())),
        Err(error) => Err(ApiError(StatusCode::CONFLICT, error.to_string())),
    }
}

// The digest and size are accepted so an origin can report what it wrote, but
// the coordinator does not trust a worker's own claim about the bytes it
// fetched; verification happens against `/manifest` instead.
#[allow(dead_code)]
#[derive(Debug, Deserialize)]
struct RestoredFile {
    /// Path relative to the origin's restore directory.
    relative: String,
    #[serde(default)]
    sha256: Option<String>,
    #[serde(default)]
    size: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct RestoredRequest {
    /// `restored` or `failed`.
    state: String,
    #[serde(default)]
    files: Vec<RestoredFile>,
}

/// The origin reports that it fetched (or failed to fetch) a task's output.
///
/// The coordinator keeps the outcome and the paths so the desktop app can show
/// a task as delivered without re-reading the filesystem.
async fn task_restored(
    State(s): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<RestoredRequest>,
) -> ApiResult<Value> {
    if s.get_task(&id).is_none() {
        return Err(ApiError(StatusCode::NOT_FOUND, "task not found".into()));
    }
    let state = match req.state.as_str() {
        "restored" | "failed" => req.state,
        other => {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                format!("state must be `restored` or `failed`, got `{other}`"),
            ))
        }
    };
    if !s.set_restore_state(&id, &state) {
        return Err(ApiError(StatusCode::NOT_FOUND, "task not found".into()));
    }
    if !req.files.is_empty() {
        let paths: Vec<String> = req.files.into_iter().map(|f| f.relative).collect();
        s.set_output_paths(&id, paths);
    }
    Ok(Json(json!({ "ok": true })))
}

/// The files a task produced, with their hashes.
///
/// Artifact hashes are not stored with the artifact, so the file is hashed here
/// on demand; that is what lets the origin verify a restore by pulling the same
/// bytes it is about to trust.
async fn task_manifest(
    State(s): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<TasksQuery>,
) -> ApiResult<Value> {
    let Some(task) = s.get_task(&id) else {
        return Err(ApiError(StatusCode::NOT_FOUND, "task not found".into()));
    };
    // A manifest names artifacts, so it is gated like the task itself.
    if !s.task_visible_to(&id, q.node_id.as_deref()) {
        return Err(ApiError(StatusCode::NOT_FOUND, "task not found".into()));
    }
    let mut outputs = Vec::new();
    for artifact in s.task_artifacts(&id) {
        if artifact.role != "out" {
            continue;
        }
        let bytes = match s.artifacts.read(&id, "out", &artifact.name) {
            Ok(bytes) => bytes,
            Err(e) => {
                tracing::warn!(task = %id, name = %artifact.name, error = %e, "manifest skipped an unreadable artifact");
                continue;
            }
        };
        outputs.push(json!({
            "name": artifact.name,
            "sha256": sha256_hex(&bytes),
            "size": bytes.len() as u64,
        }));
    }
    Ok(Json(json!({
        "task_id": task.task_id,
        "origin_node_id": task.origin_node_id,
        "outputs": outputs,
    })))
}

#[derive(Debug, Deserialize)]
struct RejectRequest {
    node_id: String,
    task_id: String,
    #[serde(default)]
    reason: String,
}

/// A worker hands a task back instead of running it (wrong hardware, no disk,
/// lost GPU). Only the node the task is assigned to may reject it.
async fn worker_reject(
    State(s): State<Arc<AppState>>,
    Json(req): Json<RejectRequest>,
) -> ApiResult<Value> {
    let reason = if req.reason.trim().is_empty() {
        "no reason given".to_string()
    } else {
        req.reason
    };
    let ok = s.reject_assignment(&req.node_id, &req.task_id, &reason);
    Ok(Json(json!({ "ok": ok })))
}

// ---------------------------------------------------------------------------
// Task artifacts (the transfer half of the fabric)
// ---------------------------------------------------------------------------

async fn task_artifact_list(
    State(s): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<TasksQuery>,
) -> ApiResult<Value> {
    if !s.task_visible_to(&id, q.node_id.as_deref()) {
        return Err(ApiError(StatusCode::NOT_FOUND, "task not found".into()));
    }
    Ok(Json(json!({
        "task_id": id,
        "artifacts": s.task_artifacts(&id),
    })))
}

async fn task_artifact_get(
    State(s): State<Arc<AppState>>,
    Path((id, role, name)): Path<(String, String, String)>,
    Query(q): Query<TasksQuery>,
) -> Response {
    if role != "in" && role != "out" {
        return ApiError(StatusCode::BAD_REQUEST, "role must be `in` or `out`".into())
            .into_response();
    }
    // Artifacts carry the task's payload and results, so they are hidden with
    // it rather than served to anyone holding an id.
    if !s.task_visible_to(&id, q.node_id.as_deref()) {
        return ApiError(StatusCode::NOT_FOUND, "task not found".into()).into_response();
    }
    match s.artifacts.read(&id, &role, &name) {
        Ok(bytes) => (
            StatusCode::OK,
            [
                (axum::http::header::CONTENT_TYPE, mime_for(&name)),
                (
                    axum::http::header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"{}\"", file_name(&name)),
                ),
            ],
            bytes,
        )
            .into_response(),
        Err(e) => ApiError(StatusCode::NOT_FOUND, e.to_string()).into_response(),
    }
}

/// A worker (or a client) uploads one produced file. The body is the file.
async fn task_artifact_put(
    State(s): State<Arc<AppState>>,
    Path((id, role, name)): Path<(String, String, String)>,
    body: Bytes,
) -> ApiResult<Value> {
    if role != "in" && role != "out" {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "role must be `in` or `out`".into(),
        ));
    }
    if s.get_task(&id).is_none() {
        return Err(ApiError(StatusCode::NOT_FOUND, "task not found".into()));
    }    match s.artifacts.put(&id, &role, &name, &body) {
        Ok(info) => Ok(Json(json!(info))),
        Err(e) => Err(ApiError(StatusCode::BAD_REQUEST, e.to_string())),
    }
}

/// Fan-out: one template payload plus one override object per shard.
///
/// Frame ranges, data shards and hyper-parameter sweeps are the same shape of
/// problem, so they share one endpoint instead of one per workload type.
async fn submit_batch(
    State(s): State<Arc<AppState>>,
    Json(req): Json<BatchSubmitRequest>,
) -> ApiResult<Value> {
    if req.shards.is_empty() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "shards must contain at least one entry".into(),
        ));
    }
    if req.shards.len() > 512 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "a batch is limited to 512 shards".into(),
        ));
    }

    let template = req.payload.clone().unwrap_or_else(|| json!({}));
    let mut submitted = Vec::with_capacity(req.shards.len());
    for (index, shard) in req.shards.iter().enumerate() {
        let mut payload = merge_payload(&template, shard);
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("shard_index".into(), json!(index));
            obj.insert("shard_count".into(), json!(req.shards.len()));
        }
        let name = match &req.name {
            Some(base) => format!("{base} [{}]", index + 1),
            None => format!("batch shard {}", index + 1),
        };
        let task = SubmitTaskRequest {
            name: Some(name),
            workload_type: req.workload_type.clone(),
            priority: req.priority.clone(),
            payload: Some(payload),
            requirements: req.requirements.clone(),
            estimated_ms: req.estimated_ms,
            timeout_ms: req.timeout_ms,
            submitted_by: req.submitted_by.clone(),
            admission_decision: None,
            output_paths: None,
            schedule: None,
        };
        match s.submit_task(task) {
            Ok(resp) => submitted.push(json!({
                "index": index,
                "task_id": resp.task_id,
                "state": resp.state,
                "assigned_node_name": resp.assigned_node_name,
            })),
            Err(e) => {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    format!("shard {index} rejected: {e}"),
                ))
            }
        }
    }

    Ok(Json(json!({
        "count": submitted.len(),
        "batch": req.name,
        "tasks": submitted,
    })))
}

fn merge_payload(template: &Value, shard: &Value) -> Value {
    let mut merged = template.clone();
    if let (Some(dst), Some(src)) = (merged.as_object_mut(), shard.as_object()) {
        for (key, value) in src {
            dst.insert(key.clone(), value.clone());
        }
        merged
    } else {
        shard.clone()
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// SHA-256 of a byte slice as lowercase hex.
///
/// Artifacts are stored without a recorded hash, and the manifest endpoint has
/// to report one so an origin can verify what it restores. The daemon has no
/// hashing dependency of its own, so the round function is inlined here rather
/// than pulling a crate in for a single digest.
fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let mut message = Vec::with_capacity(data.len() + 72);
    message.extend_from_slice(data);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&((data.len() as u64).wrapping_mul(8)).to_be_bytes());

    for chunk in message.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in w.iter_mut().take(16).enumerate() {
            let start = i * 4;
            *word = u32::from_be_bytes([
                chunk[start],
                chunk[start + 1],
                chunk[start + 2],
                chunk[start + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let (mut a, mut b, mut c, mut d) = (h[0], h[1], h[2], h[3]);
        let (mut e, mut f, mut g, mut hh) = (h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    h.iter().map(|word| format!("{word:08x}")).collect()
}

fn mime_for(name: &str) -> String {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let kind = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "mp4" => "video/mp4",
        "json" => "application/json",
        "txt" | "log" | "csv" => "text/plain; charset=utf-8",
        "blend" => "application/x-blender",
        _ => "application/octet-stream",
    };
    kind.to_string()
}

// ---------------------------------------------------------------------------
// Pairing endpoints
// ---------------------------------------------------------------------------

async fn pairing(State(s): State<Arc<AppState>>) -> ApiResult<Value> {
    Ok(Json(serde_json::to_value(s.create_pairing_code()).map_err(|e| anyhow::anyhow!(e))?))
}

async fn pairing_verify(
    State(s): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    let code = body
        .get("code")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, "missing code".into()))?;
    match s.verify_pairing_code(code) {
        Ok(true) => {
            let c = s.cluster_view();
            Ok(Json(json!({
                "accepted": true,
                "cluster_id": c.cluster_id,
                "room_name": c.room_name,
                "network_mode": c.network_mode,
            })))
        }
        Ok(false) => Ok(Json(json!({ "accepted": false, "reason": "invalid code" }))),
        Err(e) => Ok(Json(json!({ "accepted": false, "reason": e }))),
    }
}

// ---------------------------------------------------------------------------
// Worker endpoints
// ---------------------------------------------------------------------------

async fn worker_register(
    State(s): State<Arc<AppState>>,
    Json(req): Json<RegisterNodeRequest>,
) -> ApiResult<Value> {
    let resp = s.register_node(req)?;
    Ok(Json(serde_json::to_value(resp).map_err(|e| anyhow::anyhow!(e))?))
}

async fn worker_heartbeat(
    State(s): State<Arc<AppState>>,
    Json(req): Json<HeartbeatRequest>,
) -> ApiResult<Value> {
    let resp = s.heartbeat(req);
    Ok(Json(serde_json::to_value(resp).map_err(|e| anyhow::anyhow!(e))?))
}

async fn worker_next(
    State(s): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    let node_id = body
        .get("node_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, "missing node_id".into()))?;
    Ok(Json(json!({ "task": s.claim_next(node_id) })))
}

async fn worker_complete(
    State(s): State<Arc<AppState>>,
    Json(req): Json<CompleteTaskRequest>,
) -> ApiResult<Value> {
    // `node_id` and the optional `fencing_token` travel in the request body and
    // are enforced in `complete_task`: a stale token or a foreign node is
    // refused there, and this endpoint reports the refusal as `ok: false`.
    let ok = s.complete_task(req);
    Ok(Json(json!({ "ok": ok })))
}

async fn worker_progress(
    State(s): State<Arc<AppState>>,
    Json(req): Json<ProgressRequest>,
) -> ApiResult<Value> {
    s.update_progress(&req.task_id, req.progress);
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_state() -> Arc<AppState> {
        let mut cfg = mesh_config::MeshConfig::default();
        cfg.node.display_name = "api-test".into();
        AppState::open_in_memory(&cfg).unwrap()
    }

    fn submit(name: &str) -> SubmitTaskRequest {
        SubmitTaskRequest {
            name: Some(name.into()),
            workload_type: Some("native".into()),
            priority: None,
            payload: Some(json!({"command": "echo hi"})),
            requirements: None,
            estimated_ms: None,
            timeout_ms: None,
            submitted_by: None,
            admission_decision: None,
            output_paths: None,
            schedule: None,
        }
    }

    /// The landing route is a JSON status now that the browser worker page is
    /// gone, and `/worker` is not a route at all.
    #[tokio::test]
    async fn root_is_json_status_and_there_is_no_worker_page() {
        use axum::body::Body;
        use tower::ServiceExt;

        let app = router(test_state());

        let root = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(root.status(), StatusCode::OK);
        let body = axum::body::to_bytes(root.into_body(), 64 * 1024)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&body).expect("/ returns JSON");
        assert_eq!(value["service"], "mesh-coordinator");
        assert!(!String::from_utf8_lossy(&body).contains('<'));

        for path in ["/worker", "/worker.html"] {
            let resp = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .uri(path)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{path} must not exist");
        }
    }

    /// A task submitted with `schedule: false` is held until the origin calls
    /// the schedule route, which is what lets the origin upload first.
    #[tokio::test]
    async fn the_schedule_route_places_a_held_task_and_404s_an_unknown_one() {
        use axum::body::Body;
        use tower::ServiceExt;

        let s = test_state();
        let held = s
            .submit_task(SubmitTaskRequest {
                schedule: Some(false),
                ..submit("held until inputs land")
            })
            .unwrap();
        assert_eq!(held.state, "PENDING");

        let app = router(s.clone());
        let resp = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri(format!("/api/v1/tasks/{}/schedule", held.task_id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["task_id"], json!(held.task_id));
        // A worker is registered in this state, so placement succeeds now.
        assert_eq!(
            value["state"],
            json!("ASSIGNED"),
            "coordinator said: {:?}",
            value["plan_reason"]
        );

        let resp = app
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/api/v1/tasks/task-missing/schedule")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    /// `/api/v1/worker/complete` is the only place a worker's result enters the
    /// coordinator, so node ownership and the fence are enforced there.
    #[tokio::test]
    async fn worker_complete_enforces_owner_and_fence() {
        let s = test_state();
        let resp = s.submit_task(submit("complete through the API")).unwrap();
        let a = s.claim_next(&s.local_node_id).expect("claim");

        let Json(refused) = worker_complete(
            State(s.clone()),
            Json(CompleteTaskRequest {
                node_id: s.local_node_id.clone(),
                task_id: resp.task_id.clone(),
                success: true,
                result: None,
                error: None,
                duration_ms: None,
                fencing_token: Some(a.fencing_token.saturating_sub(1)),
            }),
        )
        .await
        .unwrap();
        assert_eq!(refused["ok"], false);
        assert_eq!(s.get_task(&resp.task_id).unwrap().state, "RUNNING");

        let Json(accepted) = worker_complete(
            State(s.clone()),
            Json(CompleteTaskRequest {
                node_id: s.local_node_id.clone(),
                task_id: resp.task_id.clone(),
                success: true,
                result: Some(json!({"stdout": "done"})),
                error: None,
                duration_ms: Some(4),
                fencing_token: Some(a.fencing_token),
            }),
        )
        .await
        .unwrap();
        assert_eq!(accepted["ok"], true);
        assert_eq!(s.get_task(&resp.task_id).unwrap().state, "COMPLETED");
    }

    /// `/api/v1/worker/reject` hands the task back with the reason visible to
    /// the origin, and only the owning node can do it.
    #[tokio::test]
    async fn worker_reject_returns_the_task_to_the_queue() {
        let s = test_state();
        let resp = s.submit_task(submit("reject through the API")).unwrap();
        s.claim_next(&s.local_node_id).expect("claim");

        let Json(refused) = worker_reject(
            State(s.clone()),
            Json(RejectRequest {
                node_id: "node-stranger".into(),
                task_id: resp.task_id.clone(),
                reason: "not mine".into(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(refused["ok"], false);

        let Json(rejected) = worker_reject(
            State(s.clone()),
            Json(RejectRequest {
                node_id: s.local_node_id.clone(),
                task_id: resp.task_id.clone(),
                reason: "out of disk".into(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(rejected["ok"], true);

        let t = s.get_task(&resp.task_id).unwrap();
        assert_eq!(t.state, "PENDING");
        assert!(t.assigned_node_id.is_none());
        assert_eq!(
            t.plan_reason.as_deref(),
            Some("worker rejected: out of disk")
        );
    }

    /// The origin reports the restore outcome and the paths it wrote.
    #[tokio::test]
    async fn restored_stores_the_state_and_the_output_paths() {
        let s = test_state();
        let resp = s.submit_task(submit("restore me")).unwrap();

        let Json(body) = task_restored(
            State(s.clone()),
            Path(resp.task_id.clone()),
            Json(RestoredRequest {
                state: "restored".into(),
                files: vec![RestoredFile {
                    relative: "out/model.bin".into(),
                    sha256: Some(
                        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
                    ),
                    size: Some(3),
                }],
            }),
        )
        .await
        .unwrap();
        assert_eq!(body["ok"], true);

        let t = s.get_task(&resp.task_id).unwrap();
        assert_eq!(t.restore_state, "restored");
        assert_eq!(t.output_paths, vec!["out/model.bin".to_string()]);

        // An unknown state is refused rather than stored verbatim.
        let err = task_restored(
            State(s.clone()),
            Path(resp.task_id.clone()),
            Json(RestoredRequest {
                state: "maybe".into(),
                files: Vec::new(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
    }

    /// The manifest is built from the files on disk, hashing each one because
    /// the artifact store does not record digests.
    #[tokio::test]
    async fn manifest_hashes_the_files_on_disk() {
        let s = test_state();
        let resp = s.submit_task(submit("manifest me")).unwrap();
        s.artifacts
            .put(&resp.task_id, "out", "frames/frame_0001.bin", b"abc")
            .unwrap();
        // Inputs are not outputs and must not appear in the manifest.
        s.artifacts
            .put(&resp.task_id, "in", "scene.blend", b"input")
            .unwrap();

        let Json(manifest) = task_manifest(
            State(s.clone()),
            Path(resp.task_id.clone()),
            Query(TasksQuery::default()),
        )
        .await
        .unwrap();
        assert_eq!(manifest["task_id"], resp.task_id);
        assert_eq!(manifest["origin_node_id"], s.local_node_id);

        let outputs = manifest["outputs"].as_array().expect("outputs array");
        assert_eq!(outputs.len(), 1);
        assert_eq!(outputs[0]["name"], "frames/frame_0001.bin");
        assert_eq!(outputs[0]["sha256"], sha256_hex(b"abc"));
        assert_eq!(outputs[0]["size"], 3);
    }

    /// The manifest endpoint publishes these digests, so the inlined
    /// implementation is checked against the published test vectors.
    #[test]
    fn sha256_matches_the_reference_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        // Longer than one 64-byte block, so the length padding is exercised.
        let long = vec![b'a'; 1_000];
        assert_eq!(
            sha256_hex(&long),
            "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3"
        );
    }

    /// Regression test: in SINGLE mode, `admin_agent_node_id` is authorized to
    /// submit tasks (which workers can claim), while non-admin workers are
    /// rejected with HTTP 403 Forbidden. Also verifies persistence across restart.
    #[tokio::test]
    async fn single_mode_allows_admin_agent_and_rejects_non_admin_with_403() {
        use axum::body::Body;
        use tower::ServiceExt;

        let dir = std::env::temp_dir().join(format!(
            "mesh-single-admin-reg-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("mesh.db");
        let mut cfg = mesh_config::MeshConfig::default();
        cfg.node.display_name = "single-reg-coord".into();

        let admin_agent_id = "agent-admin-123".to_string();
        let worker_id: String;

        {
            let s = AppState::open(&cfg, &db_path).unwrap();
            let app = router(s.clone());

            // Create SINGLE-mode network specifying admin_node_id (stored as admin_agent_node_id)
            // and admin_name so the coordinator node does not swallow the task itself.
            let create_resp = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .method("POST")
                        .uri("/api/v1/network/create")
                        .header("content-type", "application/json")
                        .extension(axum::extract::ConnectInfo(
                            std::net::SocketAddr::from(([127, 0, 0, 1], 50_000)),
                        ))
                        .body(Body::from(
                            json!({
                                "room_name": "Phase0 Single Room",
                                "admin_name": "AdminCoord",
                                "admin_node_id": admin_agent_id,
                                "network_mode": "SINGLE"
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(create_resp.status(), StatusCode::OK);

            // Register a non-admin worker node with realistic capabilities.
            let reg_resp = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .method("POST")
                        .uri("/api/v1/worker/register")
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({
                                "display_name": "worker-peer",
                                "role": "WORKER",
                                "capabilities": {
                                    "cpu": { "logical_cores": 8, "physical_cores": 4, "available_millis": 8000 },
                                    "memory": { "total_bytes": 17179869184u64, "available_bytes": 8589934592u64 },
                                    "runtimes": ["native"]
                                }
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(reg_resp.status(), StatusCode::OK);
            let reg_body = axum::body::to_bytes(reg_resp.into_body(), 64 * 1024)
                .await
                .unwrap();
            let reg_json: Value = serde_json::from_slice(&reg_body).unwrap();
            worker_id = reg_json["node_id"].as_str().unwrap().to_string();

            // Non-admin worker submitting a task in SINGLE mode -> 403 Forbidden.
            let denied = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .method("POST")
                        .uri("/api/v1/tasks")
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({
                                "name": "worker-submit",
                                "workload_type": "native",
                                "payload": {"command": "echo no"},
                                "submitted_by": worker_id
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(denied.status(), StatusCode::FORBIDDEN);

            // Admin agent submitting a task in SINGLE mode -> 200 OK.
            let allowed = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .method("POST")
                        .uri("/api/v1/tasks")
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({
                                "name": "admin-submit",
                                "workload_type": "native",
                                "payload": {"command": "echo yes"},
                                "submitted_by": admin_agent_id
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(allowed.status(), StatusCode::OK);
            let allowed_body = axum::body::to_bytes(allowed.into_body(), 64 * 1024)
                .await
                .unwrap();
            let allowed_json: Value = serde_json::from_slice(&allowed_body).unwrap();
            let submitted_task_id = allowed_json["task_id"].as_str().unwrap().to_string();

            // Worker can claim the admin's task.
            let next_resp = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .method("POST")
                        .uri("/api/v1/worker/next")
                        .header("content-type", "application/json")
                        .body(Body::from(json!({ "node_id": worker_id }).to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(next_resp.status(), StatusCode::OK);
            let next_body = axum::body::to_bytes(next_resp.into_body(), 64 * 1024)
                .await
                .unwrap();
            let next_json: Value = serde_json::from_slice(&next_body).unwrap();
            assert_eq!(next_json["task"]["task_id"], json!(submitted_task_id));

            // Admin agent can also claim a pending task submitted by admin_agent_node_id
            // (when no other worker has been assigned, it stays PENDING and claimable).
            let held = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .method("POST")
                        .uri("/api/v1/tasks")
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({
                                "name": "admin-claimable",
                                "workload_type": "native",
                                "payload": {"command": "echo claim-me"},
                                "submitted_by": admin_agent_id
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(held.status(), StatusCode::OK);
            let held_body = axum::body::to_bytes(held.into_body(), 64 * 1024)
                .await
                .unwrap();
            let held_json: Value = serde_json::from_slice(&held_body).unwrap();
            let held_task_id = held_json["task_id"].as_str().unwrap().to_string();

            // Claim via whichever node it was scheduled to, or admin_agent_id if PENDING:
            // here we unregister worker_id? No, `submitted_task_id` was already claimed by
            // `worker_id` (so `worker_id` is busy/assigned, or if `schedule` assigned `held`
            // to `worker_id`, `admin_claim` won't see it). Instead, verify `admin_agent_id`
            // can claim a PENDING task when `admin_agent_id` is the only eligible claimant
            // by checking `assigned_node_id` or claiming as `admin_agent_id` when `worker_id`
            // is not assigned:
            let claim_node = held_json["assigned_node_id"]
                .as_str()
                .map(|_| worker_id.as_str())
                .unwrap_or(admin_agent_id.as_str());
            let admin_claim = app
                .oneshot(
                    axum::http::Request::builder()
                        .method("POST")
                        .uri("/api/v1/worker/next")
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({ "node_id": admin_agent_id }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(admin_claim.status(), StatusCode::OK);
            let admin_claim_body = axum::body::to_bytes(admin_claim.into_body(), 64 * 1024)
                .await
                .unwrap();
            let admin_claim_json: Value = serde_json::from_slice(&admin_claim_body).unwrap();
            if claim_node == admin_agent_id {
                assert_eq!(admin_claim_json["task"]["task_id"], json!(held_task_id));
            } else {
                // `held` was eagerly assigned to `worker_id` on submit; admin_agent_id
                // does not steal another worker's ASSIGNED task.
                assert!(admin_claim_json["task"].is_null());
            }
        }

        // Reopen DB: admin_agent_node_id must still be authorized across restart.
        {
            let reopened = AppState::open(&cfg, &db_path).unwrap();
            assert!(reopened.is_admin_node(&admin_agent_id));
            let app = router(reopened);

            let allowed_after_restart = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .method("POST")
                        .uri("/api/v1/tasks")
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({
                                "name": "admin-after-restart",
                                "workload_type": "native",
                                "payload": {"command": "echo still-admin"},
                                "submitted_by": admin_agent_id
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(allowed_after_restart.status(), StatusCode::OK);

            let denied_after_restart = app
                .oneshot(
                    axum::http::Request::builder()
                        .method("POST")
                        .uri("/api/v1/tasks")
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({
                                "name": "worker-after-restart",
                                "workload_type": "native",
                                "payload": {"command": "echo no"},
                                "submitted_by": worker_id
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(denied_after_restart.status(), StatusCode::FORBIDDEN);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Deleting the room is host-only. A joined worker that knows the endpoint
    /// must not be able to wipe the network, because the desktop shell hides the
    /// button but the shell is not the trust boundary.
    #[tokio::test]
    async fn reset_is_forbidden_for_a_remote_worker_and_allowed_on_loopback() {
        use axum::body::Body;
        use tower::ServiceExt;

        let s = test_state();
        let local = s.local_node_id.clone();
        let worker = "remote-worker-node";

        // Remote caller with no identity: rejected.
        let anonymous = router(s.clone())
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/api/v1/network/reset")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(anonymous.status(), StatusCode::FORBIDDEN);

        // Remote caller claiming to be some other node: rejected.
        let impostor = router(s.clone())
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri(format!("/api/v1/network/reset?node_id={worker}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(impostor.status(), StatusCode::FORBIDDEN);

        // The host naming itself is accepted even without connect info (the
        // in-process test router has none, which is how the shell reaches it
        // over its own LAN address).
        let admin = router(s)
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri(format!("/api/v1/network/reset?node_id={local}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(admin.status(), StatusCode::OK);
    }

    /// The stream routes that launch a program or read the host's disk are not
    /// something a joined device may ask for. Without this gate any device on
    /// the Wi-Fi could start an arbitrary executable on the host and enumerate
    /// its filesystem.
    #[tokio::test]
    async fn stream_routes_that_launch_or_read_disk_are_host_only() {
        use tower::ServiceExt;

        async fn status_of(
            s: Arc<AppState>,
            method: &str,
            uri: &str,
            body: &str,
        ) -> StatusCode {
            let mut builder = axum::http::Request::builder().method(method).uri(uri);
            if !body.is_empty() {
                builder = builder.header("content-type", "application/json");
            }
            router(s)
                .oneshot(
                    builder
                        .body(axum::body::Body::from(body.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap()
                .status()
        }

        let s = test_state();
        let local = s.local_node_id.clone();
        let worker = "some-joined-worker";

        // No identity at all: refused.
        assert_eq!(
            status_of(s.clone(), "POST", "/api/v1/stream/stop", "{}").await,
            StatusCode::FORBIDDEN
        );
        // Claiming to be a joined device: still refused.
        assert_eq!(
            status_of(
                s.clone(),
                "POST",
                &format!("/api/v1/stream/stop?node_id={worker}"),
                "{}"
            )
            .await,
            StatusCode::FORBIDDEN
        );
        // The host naming itself is accepted (the shell may reach its own
        // daemon over a LAN address).
        assert_eq!(
            status_of(
                s.clone(),
                "POST",
                &format!("/api/v1/stream/stop?node_id={local}"),
                "{}"
            )
            .await,
            StatusCode::OK
        );

        // The picker walks the host's disk, so it is gated the same way.
        assert_eq!(
            status_of(s.clone(), "GET", "/api/v1/stream/browse", "").await,
            StatusCode::FORBIDDEN
        );

        // Creating a room renames it, wipes the ledger and makes the caller the
        // administrator, so a joined device must not reach it either. The body
        // is valid on purpose: a malformed one is rejected by the JSON
        // extractor before the gate is reached, which would test the wrong thing.
        let room = r#"{"room_name":"Hijacked"}"#;
        assert_eq!(
            status_of(s.clone(), "POST", "/api/v1/network/create", room).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            status_of(
                s,
                "POST",
                &format!("/api/v1/network/create?node_id={worker}"),
                room
            )
            .await,
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn stream_play_and_input_require_room_membership_and_summary_works() {
        use tower::ServiceExt;

        let s = test_state();
        let local = s.local_node_id.clone();

        // Summary endpoint returns expected shape.
        let sum_resp = router(s.clone())
            .oneshot(
                axum::http::Request::builder()
                    .method("GET")
                    .uri("/api/v1/stream/summary")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(sum_resp.status(), StatusCode::OK);

        // Stranger cannot trigger play or inject input.
        let stranger_play = router(s.clone())
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/api/v1/stream/play?node_id=stranger-node")
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(r#"{"game_id":"missing"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(stranger_play.status(), StatusCode::FORBIDDEN);

        let stranger_input = router(s.clone())
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/api/v1/stream/input?node_id=stranger-node")
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(r#"{"type":"release_all"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(stranger_input.status(), StatusCode::FORBIDDEN);

        // Host member is allowed to send release_all input.
        let host_input = router(s)
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri(format!("/api/v1/stream/input?node_id={local}"))
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(r#"{"type":"release_all"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(host_input.status(), StatusCode::OK);
    }
}
