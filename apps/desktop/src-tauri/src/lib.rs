//! Tauri desktop shell for Mesh-Compute.
//!
//! This application is a **dashboard and local LLM harness front-end**. It never
//! executes work, never registers as a worker, and never submits work to the
//! mesh: offloading is decided inside `mesh-agent` on this device. The shell
//! only reads the coordinator's REST API and the agent's loopback control API.
//!
//! Two transports are used:
//!
//! * the coordinator on `http://127.0.0.1:8080` (configurable) through
//!   `/api/v1/*`, authenticated with a local session bearer token when the
//!   coordinator provides one;
//! * the device agent on `http://127.0.0.1:9797` through `/v1/*`, authenticated
//!   with the control token from `<data_dir>/identity.json`.
//!
//! The agent's control token never leaves this process except as an IPC field
//! on [`agent_identity`]; it is never placed in a URL, in the window's location,
//! or in web storage.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager, State};

const DEFAULT_COORDINATOR: &str = "http://127.0.0.1:8080";
const DEFAULT_AGENT_PORT: u16 = 9797;
const DEFAULT_CONFLICT_POLICY: &str = "refuse";
const SESSION_TOKEN_ENV: &str = "MESH_DASHBOARD_SESSION";

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

pub const DEFAULT_RESERVE_CPU_PERCENT: f32 = 25.0;
pub const DEFAULT_RESERVE_MEMORY_BYTES: u64 = 2 * 1024 * 1024 * 1024; // 2 GiB
pub const DEFAULT_RESERVE_VRAM_BYTES: u64 = 512 * 1024 * 1024; // 512 MiB
pub const DEFAULT_ACCEPT_REMOTE_WORK: bool = true;
pub const DEFAULT_ALLOW_ON_BATTERY: bool = true;
pub const DEFAULT_MAX_CONCURRENT_TASKS: u32 = 4;

fn default_true_bool() -> bool {
    true
}

fn default_max_concurrent() -> u32 {
    DEFAULT_MAX_CONCURRENT_TASKS
}

fn default_network_role() -> String {
    "STANDALONE".to_string()
}

fn default_device_hostname() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "Mesh-PC".to_string())
}

/// Operator preferences for this shell. Persisted as `settings.json` in the
/// application data directory; nothing here is inferred from the network.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub coordinator_url: String,
    pub agent_port: u16,
    /// Agent data directory. Empty means "resolve from `MESH_AGENT_DATA_DIR`,
    /// then `~/.mesh`", exactly like `mesh-agent` does.
    pub data_dir: String,
    pub conflict_policy: String,
    /// Label shown in Settings. Written by the operator, read back verbatim.
    pub notification_channel: String,
    pub reserve_cpu_percent: f32,
    pub reserve_memory_bytes: u64,
    pub reserve_vram_bytes: u64,
    #[serde(default = "default_network_role")]
    pub network_role: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default = "default_true_bool")]
    pub accept_remote_work: bool,
    #[serde(default = "default_true_bool")]
    pub allow_on_battery: bool,
    #[serde(default = "default_max_concurrent")]
    pub max_concurrent_tasks: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            coordinator_url: DEFAULT_COORDINATOR.to_string(),
            agent_port: DEFAULT_AGENT_PORT,
            data_dir: String::new(),
            conflict_policy: DEFAULT_CONFLICT_POLICY.to_string(),
            notification_channel: String::new(),
            reserve_cpu_percent: DEFAULT_RESERVE_CPU_PERCENT,
            reserve_memory_bytes: DEFAULT_RESERVE_MEMORY_BYTES,
            reserve_vram_bytes: DEFAULT_RESERVE_VRAM_BYTES,
            network_role: default_network_role(),
            display_name: default_device_hostname(),
            accept_remote_work: DEFAULT_ACCEPT_REMOTE_WORK,
            allow_on_battery: DEFAULT_ALLOW_ON_BATTERY,
            max_concurrent_tasks: DEFAULT_MAX_CONCURRENT_TASKS,
        }
    }
}

/// Settings plus the paths and token sources the UI needs to explain itself.
#[derive(Debug, Clone, Serialize)]
pub struct SettingsView {
    #[serde(flatten)]
    pub settings: Settings,
    pub resolved_data_dir: String,
    pub identity_path: String,
    pub identity_present: bool,
    pub settings_path: String,
    pub session_token_present: bool,
    pub session_token_source: String,
}

fn settings_path(dir: &Path) -> PathBuf {
    dir.join("settings.json")
}

fn load_settings(dir: &Path) -> Settings {
    std::fs::read_to_string(settings_path(dir))
        .ok()
        .and_then(|raw| serde_json::from_str::<Settings>(&raw).ok())
        .map(sanitize)
        .unwrap_or_default()
}

fn sanitize(mut settings: Settings) -> Settings {
    settings.coordinator_url = normalize_coordinator(&settings.coordinator_url);
    if settings.agent_port == 0 {
        settings.agent_port = DEFAULT_AGENT_PORT;
    }
    settings.conflict_policy = match settings.conflict_policy.trim() {
        "overwrite-if-unchanged" => "overwrite-if-unchanged".to_string(),
        "rename" => "rename".to_string(),
        _ => DEFAULT_CONFLICT_POLICY.to_string(),
    };
    settings.reserve_cpu_percent = settings.reserve_cpu_percent.clamp(0.0, 100.0);
    settings.network_role = match settings.network_role.trim().to_uppercase().as_str() {
        "ADMIN" => "ADMIN".to_string(),
        "WORKER" => "WORKER".to_string(),
        _ => "STANDALONE".to_string(),
    };
    if settings.display_name.trim().is_empty() {
        settings.display_name = default_device_hostname();
    } else {
        settings.display_name = settings.display_name.trim().to_string();
    }
    if settings.max_concurrent_tasks == 0 {
        settings.max_concurrent_tasks = 1;
    }
    settings
}

fn normalize_coordinator(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return DEFAULT_COORDINATOR.to_string();
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    }
}

fn normalize_join_host(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return DEFAULT_COORDINATOR.to_string();
    }
    let with_scheme = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    if let Some(after_scheme) = with_scheme
        .strip_prefix("http://")
        .or_else(|| with_scheme.strip_prefix("https://"))
    {
        let authority = after_scheme.split('/').next().unwrap_or(after_scheme);
        if !authority.contains(':') && !authority.is_empty() && !with_scheme.starts_with("https://") {
            return format!("{with_scheme}:8080");
        }
    }
    with_scheme
}

fn is_loopback_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("127.0.0.1") || lower.contains("localhost") || lower.contains("::1")
}

fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn expand_home(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return PathBuf::new();
    }
    if trimmed == "~" {
        return home_dir();
    }
    if let Some(rest) = trimmed.strip_prefix("~/").or_else(|| trimmed.strip_prefix("~\\")) {
        return home_dir().join(rest);
    }
    PathBuf::from(trimmed)
}

/// Same precedence as `mesh-agent`: environment, then the operator setting,
/// then `~/.mesh`.
fn resolve_data_dir(settings: &Settings) -> PathBuf {
    if let Ok(value) = std::env::var("MESH_AGENT_DATA_DIR") {
        let path = expand_home(&value);
        if !path.as_os_str().is_empty() {
            return path;
        }
    }
    let configured = expand_home(&settings.data_dir);
    if !configured.as_os_str().is_empty() {
        return configured;
    }
    home_dir().join(".mesh")
}

// ---------------------------------------------------------------------------
// Token sources
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct AgentIdentity {
    pub data_dir: String,
    pub identity_path: String,
    pub node_id: Option<String>,
    /// Loopback control token. Returned over IPC only; never logged or stored.
    pub token: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct IdentityFile {
    node_id: String,
    control_token: String,
}

fn read_identity(data_dir: &Path) -> AgentIdentity {
    let path = data_dir.join("identity.json");
    match std::fs::read_to_string(&path) {
        Ok(raw) => match serde_json::from_str::<IdentityFile>(&raw) {
            Ok(identity) => AgentIdentity {
                data_dir: data_dir.display().to_string(),
                identity_path: path.display().to_string(),
                node_id: Some(identity.node_id),
                token: Some(identity.control_token),
                error: None,
            },
            Err(_) => AgentIdentity {
                data_dir: data_dir.display().to_string(),
                identity_path: path.display().to_string(),
                node_id: None,
                token: None,
                error: Some(format!(
                    "{} exists but is not a mesh-agent identity file",
                    path.display()
                )),
            },
        },
        Err(_) => AgentIdentity {
            data_dir: data_dir.display().to_string(),
            identity_path: path.display().to_string(),
            node_id: None,
            token: None,
            error: Some(format!(
                "no identity at {} - mesh-agent creates it on first start",
                path.display()
            )),
        },
    }
}

/// `(token, human-readable source)`. The coordinator workstream owns how the
/// token is delivered; this shell accepts an environment variable or a single
/// line file in its own data directory and never invents one.
fn session_token(dir: &Path) -> (Option<String>, String) {
    if let Ok(value) = std::env::var(SESSION_TOKEN_ENV) {
        let token = value.trim().to_string();
        if !token.is_empty() {
            return (Some(token), format!("environment ({SESSION_TOKEN_ENV})"));
        }
    }
    let path = dir.join("session.token");
    if let Ok(raw) = std::fs::read_to_string(&path) {
        let token = raw.lines().next().unwrap_or_default().trim().to_string();
        if !token.is_empty() {
            return (Some(token), format!("file {}", path.display()));
        }
    }
    (None, "none".to_string())
}

// ---------------------------------------------------------------------------
// Runtime state and HTTP
// ---------------------------------------------------------------------------

pub struct DesktopState {
    dir: PathBuf,
    client: reqwest::Client,
}

impl DesktopState {
    fn new(dir: PathBuf) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self { dir, client }
    }

    fn settings(&self) -> Settings {
        load_settings(&self.dir)
    }

    fn view(&self) -> SettingsView {
        let settings = self.settings();
        let data_dir = resolve_data_dir(&settings);
        let identity = read_identity(&data_dir);
        let (token, source) = session_token(&self.dir);
        SettingsView {
            resolved_data_dir: data_dir.display().to_string(),
            identity_path: identity.identity_path,
            identity_present: identity.token.is_some(),
            settings_path: settings_path(&self.dir).display().to_string(),
            session_token_present: token.is_some(),
            session_token_source: source,
            settings,
        }
    }
}

/// Uniform result for every remote call so the UI can tell a missing service, a
/// rejected request and an expired session apart without guessing.
#[derive(Debug, Clone, Serialize)]
pub struct Reply {
    pub ok: bool,
    pub status: u16,
    pub body: Value,
    pub error: Option<String>,
    pub unauthorized: bool,
}

impl Reply {
    fn failure(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            status: 0,
            body: Value::Null,
            error: Some(error.into()),
            unauthorized: false,
        }
    }
}

async fn send(
    client: &reqwest::Client,
    method: reqwest::Method,
    url: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> Reply {
    let mut request = client.request(method, url).header("Accept", "application/json");
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = match request.send().await {
        Ok(response) => response,
        Err(error) => {
            return Reply::failure(format!("cannot reach {url}: {error}"));
        }
    };
    let status = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    let parsed = if text.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str::<Value>(&text).unwrap_or(Value::Null)
    };
    if (200..300).contains(&status) {
        Reply {
            ok: true,
            status,
            body: parsed,
            error: None,
            unauthorized: false,
        }
    } else {
        let message = parsed
            .get("error")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.chars().take(400).collect())
                }
            })
            .unwrap_or_else(|| format!("the service returned HTTP {status}"));
        Reply {
            ok: false,
            status,
            body: Value::Null,
            error: Some(message),
            unauthorized: status == 401,
        }
    }
}

// ---------------------------------------------------------------------------
// Settings commands
// ---------------------------------------------------------------------------

#[tauri::command]
fn settings_load(state: State<'_, DesktopState>) -> SettingsView {
    state.view()
}

fn save_settings_to_disk(dir: &Path, clean: &Settings) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let raw = serde_json::to_string_pretty(clean).map_err(|e| e.to_string())?;
    std::fs::write(settings_path(dir), raw)
        .map_err(|e| format!("cannot write {}: {e}", settings_path(dir).display()))?;
    Ok(())
}

fn write_agent_json_settings(data_dir: &Path, settings: &Settings, override_name: Option<&str>) {
    let _ = std::fs::create_dir_all(data_dir);
    let path = data_dir.join("agent.json");
    let mut obj = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Map<String, Value>>(&s).ok())
        .unwrap_or_default();

    obj.insert("coordinator_url".into(), Value::String(settings.coordinator_url.clone()));
    let name = override_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| settings.display_name.clone());
    obj.insert("display_name".into(), Value::String(name));
    obj.insert("control_port".into(), json!(settings.agent_port));
    obj.insert("accept_remote_work".into(), json!(settings.accept_remote_work));
    obj.insert("run_worker_loop".into(), json!(true));

    let mut policy = obj
        .get("policy")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    policy.insert("reserve_cpu_percent".into(), json!(settings.reserve_cpu_percent));
    policy.insert("reserve_memory_bytes".into(), json!(settings.reserve_memory_bytes));
    policy.insert("reserve_vram_bytes".into(), json!(settings.reserve_vram_bytes));
    policy.insert("allow_on_battery".into(), json!(settings.allow_on_battery));
    policy.insert("max_concurrent_tasks".into(), json!(settings.max_concurrent_tasks));
    obj.insert("policy".into(), Value::Object(policy));

    let mut donation = obj
        .get("donation")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    donation.insert("enabled".into(), json!(settings.accept_remote_work));
    donation.insert("allow_on_battery".into(), json!(settings.allow_on_battery));
    donation.insert("max_concurrent_tasks".into(), json!(settings.max_concurrent_tasks));
    obj.insert("donation".into(), Value::Object(donation));

    if let Ok(raw) = serde_json::to_string_pretty(&Value::Object(obj)) {
        let _ = std::fs::write(&path, raw);
    }
}

/// Stop this laptop's agent, so that it takes and moves no more work. Programs
/// running here for another laptop end with it. The agent's own tree is left
/// alone: a program of this laptop's that is paused for a move carries on when
/// the agent goes, but only if the helper holding it survives.
fn stop_local_agent() {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        for args in [
            &["/F", "/IM", "mesh-guest.exe", "/T"][..],
            &["/F", "/IM", "mesh-agent.exe"][..],
        ] {
            let _ = std::process::Command::new("taskkill.exe")
                .args(args)
                .creation_flags(CREATE_NO_WINDOW)
                .output();
        }
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("pkill").args(["-f", "mesh-agent"]).output();
    }
}

async fn restart_local_agent(settings: &Settings) {
    let data_dir = resolve_data_dir(settings);
    write_agent_json_settings(&data_dir, settings, None);

    let exe_dir = match std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) {
        Some(p) => p,
        None => return,
    };
    let agent_bin = exe_dir.join(if cfg!(windows) { "mesh-agent.exe" } else { "mesh-agent" });
    if !agent_bin.exists() {
        return;
    }

    stop_local_agent();

    tokio::time::sleep(Duration::from_millis(350)).await;

    let mut cmd = std::process::Command::new(&agent_bin);
    cmd.args([
        "--coordinator",
        &settings.coordinator_url,
        "--name",
        &settings.display_name,
        "--control-port",
        &settings.agent_port.to_string(),
    ]);
    if !settings.accept_remote_work {
        cmd.arg("--no-donation");
    }
    if settings.allow_on_battery {
        cmd.arg("--allow-on-battery");
    }
    cmd.current_dir(&exe_dir);
    attach_service_log(&mut cmd, &data_dir.join("agent.log"));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = cmd.spawn();

    // Wait briefly for loopback control port to answer health check
    let health_url = format!("http://127.0.0.1:{}/v1/health", settings.agent_port);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(400))
        .build()
        .unwrap_or_default();
    for _ in 0..16 {
        if let Ok(r) = client.get(&health_url).send().await {
            if r.status().is_success() {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

#[tauri::command]
async fn settings_save(state: State<'_, DesktopState>, settings: Settings) -> Result<SettingsView, String> {
    let prev = state.settings();
    let clean = sanitize(settings);
    save_settings_to_disk(&state.dir, &clean)?;

    let needs_restart = prev.coordinator_url != clean.coordinator_url
        || prev.accept_remote_work != clean.accept_remote_work
        || prev.allow_on_battery != clean.allow_on_battery
        || prev.max_concurrent_tasks != clean.max_concurrent_tasks
        || prev.display_name != clean.display_name
        || prev.agent_port != clean.agent_port;

    if needs_restart {
        restart_local_agent(&clean).await;
    } else {
        // Synchronize policy with running agent if reachable
        let agent_url = format!("{}/v1/policy", agent_base(&clean));
        let token = agent_token(&state);
        let policy_payload = json!({
            "reserve_cpu_percent": clean.reserve_cpu_percent,
            "reserve_memory_bytes": clean.reserve_memory_bytes,
            "reserve_vram_bytes": clean.reserve_vram_bytes,
            "accept_remote_work": clean.accept_remote_work,
            "allow_on_battery": clean.allow_on_battery,
            "max_concurrent_tasks": clean.max_concurrent_tasks,
        });
        let _ = send(
            &state.client,
            reqwest::Method::PUT,
            &agent_url,
            token.as_deref(),
            Some(policy_payload),
        )
        .await;
    }

    Ok(state.view())
}

// ---------------------------------------------------------------------------
// Agent identity
// ---------------------------------------------------------------------------

#[tauri::command]
fn agent_identity(state: State<'_, DesktopState>) -> AgentIdentity {
    read_identity(&resolve_data_dir(&state.settings()))
}

// ---------------------------------------------------------------------------
// Agent loopback control API
// ---------------------------------------------------------------------------

fn agent_base(settings: &Settings) -> String {
    format!("http://127.0.0.1:{}", settings.agent_port)
}

fn agent_token(state: &DesktopState) -> Option<String> {
    read_identity(&resolve_data_dir(&state.settings())).token
}

async fn agent_call(state: &DesktopState, path: &str, body: Option<Value>) -> Reply {
    let settings = state.settings();
    let token = agent_token(state);
    let method = if body.is_some() {
        reqwest::Method::POST
    } else {
        reqwest::Method::GET
    };
    send(
        &state.client,
        method,
        &format!("{}{}", agent_base(&settings), path),
        token.as_deref(),
        body,
    )
    .await
}

#[tauri::command]
async fn agent_status(state: State<'_, DesktopState>) -> Result<Reply, String> {
    Ok(agent_call(&state, "/v1/status", None).await)
}

#[tauri::command]
async fn agent_tasks(state: State<'_, DesktopState>) -> Result<Reply, String> {
    Ok(agent_call(&state, "/v1/tasks", None).await)
}

#[tauri::command]
async fn agent_cancel(state: State<'_, DesktopState>, task_id: String) -> Result<Reply, String> {
    Ok(agent_call(&state, &format!("/v1/tasks/{task_id}/cancel"), Some(json!({}))).await)
}

#[tauri::command]
async fn agent_remote(state: State<'_, DesktopState>, request: Option<Value>) -> Result<Reply, String> {
    Ok(agent_call(&state, "/v1/remote", request).await)
}

/// `action` is `stop`, or `window` to show the program's window again.
#[tauri::command]
async fn agent_remote_do(state: State<'_, DesktopState>, id: String, action: String) -> Result<Reply, String> {
    let safe: String = id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    let action = if action == "window" { "window" } else { "stop" };
    Ok(agent_call(&state, &format!("/v1/remote/{safe}/{action}"), Some(json!({}))).await)
}

#[tauri::command]
async fn agent_llama_split(state: State<'_, DesktopState>, on: Option<bool>) -> Result<Reply, String> {
    Ok(agent_call(&state, "/v1/llama-split", on.map(|on| json!({ "on": on }))).await)
}

/// What may be moved: read it, or set both switches.
#[tauri::command]
async fn agent_moving(state: State<'_, DesktopState>, wish: Option<Value>) -> Result<Reply, String> {
    Ok(agent_call(&state, "/v1/moving", wish).await)
}

#[tauri::command]
async fn agent_dry_run(state: State<'_, DesktopState>, on: Option<bool>) -> Result<Reply, String> {
    Ok(agent_call(&state, "/v1/dry-run", on.map(|on| json!({ "on": on }))).await)
}

/// Read or change which devices the host has blocked.
#[tauri::command]
async fn blocked_devices(
    state: State<'_, DesktopState>,
    node_id: Option<String>,
    blocked: Option<bool>,
) -> Result<Reply, String> {
    let body = node_id.map(|id| json!({ "node_id": id, "blocked": blocked.unwrap_or(true) }));
    Ok(coordinator_call(&state, "/api/v1/blocked", body, true).await)
}

const LAUNCH_PROGRAMS: &[&str] = &["python.exe", "node.exe", "ffmpeg.exe", "blender.exe"];

/// Programs currently decided before they start.
#[tauri::command]
async fn launch_managed() -> Vec<String> {
    LAUNCH_PROGRAMS
        .iter()
        .filter(|exe| {
            let key = format!(
                r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\{exe}"
            );
            hidden_command("reg")
                .args(["query", &key, "/v", "MeshManaged"])
                .output()
                .is_ok_and(|o| o.status.success())
        })
        .map(|exe| exe.to_string())
        .collect()
}

/// Changing this writes to the registry, so Windows asks for approval.
#[tauri::command]
async fn set_launch_managed(exe: String, on: bool) -> Result<(), String> {
    if !LAUNCH_PROGRAMS.contains(&exe.as_str()) {
        return Err("not a program Mesh can manage".into());
    }
    let shim = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name("mesh-launch.exe");
    let action = if on { "add" } else { "remove" };
    let script = format!(
        "$p = Start-Process -FilePath '{}' -ArgumentList '--ifeo','{action}','{exe}' -Verb RunAs -WindowStyle Hidden -Wait -PassThru; exit $p.ExitCode",
        shim.display().to_string().replace('\'', "''")
    );
    let status = hidden_command("powershell")
        .args(["-NoProfile", "-Command", &script])
        .status()
        .map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err("not changed (administrator approval is needed)".into())
    }
}

fn hidden_command(program: &str) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
}

#[tauri::command]
async fn agent_apps(state: State<'_, DesktopState>) -> Result<Reply, String> {
    Ok(agent_call(&state, "/v1/apps", None).await)
}

#[tauri::command]
async fn agent_app_rule(
    state: State<'_, DesktopState>,
    name: String,
    rule: String,
) -> Result<Reply, String> {
    let body = json!({ "name": name, "rule": rule });
    Ok(agent_call(&state, "/v1/apps", Some(body)).await)
}

#[tauri::command]
async fn agent_policy(state: State<'_, DesktopState>) -> Result<Reply, String> {
    Ok(agent_call(&state, "/v1/policy", None).await)
}

#[tauri::command]
async fn agent_policy_set(state: State<'_, DesktopState>, policy: Value) -> Result<Reply, String> {
    let settings = state.settings();
    let token = agent_token(&state);
    let url = format!("{}/v1/policy", agent_base(&settings));
    Ok(send(
        &state.client,
        reqwest::Method::PUT,
        &url,
        token.as_deref(),
        Some(policy),
    )
    .await)
}

fn safety_reason_body(reason: Option<String>) -> Value {
    match reason.map(|r| r.trim().to_string()).filter(|r| !r.is_empty()) {
        Some(r) => json!({ "reason": r }),
        None => json!({}),
    }
}

fn decisions_path(limit: Option<usize>) -> String {
    match limit {
        Some(n) if n > 0 => format!("/v1/decisions?limit={n}"),
        _ => "/v1/decisions".to_string(),
    }
}

#[tauri::command]
async fn agent_decide(state: State<'_, DesktopState>, request: Value) -> Result<Reply, String> {
    let body = if request.is_object() {
        request
    } else {
        json!({})
    };
    Ok(agent_call(&state, "/v1/decide", Some(body)).await)
}

#[tauri::command]
async fn agent_decisions(
    state: State<'_, DesktopState>,
    limit: Option<usize>,
) -> Result<Reply, String> {
    let path = decisions_path(limit);
    Ok(agent_call(&state, &path, None).await)
}

#[tauri::command]
async fn agent_coverage(state: State<'_, DesktopState>) -> Result<Reply, String> {
    Ok(agent_call(&state, "/v1/coverage", None).await)
}

#[tauri::command]
async fn agent_pause(
    state: State<'_, DesktopState>,
    reason: Option<String>,
) -> Result<Reply, String> {
    Ok(agent_call(&state, "/v1/pause", Some(safety_reason_body(reason))).await)
}

#[tauri::command]
async fn agent_resume(
    state: State<'_, DesktopState>,
    reason: Option<String>,
) -> Result<Reply, String> {
    Ok(agent_call(&state, "/v1/resume", Some(safety_reason_body(reason))).await)
}

#[tauri::command]
async fn agent_panic(
    state: State<'_, DesktopState>,
    reason: Option<String>,
) -> Result<Reply, String> {
    Ok(agent_call(&state, "/v1/panic", Some(safety_reason_body(reason))).await)
}

#[tauri::command]
async fn coordinator_ha_status(state: State<'_, DesktopState>) -> Result<Reply, String> {
    let reply = coordinator_call(&state, "/api/v1/ha/status", None, true).await;
    if !reply.ok && (reply.status == 404 || reply.status == 405 || reply.status == 501) {
        return Ok(Reply {
            ok: true,
            status: 200,
            body: json!({
                "available": false,
                "mode": "single_coordinator",
                "reason": format!("coordinator returned HTTP {} for /api/v1/ha/status", reply.status),
            }),
            error: None,
            unauthorized: false,
        });
    }
    Ok(reply)
}

/// One line of an agent run, delivered on the `agent-run://<id>` event.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum RunEvent {
    Line { line: String },
    Done { status: u16 },
    Error { error: String },
}

/// Start a run on the local agent and stream its NDJSON response to the window.
///
/// The agent decides itself whether to execute locally or offload the work;
/// this command only forwards the request and reports every line it reads.
#[tauri::command]
async fn agent_run(
    app: tauri::AppHandle,
    state: State<'_, DesktopState>,
    id: String,
    mut body: Value,
) -> Result<(), String> {
    let settings = state.settings();
    let token = agent_token(&state);
    let url = format!("{}/v1/run", agent_base(&settings));
    let event = format!("agent-run://{id}");
    let port = settings.agent_port;

    if let Some(obj) = body.as_object_mut() {
        let missing_cwd = obj
            .get("cwd")
            .and_then(Value::as_str)
            .map(|s| s.trim().is_empty())
            .unwrap_or(true);
        if missing_cwd {
            let clean_dir = std::env::temp_dir().join("mesh-ui-runs").join(&id);
            let _ = std::fs::create_dir_all(&clean_dir);
            obj.insert("cwd".into(), Value::String(clean_dir.to_string_lossy().to_string()));
        }
    }

    tokio::spawn(async move {
        let client = match reqwest::Client::builder()
            .timeout(Duration::from_secs(3600))
            .build()
        {
            Ok(client) => client,
            Err(error) => {
                let _ = app.emit(
                    &event,
                    RunEvent::Error {
                        error: format!("cannot build the HTTP client: {error}"),
                    },
                );
                return;
            }
        };

        let mut request = client
            .post(&url)
            .header("Accept", "application/x-ndjson")
            .json(&body);
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }

        let mut response = match request.send().await {
            Ok(response) => response,
            Err(error) => {
                let _ = app.emit(
                    &event,
                    RunEvent::Error {
                        error: format!("mesh-agent is not reachable on 127.0.0.1:{port}: {error}"),
                    },
                );
                return;
            }
        };

        let status = response.status().as_u16();
        if !response.status().is_success() {
            let text = response.text().await.unwrap_or_default();
            let message = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|value| {
                    value
                        .get("error")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| {
                    if text.trim().is_empty() {
                        format!("the agent returned HTTP {status}")
                    } else {
                        text.chars().take(400).collect()
                    }
                });
            let _ = app.emit(&event, RunEvent::Error { error: message });
            return;
        }

        let mut buffer: Vec<u8> = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    buffer.extend_from_slice(&chunk);
                    while let Some(position) = buffer.iter().position(|byte| *byte == b'\n') {
                        let raw: Vec<u8> = buffer.drain(..=position).collect();
                        let line = String::from_utf8_lossy(&raw)
                            .trim_end_matches(['\r', '\n'])
                            .to_string();
                        if !line.is_empty() {
                            let _ = app.emit(&event, RunEvent::Line { line });
                        }
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    let _ = app.emit(
                        &event,
                        RunEvent::Error {
                            error: format!("the agent stream failed: {error}"),
                        },
                    );
                    return;
                }
            }
        }
        if !buffer.is_empty() {
            let line = String::from_utf8_lossy(&buffer).trim_end().to_string();
            if !line.is_empty() {
                let _ = app.emit(&event, RunEvent::Line { line });
            }
        }
        let _ = app.emit(&event, RunEvent::Done { status });
    });

    Ok(())
}

// ---------------------------------------------------------------------------
// Coordinator REST API
// ---------------------------------------------------------------------------

/// Bearer token for coordinator calls, if the coordinator supplied one.
fn coordinator_token(state: &DesktopState) -> Option<String> {
    session_token(&state.dir).0
}

async fn coordinator_call(
    state: &DesktopState,
    path: &str,
    body: Option<Value>,
    authorized: bool,
) -> Reply {
    let base = state.settings().coordinator_url;
    let token = if authorized {
        coordinator_token(state)
    } else {
        None
    };
    let method = if body.is_some() {
        reqwest::Method::POST
    } else {
        reqwest::Method::GET
    };
    send(
        &state.client,
        method,
        &format!("{base}{path}"),
        token.as_deref(),
        body,
    )
    .await
}

#[tauri::command]
async fn local_session(state: State<'_, DesktopState>) -> Result<Value, String> {
    let (token, source) = session_token(&state.dir);
    Ok(json!({
        "token": token,
        "source": source,
        "coordinator_url": state.settings().coordinator_url,
    }))
}

#[tauri::command]
async fn coordinator_health(state: State<'_, DesktopState>) -> Result<Reply, String> {
    Ok(coordinator_call(&state, "/health", None, false).await)
}

#[tauri::command]
async fn coordinator_cluster(
    state: State<'_, DesktopState>,
    node_id: Option<String>,
) -> Result<Reply, String> {
    // A joined device asks for its own view so the task count matches the list
    // it is allowed to see.
    let path = match node_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => {
            let safe: String = id
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            format!("/api/v1/cluster?node_id={safe}")
        }
        None => "/api/v1/cluster".to_string(),
    };
    Ok(coordinator_call(&state, &path, None, true).await)
}

#[tauri::command]
async fn coordinator_pairing(state: State<'_, DesktopState>) -> Result<Reply, String> {
    Ok(coordinator_call(&state, "/api/v1/pairing", Some(json!({})), true).await)
}

#[derive(Debug, Clone, Serialize)]
pub struct DiscoveredRoom {
    pub cluster_id: String,
    pub room_name: String,
    pub endpoint: String,
    pub network_mode: String,
    pub status: String,
    pub node_count: usize,
    pub online_nodes: usize,
    pub is_local: bool,
}

async fn probe_coordinator_endpoint(client: &reqwest::Client, ip: &str, port: u16, is_local: bool) -> Option<DiscoveredRoom> {
    let endpoint = format!("http://{ip}:{port}");
    probe_coordinator_url(client, &endpoint, is_local).await
}

/// Probe an endpoint exactly as announced, keeping its real port.
///
/// Discovery replies carry the coordinator's actual `control_endpoint`; the old
/// code discarded it and re-probed port 8080, so a host that had fallen back to
/// another port was announced but never discovered.
async fn probe_coordinator_url(client: &reqwest::Client, endpoint: &str, is_local: bool) -> Option<DiscoveredRoom> {
    let endpoint = endpoint.trim().trim_end_matches('/').to_string();
    let rest = endpoint
        .strip_prefix("http://")
        .or_else(|| endpoint.strip_prefix("https://"))?;
    let authority = rest.split('/').next().unwrap_or(rest);
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse::<u16>().ok()?),
        None => (authority.to_string(), if endpoint.starts_with("https://") { 443 } else { 80 }),
    };
    let addr: SocketAddr = format!("{host}:{port}").parse().ok()?;
    match tokio::time::timeout(Duration::from_millis(260), tokio::net::TcpStream::connect(addr)).await {
        Ok(Ok(_stream)) => {}
        _ => return None,
    }
    let cluster_resp = client.get(format!("{endpoint}/api/v1/cluster")).send().await.ok()?;
    if !cluster_resp.status().is_success() {
        return None;
    }
    let cluster: Value = cluster_resp.json().await.ok()?;
    let cluster_id = cluster.get("cluster_id")?.as_str()?.to_string();
    let room_name = cluster
        .get("room_name")
        .and_then(Value::as_str)
        .unwrap_or("Mesh Room")
        .to_string();
    let network_mode = cluster
        .get("network_mode")
        .and_then(Value::as_str)
        .unwrap_or("MULTIPLE")
        .to_string();
    let status = cluster
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("running")
        .to_string();
    let node_count = cluster.get("node_count").and_then(Value::as_u64).unwrap_or(0) as usize;
    let online_nodes = cluster.get("online_nodes").and_then(Value::as_u64).unwrap_or(0) as usize;

    Some(DiscoveredRoom {
        cluster_id,
        room_name,
        endpoint,
        network_mode,
        status,
        node_count,
        online_nodes,
        is_local,
    })
}

/// A discovery reply: the endpoint the host advertised, plus the address the
/// reply actually arrived from. The advertised endpoint is what the host
/// believes it is; the source address is what the network proved it is.
#[derive(Debug, Clone)]
struct Announcement {
    endpoint: String,
    source: String,
}

fn udp_listen_coordinators(duration: Duration) -> Vec<Announcement> {
    use socket2::{Domain, Protocol, Socket, Type};
    let mut endpoints = Vec::new();
    let sock = match Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)) {
        Ok(s) => s,
        Err(_) => return endpoints,
    };
    let _ = sock.set_reuse_address(true);
    let _ = sock.set_broadcast(true);
    let bind_50000: SocketAddr = "0.0.0.0:50000".parse().unwrap();
    if sock.bind(&bind_50000.into()).is_err() {
        let ephem: SocketAddr = "0.0.0.0:0".parse().unwrap();
        if sock.bind(&ephem.into()).is_err() {
            return endpoints;
        }
    }
    let _ = sock.set_nonblocking(true);
    let udp: std::net::UdpSocket = sock.into();

    // Actively trigger `MESH_DISCOVER` so online hosts reply immediately without waiting for the periodic tick.
    let probe = b"MESH_DISCOVER";
    let _ = udp.send_to(probe, SocketAddr::from(([255, 255, 255, 255], 50000)));
    for cidr in collect_lan_cidrs() {
        if let Some((ip_s, plen_s)) = cidr.split_once('/') {
            if let (Ok(v4), Ok(plen)) = (ip_s.parse::<std::net::Ipv4Addr>(), plen_s.parse::<u32>()) {
                let mask = !0u32 << (32 - plen.clamp(16, 30));
                let bcast = std::net::Ipv4Addr::from(u32::from(v4) | !mask);
                let _ = udp.send_to(probe, SocketAddr::new(std::net::IpAddr::V4(bcast), 50000));
            }
        }
    }

    let deadline = std::time::Instant::now() + duration;
    let mut buf = [0u8; 4096];
    while std::time::Instant::now() < deadline {
        match udp.recv_from(&mut buf) {
            Ok((n, src)) => {
                let source = format!("http://{}:8080", src.ip());
                if let Ok(v) = serde_json::from_slice::<Value>(&buf[..n]) {
                    if let Some(ep) = v.get("control_endpoint").and_then(Value::as_str) {
                        let s = ep.trim().trim_end_matches('/').to_string();
                        if !s.is_empty() && !endpoints.iter().any(|a| a.endpoint == s) {
                            endpoints.push(Announcement {
                                endpoint: s,
                                source: source.clone(),
                            });
                        }
                    } else if !endpoints.iter().any(|a| a.endpoint == source) {
                        endpoints.push(Announcement {
                            endpoint: source.clone(),
                            source,
                        });
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => break,
        }
    }
    endpoints
}

fn collect_lan_candidate_ips() -> Vec<String> {
    let mut ips: Vec<String> = Vec::new();
    let mut push_ip = |ip: String| {
        if ip != "127.0.0.1" && !ip.starts_with("169.254.") && !ips.contains(&ip) {
            ips.push(ip);
        }
    };

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // 1. Active ARP neighbors (instant cross-subnet peers on /20 / /16 Wi-Fi)
        if let Ok(output) = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "(Get-NetNeighbor -AddressFamily IPv4 | Where-Object { $_.State -in @('Reachable','Stale','Delay','Probe') -and $_.IPAddress -notlike '127.*' -and $_.IPAddress -notlike '224.*' -and $_.IPAddress -notlike '239.*' -and $_.IPAddress -ne '255.255.255.255' }).IPAddress",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            if output.status.success() {
                for line in String::from_utf8_lossy(&output.stdout).lines() {
                    let t = line.trim();
                    if t.parse::<std::net::Ipv4Addr>().is_ok() {
                        push_ip(t.to_string());
                    }
                }
            }
        }

        // 2. Real subnet sweep using actual PrefixLength (supports /20, /22, /24)
        if let Ok(output) = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "Get-NetIPAddress -AddressFamily IPv4 | Where-Object { $_.IPAddress -notlike '127.*' -and $_.IPAddress -notlike '169.254.*' } | ForEach-Object { \"$($_.IPAddress)/$($_.PrefixLength)\" }",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            if output.status.success() {
                for line in String::from_utf8_lossy(&output.stdout).lines() {
                    if let Some((ip_s, plen_s)) = line.trim().split_once('/') {
                        if let (Ok(v4), Ok(plen)) = (ip_s.parse::<std::net::Ipv4Addr>(), plen_s.parse::<u32>()) {
                            let capped = plen.clamp(20, 30); // Cap at /20 (4096 hosts max) for < 2.5s scan
                            let mask = !0u32 << (32 - capped);
                            let base = u32::from(v4) & mask;
                            let bcast = u32::from(v4) | !mask;
                            for addr_u32 in (base + 1)..bcast {
                                push_ip(std::net::Ipv4Addr::from(addr_u32).to_string());
                            }
                        }
                    }
                }
            }
        }
    }

    for ip in host_ips() {
        if ip == "127.0.0.1" {
            continue;
        }
        if let Ok(v4) = ip.parse::<std::net::Ipv4Addr>() {
            let octets = v4.octets();
            for last in 1..=254u8 {
                push_ip(format!("{}.{}.{}.{}", octets[0], octets[1], octets[2], last));
            }
        }
    }

    for extra in ["192.168.137.1", "192.168.43.1", "192.168.42.129"] {
        push_ip(extra.to_string());
    }
    ips
}

fn collect_lan_cidrs() -> Vec<String> {
    let mut cidrs = Vec::new();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if let Ok(output) = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "Get-NetIPAddress -AddressFamily IPv4 | Where-Object { $_.IPAddress -notlike '127.*' -and $_.IPAddress -notlike '169.254.*' } | ForEach-Object { \"$($_.IPAddress)/$($_.PrefixLength)\" }",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            if output.status.success() {
                for line in String::from_utf8_lossy(&output.stdout).lines() {
                    if let Some((ip_s, plen_s)) = line.trim().split_once('/') {
                        if let (Ok(v4), Ok(plen)) =
                            (ip_s.parse::<std::net::Ipv4Addr>(), plen_s.parse::<u32>())
                        {
                            let capped = plen.clamp(20, 30);
                            let mask = !0u32 << (32 - capped);
                            let net = std::net::Ipv4Addr::from(u32::from(v4) & mask);
                            let cidr = format!("{net}/{capped}");
                            if !cidrs.contains(&cidr) {
                                cidrs.push(cidr);
                            }
                        }
                    }
                }
            }
        }
    }
    if cidrs.is_empty() {
        for ip in host_ips() {
            if ip == "127.0.0.1" {
                continue;
            }
            if let Ok(v4) = ip.parse::<std::net::Ipv4Addr>() {
                let o = v4.octets();
                let cidr = format!("{}.{}.{}.0/24", o[0], o[1], o[2]);
                if !cidrs.contains(&cidr) {
                    cidrs.push(cidr);
                }
            }
        }
    }
    cidrs
}

async fn scan_lan_rooms(exclude_local: bool) -> Vec<DiscoveredRoom> {
    let my_ips = host_ips();

    let (udp_endpoints, nmap_ips, candidate_ips) = tokio::join!(
        tokio::task::spawn_blocking(|| udp_listen_coordinators(Duration::from_millis(1200))),
        tokio::task::spawn_blocking(|| {
            let cidrs = collect_lan_cidrs();
            mesh_discovery::nmap_scan_open_hosts(&cidrs, &[8080, 50051])
        }),
        tokio::task::spawn_blocking(collect_lan_candidate_ips),
    );
    let udp_endpoints = udp_endpoints.unwrap_or_default();
    let nmap_ips = nmap_ips.unwrap_or_default();
    let candidate_ips = candidate_ips.unwrap_or_default();

    let client = Arc::new(
        reqwest::Client::builder()
            .timeout(Duration::from_millis(750))
            .build()
            .unwrap_or_default(),
    );

    let mut rooms: Vec<DiscoveredRoom> = Vec::new();
    let mut seen_endpoints = std::collections::HashSet::new();

    // 1. Probe UDP discovery endpoints + Nmap open-port hosts first (highest signal).
    //    A UDP announcement carries the coordinator's exact endpoint, so probe it
    //    as announced. Falling back to port 8080 here hid every host that had to
    //    run on another port.
    let mut priority_ips: Vec<String> = Vec::new();
    let mut priority_endpoints: Vec<String> = Vec::new();
    for announcement in udp_endpoints {
        // The source address first: it is proven reachable by the packet that
        // just arrived, so it cannot be a stale address on a dead adapter.
        for ep in [&announcement.source, &announcement.endpoint] {
            let host_part = ep
                .strip_prefix("http://")
                .or_else(|| ep.strip_prefix("https://"))
                .unwrap_or(ep);
            let ip = host_part
                .split('/')
                .next()
                .unwrap_or("")
                .split(':')
                .next()
                .unwrap_or("")
                .to_string();
            if ip.is_empty() {
                continue;
            }
            if !priority_ips.contains(&ip) {
                priority_ips.push(ip);
            }
            if !priority_endpoints.contains(ep) {
                priority_endpoints.push(ep.clone());
            }
        }
    }
    for ep in &priority_endpoints {
        let host_part = ep
            .strip_prefix("http://")
            .or_else(|| ep.strip_prefix("https://"))
            .unwrap_or(ep);
        let ip = host_part.split('/').next().unwrap_or("").split(':').next().unwrap_or("");
        let is_local = my_ips.iter().any(|m| m == ip);
        if exclude_local && is_local {
            continue;
        }
        if let Some(room) = probe_coordinator_url(&client, ep, is_local).await {
            if seen_endpoints.insert(room.endpoint.clone()) {
                rooms.push(room);
            }
        }
    }
    for ip in nmap_ips {
        if !priority_ips.contains(&ip) {
            priority_ips.push(ip);
        }
    }
    for ip in &priority_ips {
        if priority_endpoints
            .iter()
            .any(|ep| ep.trim_start_matches("http://").trim_start_matches("https://").starts_with(&format!("{ip}:")))
        {
            continue;
        }
        let is_local = my_ips.iter().any(|m| m == ip);
        if exclude_local && is_local {
            continue;
        }
        if let Some(room) = probe_coordinator_endpoint(&client, ip, 8080, is_local).await {
            if seen_endpoints.insert(room.endpoint.clone()) {
                rooms.push(room);
            }
        }
    }

    // 2. Fast TCP pre-filter across ARP + subnet candidates (/20../24), then HTTP probe ONLY open ports.
    let sem = Arc::new(tokio::sync::Semaphore::new(512));
    let mut tcp_handles = Vec::with_capacity(candidate_ips.len());
    for ip in candidate_ips {
        if priority_ips.contains(&ip) {
            continue;
        }
        let is_local = my_ips.contains(&ip);
        if exclude_local && is_local {
            continue;
        }
        let permit = sem.clone().acquire_owned().await;
        tcp_handles.push(tokio::spawn(async move {
            let _permit = permit;
            if let Ok(ip_addr) = ip.parse::<std::net::IpAddr>() {
                let addr = SocketAddr::new(ip_addr, 8080);
                if tokio::time::timeout(
                    Duration::from_millis(220),
                    tokio::net::TcpStream::connect(addr),
                )
                .await
                .is_ok_and(|r| r.is_ok())
                {
                    return Some((ip, is_local));
                }
            }
            None
        }));
    }
    let mut open_ips = Vec::new();
    for h in tcp_handles {
        if let Ok(Some(found)) = h.await {
            open_ips.push(found);
        }
    }
    for (ip, is_local) in open_ips {
        if let Some(room) = probe_coordinator_endpoint(&client, &ip, 8080, is_local).await {
            if seen_endpoints.insert(room.endpoint.clone()) {
                rooms.push(room);
            }
        }
    }

    // Deduplicate by cluster_id while keeping active rooms and same-subnet endpoints first.
    let my_prefixes: Vec<String> = my_ips
        .iter()
        .filter(|ip| *ip != "127.0.0.1" && !ip.starts_with("169.254."))
        .filter_map(|ip| {
            let mut parts = ip.split('.');
            Some(format!("{}.{}.", parts.next()?, parts.next()?))
        })
        .collect();
    let endpoint_rank = |ep: &str| -> u8 {
        let host = ep
            .strip_prefix("http://")
            .or_else(|| ep.strip_prefix("https://"))
            .unwrap_or(ep)
            .split(':')
            .next()
            .unwrap_or("");
        if my_prefixes.iter().any(|p| host.starts_with(p)) {
            0
        } else {
            1
        }
    };
    let mut deduped: Vec<DiscoveredRoom> = Vec::new();
    let mut seen_clusters = std::collections::HashSet::new();
    rooms.sort_by(|a, b| {
        let a_active = a.status.eq_ignore_ascii_case("running");
        let b_active = b.status.eq_ignore_ascii_case("running");
        b_active
            .cmp(&a_active)
            .then_with(|| endpoint_rank(&a.endpoint).cmp(&endpoint_rank(&b.endpoint)))
            .then_with(|| a.room_name.cmp(&b.room_name))
    });
    for room in rooms {
        if seen_clusters.insert(room.cluster_id.clone()) {
            deduped.push(room);
        }
    }
    deduped
}

#[tauri::command]
async fn discover_network_rooms() -> Result<Vec<DiscoveredRoom>, String> {
    Ok(scan_lan_rooms(true).await)
}

#[tauri::command]
async fn coordinator_network_create(
    state: State<'_, DesktopState>,
    room_name: String,
    network_mode: Option<String>,
) -> Result<Reply, String> {
    let mut settings = state.settings();
    let was_remote = !is_loopback_url(&settings.coordinator_url) || settings.network_role != "ADMIN";
    settings.coordinator_url = DEFAULT_COORDINATOR.to_string();
    settings.network_role = "ADMIN".to_string();
    let clean = sanitize(settings);
    save_settings_to_disk(&state.dir, &clean)?;

    if was_remote {
        restart_local_agent(&clean).await;
    }

    let admin_node_id = read_identity(&resolve_data_dir(&clean)).node_id;
    let body = json!({
        "room_name": room_name,
        "admin_name": clean.display_name,
        "admin_node_id": admin_node_id,
        "network_mode": network_mode.unwrap_or_else(|| "MULTIPLE".into())
    });
    Ok(coordinator_call(&state, "/api/v1/network/create", Some(body), true).await)
}

#[tauri::command]
async fn coordinator_network_join(
    state: State<'_, DesktopState>,
    code: String,
    display_name: String,
    coordinator_url: Option<String>,
) -> Result<Reply, String> {
    // The box accepts either the 6-digit code or a pasted invite. An invite is
    // `code@host[:port]`, split here so the code is verified and the host is
    // used directly - pasting the invite the app's own error message suggests
    // used to fail because the whole string was treated as a code.
    let (clean_code, invite_url) = match code.trim().split_once('@') {
        Some((code_part, host_part))
            if !code_part.trim().is_empty() && !host_part.trim().is_empty() =>
        {
            (
                code_part.trim().to_string(),
                Some(normalize_join_host(host_part.trim())),
            )
        }
        _ => (code.trim().to_string(), None),
    };
    let resolve_by_code = || async {
        // Discovery must never be able to stall a join. A /20 sweep plus ARP
        // and UDP probing is bounded here, and a timeout is reported as "not
        // found" so the user gets a next step instead of a spinner.
        let rooms = match tokio::time::timeout(
            Duration::from_secs(10),
            scan_lan_rooms(true),
        )
        .await
        {
            Ok(rooms) => rooms,
            Err(_) => {
                return Err(Reply::failure(
                    "Scanning the network took too long. Open Windows Firewall and allow Mesh-Compute, or paste the host's invite (it looks like 123456@192.168.1.20) into the code box.",
                ))
            }
        };
        if rooms.is_empty() {
            return Err(Reply::failure(
                "No Mesh-Compute host answered on this network. This is usually Windows Firewall on the host: allow Mesh-Compute there, or paste the invite shown on the host's Overview screen.",
            ));
        }
        // Each candidate gets a short, fixed budget. Using the shared client
        // here meant one host that had gone away could spend 30 s on connect
        // alone, so a join with two dead rooms looked like a frozen app even
        // though every live host had already answered.
        let probe_client = reqwest::Client::builder()
            .timeout(Duration::from_millis(1500))
            .connect_timeout(Duration::from_millis(600))
            .build()
            .unwrap_or_else(|_| state.client.clone());
        // Two very different failures look alike from here:
        //   * the host answered and refused the code  -> the code is wrong
        //   * the host never answered                 -> firewall or not running
        // Counting them separately is what lets the message point at the real
        // cause instead of blaming the user's code for a blocked port.
        let mut rejected = 0usize;
        let mut unreachable = 0usize;
        // One room can announce several addresses (its LAN address and a stale
        // one on a virtual adapter). Every one is tried, because the first is
        // not necessarily the one that answers.
        let mut attempted = 0usize;
        for room in &rooms {
            let verify_url = format!("{}/api/v1/pairing/verify", room.endpoint);
            attempted += 1;
            let verify_reply = send(
                &probe_client,
                reqwest::Method::POST,
                &verify_url,
                None,
                Some(json!({ "code": clean_code })),
            )
            .await;
            if verify_reply.ok
                && verify_reply
                    .body
                    .get("accepted")
                    .and_then(Value::as_bool)
                    == Some(true)
            {
                return Ok(room.endpoint.clone());
            }
            if verify_reply.ok {
                rejected += 1;
            } else {
                unreachable += 1;
            }
        }
        if attempted > 1 {
            eprintln!(
                "join: tried {attempted} discovered address(es); {rejected} rejected the code, {unreachable} did not answer"
            );
        }
        Err(Reply::failure(if rejected > 0 {
            format!(
                "Found {} Mesh host(s) on your LAN, but none accepted pairing code '{}'. Check the 6-digit code on the Host's Overview screen.",
                rooms.len(),
                clean_code
            )
        } else {
            format!(
                "Found {} Mesh host(s) on your LAN, but none answered on the coordinator port ({} unreachable). Windows Firewall on the host is the usual cause: allow Mesh-Compute there, or paste the invite shown on the host's Overview screen.",
                rooms.len(),
                unreachable
            )
        }))
    };

    // An invite in the code box wins over a stale address remembered from a
    // previous join: it is the more specific, more recent statement of intent.
    let explicit_url = invite_url.or_else(|| {
        coordinator_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(normalize_join_host)
    });

    let mut target_url = if let Some(url) = explicit_url.clone() {
        // Fast 1s reachability + pairing code check on explicit/prefilled IP;
        // if unreachable or rejected, auto-resolve across LAN by 6-digit code.
        let fast_client = reqwest::Client::builder()
            .timeout(Duration::from_millis(1200))
            .connect_timeout(Duration::from_millis(600))
            .build()
            .unwrap_or_else(|_| state.client.clone());
        let verify_reply = send(
            &fast_client,
            reqwest::Method::POST,
            &format!("{url}/api/v1/pairing/verify"),
            None,
            Some(json!({ "code": clean_code })),
        )
        .await;
        if verify_reply.ok
            && verify_reply
                .body
                .get("accepted")
                .and_then(Value::as_bool)
                == Some(true)
        {
            url
        } else {
            // `verify_reply.ok` is false for a transport failure, so `err_reply`
            // distinguishes "that address refused the code" from "that address
            // never answered" and the user is told which one happened.
            match resolve_by_code().await {
                Ok(found) => found,
                Err(err_reply) => {
                    if !verify_reply.ok {
                        return Ok(Reply::failure(format!(
                            "{} ({url} did not answer on port 8080; check the address and the host's firewall.)",
                            err_reply.error.unwrap_or_default().trim(),
                        )));
                    }
                    return Ok(err_reply);
                }
            }
        }
    } else {
        match resolve_by_code().await {
            Ok(found) => found,
            Err(err_reply) => return Ok(err_reply),
        }
    };
    let _ = &mut target_url;

    let current = state.settings();
    let agent_status_reply = agent_call(&state, "/v1/status", None).await;
    let capabilities = agent_status_reply
        .body
        .get("capabilities")
        .cloned()
        .filter(|v| !v.is_null());
    let local_node_id = agent_status_reply
        .body
        .get("node_id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| read_identity(&resolve_data_dir(&current)).node_id);

    let clean_name = if display_name.trim().is_empty() {
        current.display_name.clone()
    } else {
        display_name.trim().to_string()
    };

    let mut body = json!({
        "code": clean_code,
        "display_name": clean_name,
    });
    if let Some(nid) = &local_node_id {
        body["node_id"] = Value::String(nid.clone());
    }
    if let Some(caps) = capabilities {
        body["capabilities"] = caps;
    }

    let token = coordinator_token(&state);
    let mut reply = send(
        &state.client,
        reqwest::Method::POST,
        &format!("{target_url}/api/v1/network/join"),
        token.as_deref(),
        Some(body),
    )
    .await;

    if reply.ok {
        let mut next = current;
        next.coordinator_url = target_url.clone();
        next.network_role = "WORKER".to_string();
        next.display_name = clean_name;
        let clean = sanitize(next);
        save_settings_to_disk(&state.dir, &clean)?;
        restart_local_agent(&clean).await;

        if let Some(obj) = reply.body.as_object_mut() {
            obj.insert("coordinator_url".into(), Value::String(target_url));
        }
    }

    Ok(reply)
}

#[tauri::command]
async fn coordinator_network_session(state: State<'_, DesktopState>) -> Result<Reply, String> {
    let settings = state.settings();
    let is_worker = settings.network_role.eq_ignore_ascii_case("WORKER")
        || !is_loopback_url(&settings.coordinator_url);
    let path = if is_worker {
        match read_identity(&resolve_data_dir(&settings)).node_id {
            Some(nid) => format!("/api/v1/network/session?node_id={nid}"),
            None => "/api/v1/network/session".to_string(),
        }
    } else {
        "/api/v1/network/session".to_string()
    };
    let mut reply = coordinator_call(&state, &path, None, true).await;
    if reply.ok && is_worker {
        if let Some(obj) = reply.body.as_object_mut() {
            obj.insert("is_admin".into(), Value::Bool(false));
            obj.insert("role".into(), Value::String("MEMBER".to_string()));
            obj.remove("pairing_code");
        }
    }
    Ok(reply)
}

#[tauri::command]
async fn coordinator_network_leave(app: tauri::AppHandle, state: State<'_, DesktopState>) -> Result<(), String> {
    leave_network(&app, &state).await;
    Ok(())
}

#[tauri::command]
async fn coordinator_network_reset(state: State<'_, DesktopState>) -> Result<Reply, String> {
    let mut settings = state.settings();
    if settings.network_role.eq_ignore_ascii_case("WORKER") || !is_loopback_url(&settings.coordinator_url) {
        return Ok(Reply::failure("Only the Host Administrator can delete/reset the network room."));
    }
    // The daemon only honours a reset from loopback or a registered admin node.
    // Identify the host so this still works when the shell reaches its own
    // daemon over a LAN address rather than 127.0.0.1.
    let path = match read_identity(&resolve_data_dir(&settings)).node_id {
        Some(nid) => format!("/api/v1/network/reset?node_id={nid}"),
        None => "/api/v1/network/reset".to_string(),
    };
    let reply = coordinator_call(&state, &path, Some(json!({})), true).await;
    settings.network_role = "STANDALONE".to_string();
    settings.coordinator_url = DEFAULT_COORDINATOR.to_string();
    let clean = sanitize(settings);
    let _ = save_settings_to_disk(&state.dir, &clean);
    Ok(reply)
}

#[tauri::command]
async fn coordinator_nodes(state: State<'_, DesktopState>) -> Result<Reply, String> {
    Ok(coordinator_call(&state, "/api/v1/nodes", None, true).await)
}

#[tauri::command]
async fn coordinator_tasks(
    state: State<'_, DesktopState>,
    node_id: Option<String>,
) -> Result<Reply, String> {
    // A joined device passes its own id so the coordinator can hide tasks from
    // before it entered the room (and from any earlier room).
    let path = match node_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => {
            let safe: String = id
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            format!("/api/v1/tasks?node_id={safe}")
        }
        None => "/api/v1/tasks".to_string(),
    };
    Ok(coordinator_call(&state, &path, None, true).await)
}

/// Percent-encode one query-string value (RFC 3986 unreserved characters are
/// left alone). Windows paths contain spaces, `&` and `+`, so this cannot be a
/// couple of string replacements.
fn encode_query_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b':' | b'/' => {
                out.push(*byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[tauri::command]
async fn coordinator_stream(
    state: State<'_, DesktopState>,
    action: String,
    payload: Option<Value>,
) -> Result<Reply, String> {
    // One command for the whole "Stream with mesh" surface: the daemon owns
    // the library, the launch and the controller maths, so there is nothing to
    // duplicate here.
    //
    // The routes that launch a program or read the disk are host-only. The
    // daemon accepts a registered admin as well as loopback, so identify the
    // host here — a shell that reaches its own daemon over a LAN address would
    // otherwise be refused by its own daemon.
    let settings = state.settings();
    let safe_id: String = read_identity(&resolve_data_dir(&settings))
        .node_id
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    let query = if safe_id.is_empty() {
        String::new()
    } else {
        format!("?node_id={safe_id}")
    };
    let query_tail = if safe_id.is_empty() {
        String::new()
    } else {
        format!("&node_id={safe_id}")
    };
    let (path, body) = match action.as_str() {
        "probe" => ("/api/v1/stream/probe".to_string(), None),
        "summary" => ("/api/v1/stream/summary".to_string(), None),
        "library" => ("/api/v1/stream/library".to_string(), None),
        "scan" => (format!("/api/v1/stream/scan{query}"), Some(json!({}))),
        "session" => ("/api/v1/stream/session".to_string(), None),
        "add" => (
            format!("/api/v1/stream/library/add{query}"),
            Some(payload.unwrap_or_else(|| json!({}))),
        ),
        "remove" => (
            format!("/api/v1/stream/library/remove{query}"),
            Some(payload.unwrap_or_else(|| json!({}))),
        ),
        "start" => (
            format!("/api/v1/stream/start{query}"),
            Some(payload.unwrap_or_else(|| json!({}))),
        ),
        "play" => (
            format!("/api/v1/stream/play{query}"),
            Some(payload.unwrap_or_else(|| json!({}))),
        ),
        "input" => (
            format!("/api/v1/stream/input{query}"),
            Some(payload.unwrap_or_else(|| json!({}))),
        ),
        "stop" => (
            format!("/api/v1/stream/stop{query}"),
            Some(json!({})),
        ),
        "controller" => (
            "/api/v1/stream/controller".to_string(),
            Some(payload.unwrap_or_else(|| json!({}))),
        ),
        "browse" => {
            let path = payload
                .as_ref()
                .and_then(|v| v.get("path"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let encoded = encode_query_value(&path);
            (
                format!("/api/v1/stream/browse?path={encoded}{query_tail}"),
                None,
            )
        }
        other => return Err(format!("unknown stream action: {other}")),
    };
    Ok(coordinator_call(&state, &path, body, true).await)
}

#[tauri::command]
async fn coordinator_task_submit(
    state: State<'_, DesktopState>,
    task: Value,
) -> Result<Reply, String> {
    Ok(coordinator_call(&state, "/api/v1/tasks", Some(task), true).await)
}

#[tauri::command]
async fn coordinator_task_cancel(
    state: State<'_, DesktopState>,
    task_id: String,
) -> Result<Reply, String> {
    Ok(coordinator_call(&state, &format!("/api/v1/tasks/{task_id}/cancel"), Some(json!({})), true).await)
}

#[tauri::command]
async fn coordinator_events(state: State<'_, DesktopState>, since: u64) -> Result<Reply, String> {
    Ok(coordinator_call(&state, &format!("/api/v1/events?since={since}"), None, true).await)
}

#[tauri::command]
async fn coordinator_harness(state: State<'_, DesktopState>) -> Result<Reply, String> {
    Ok(coordinator_call(&state, "/api/v1/harness", None, true).await)
}

#[tauri::command]
async fn coordinator_models(state: State<'_, DesktopState>) -> Result<Reply, String> {
    Ok(coordinator_call(&state, "/api/v1/harness/models", None, true).await)
}

#[tauri::command]
async fn coordinator_llm_config(state: State<'_, DesktopState>) -> Result<Reply, String> {
    Ok(coordinator_call(&state, "/api/v1/llm/config", None, true).await)
}

#[tauri::command]
async fn coordinator_llm_config_set(
    state: State<'_, DesktopState>,
    endpoint: String,
    api_key: Option<String>,
    model: Option<String>,
) -> Result<Reply, String> {
    let mut body = json!({ "endpoint": endpoint });
    if let Some(key) = api_key.filter(|value| !value.trim().is_empty()) {
        body["api_key"] = Value::String(key);
    }
    if let Some(model) = model.filter(|value| !value.trim().is_empty()) {
        body["model"] = Value::String(model);
    }
    Ok(coordinator_call(&state, "/api/v1/llm/config", Some(body), true).await)
}

#[tauri::command]
async fn coordinator_chat(
    state: State<'_, DesktopState>,
    prompt: String,
    model: Option<String>,
    max_tokens: Option<u32>,
) -> Result<Reply, String> {
    let mut body = json!({
        "prompt": prompt,
        "max_tokens": max_tokens.unwrap_or(512).clamp(1, 8192),
    });
    if let Some(model) = model.filter(|value| !value.trim().is_empty()) {
        body["model"] = Value::String(model);
    }
    Ok(coordinator_call(&state, "/api/v1/llm/chat", Some(body), true).await)
}

// ---------------------------------------------------------------------------
// Network Leave & Quit Application Clean Lifecycle
// ---------------------------------------------------------------------------

pub async fn quit_application(_app: &tauri::AppHandle, state: &DesktopState) {
    let settings = state.settings();
    let token = coordinator_token(state);

    // Check active cluster network mode and session
    let session_reply = coordinator_call(state, "/api/v1/network/session", None, true).await;
    let (is_admin, network_mode) = if session_reply.ok {
        let is_admin = session_reply
            .body
            .get("is_admin")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || session_reply
                .body
                .get("role")
                .and_then(Value::as_str)
                .map(|r| r.eq_ignore_ascii_case("ADMIN"))
                .unwrap_or(false);
        let mode = session_reply
            .body
            .get("network_mode")
            .and_then(Value::as_str)
            .unwrap_or("SINGLE")
            .to_string();
        (is_admin, mode)
    } else {
        // Fallback: check /api/v1/cluster
        let cluster_reply = coordinator_call(state, "/api/v1/cluster", None, true).await;
        // If the coordinator cannot be asked, assume the room survives. Falling
        // back to SINGLE here would tear the whole room down on a transient
        // network blip, which is the opposite of what a host quitting should do.
        let mode = if cluster_reply.ok {
            cluster_reply
                .body
                .get("network_mode")
                .and_then(Value::as_str)
                .unwrap_or("MULTIPLE")
                .to_string()
        } else {
            "MULTIPLE".to_string()
        };
        (true, mode)
    };

    let local_node_id = read_identity(&resolve_data_dir(&settings)).node_id;

    // Quitting while hosting ends the room, in every mode. The host process
    // is going away; a joined device must be told so rather than being left
    // to time out against a socket that will never answer again.
    let _ = &network_mode;
    if is_admin {
        // As Admin/Host, quitting completely shuts down the room,
        // calling coordinator reset (DELETE /api/v1/network/room or coordinator_network_reset),
        // terminating the active pairing so connected workers are cleanly evicted with "room no longer exists".
        // The node id is required: the daemon only honours a reset from a
        // loopback caller or a registered admin node, and a host quitting over
        // a LAN address is not loopback.
        eprintln!("[Mesh-Desktop] Host quitting in SINGLE mode: terminating room & active pairing");
        let reset_path = match local_node_id.as_deref() {
            Some(nid) => format!("/api/v1/network/room?node_id={nid}"),
            None => "/api/v1/network/room".to_string(),
        };
        let _ = send(
            &state.client,
            reqwest::Method::DELETE,
            &format!("{}{}", settings.coordinator_url, reset_path),
            token.as_deref(),
            None,
        )
        .await;
        let reset_path = match local_node_id.as_deref() {
            Some(nid) => format!("/api/v1/network/reset?node_id={nid}"),
            None => "/api/v1/network/reset".to_string(),
        };
        let _ = send(
            &state.client,
            reqwest::Method::POST,
            &format!("{}{}", settings.coordinator_url, reset_path),
            token.as_deref(),
            Some(json!({})),
        )
        .await;
    } else {
        // MULTIPLE swarm mode: Host exiting cleanly disconnects only its own local agent node
        // while leaving the coordinator / swarm alive for the remaining connected workers to continue operating.
        eprintln!("[Mesh-Desktop] Host quitting in MULTIPLE swarm mode: disconnecting local agent node only");
        if let Some(node_id) = local_node_id {
            let _ = send(
                &state.client,
                reqwest::Method::DELETE,
                &format!("{}/api/v1/nodes/{}", settings.coordinator_url, node_id),
                token.as_deref(),
                None,
            )
            .await;
        }
    }

    // Quit means quit: without this the agent stays online and this laptop
    // goes on running other laptops' programs.
    stop_local_agent();
}

pub async fn leave_network(app: &tauri::AppHandle, state: &DesktopState) {
    let settings = state.settings();
    let token = coordinator_token(state);

    let is_worker = settings.network_role.eq_ignore_ascii_case("WORKER")
        || !is_loopback_url(&settings.coordinator_url);

    let session_reply = coordinator_call(state, "/api/v1/network/session", None, true).await;
    let (is_admin, network_mode) = if is_worker {
        (false, "MULTIPLE".to_string())
    } else if session_reply.ok {
        let is_admin = session_reply
            .body
            .get("is_admin")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || session_reply
                .body
                .get("role")
                .and_then(Value::as_str)
                .map(|r| r.eq_ignore_ascii_case("ADMIN"))
                .unwrap_or(false);
        let mode = session_reply
            .body
            .get("network_mode")
            .and_then(Value::as_str)
            .unwrap_or("MULTIPLE")
            .to_string();
        (is_admin, mode)
    } else {
        (false, "MULTIPLE".to_string())
    };

    let local_node_id = read_identity(&resolve_data_dir(&settings)).node_id;

    // Leaving a room ends it. A host that walks away must not leave workers
    // pointing at a network nobody owns: the daemon marks the room `closed`
    // and every joined device disconnects on its next poll. This applies in
    // every mode - a swarm without its host is not a swarm, it is an
    // orphan.
    let _ = &network_mode;
    if is_admin {
        let reset_path = match local_node_id.as_deref() {
            Some(nid) => format!("/api/v1/network/reset?node_id={nid}"),
            None => "/api/v1/network/reset".to_string(),
        };
        let room_path = match local_node_id.as_deref() {
            Some(nid) => format!("/api/v1/network/room?node_id={nid}"),
            None => "/api/v1/network/room".to_string(),
        };
        let _ = send(
            &state.client,
            reqwest::Method::DELETE,
            &format!("{}{}", settings.coordinator_url, room_path),
            token.as_deref(),
            None,
        )
        .await;
        let _ = send(
            &state.client,
            reqwest::Method::POST,
            &format!("{}{}", settings.coordinator_url, reset_path),
            token.as_deref(),
            Some(json!({})),
        )
        .await;
    } else if let Some(node_id) = local_node_id {
        let _ = send(
            &state.client,
            reqwest::Method::DELETE,
            &format!("{}/api/v1/nodes/{}", settings.coordinator_url, node_id),
            token.as_deref(),
            None,
        )
        .await;
    }

    // Return local shell + local agent back to local standalone coordinator
    let mut next = settings.clone();
    next.coordinator_url = DEFAULT_COORDINATOR.to_string();
    next.network_role = "STANDALONE".to_string();
    let clean = sanitize(next);
    let _ = save_settings_to_disk(&state.dir, &clean);
    if is_worker {
        restart_local_agent(&clean).await;
    }

    let _ = app.emit("mesh://network-changed", ());
}

#[tauri::command]
fn host_ips() -> Vec<String> {
    let mut ips = Vec::new();

    let probe_targets = [
        "8.8.8.8:80",
        "1.1.1.1:80",
        "192.168.43.1:80",
        "192.168.42.1:80",
        "192.168.1.1:80",
        "10.0.0.1:80",
    ];
    for target in probe_targets {
        if let Ok(socket) = std::net::UdpSocket::bind("0.0.0.0:0") {
            if socket.connect(target).is_ok() {
                if let Ok(addr) = socket.local_addr() {
                    let ip = addr.ip().to_string();
                    if ip != "127.0.0.1" && !ip.starts_with("169.254.") && !ips.contains(&ip) {
                        ips.push(ip);
                    }
                }
            }
        }
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        if let Ok(output) = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "(Get-NetIPAddress -AddressFamily IPv4 | Where-Object { $_.IPAddress -notlike '127.*' -and $_.IPAddress -notlike '169.254.*' }).IPAddress",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            if output.status.success() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                for line in stdout.lines() {
                    let trimmed = line.trim();
                    if !trimmed.is_empty()
                        && trimmed.parse::<std::net::Ipv4Addr>().is_ok()
                        && !ips.contains(&trimmed.to_string())
                    {
                        ips.push(trimmed.to_string());
                    }
                }
            }
        }
    }

    if ips.is_empty() {
        ips.push("127.0.0.1".to_string());
    }

    ips
}

#[tauri::command]
fn host_ip() -> String {
    let list = host_ips();
    list.into_iter()
        .find(|ip| ip != "127.0.0.1")
        .unwrap_or_else(|| "127.0.0.1".to_string())
}

#[tauri::command]
async fn app_quit(app: tauri::AppHandle, state: State<'_, DesktopState>) -> Result<(), String> {
    quit_application(&app, &state).await;
    app.exit(0);
    Ok(())
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;

/// Send a background service's stdout and stderr to `path`.
///
/// The shell spawns these with no redirection, so everything they report went to
/// a pipe nobody read. A failure then looked like a healthy node that quietly
/// stopped doing its job, which is impossible for a user to diagnose.
fn attach_service_log(cmd: &mut std::process::Command, path: &Path) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let Ok(file) = std::fs::OpenOptions::new().create(true).append(true).open(path) else {
        return;
    };
    let Ok(dup) = file.try_clone() else {
        return;
    };
    cmd.stdout(std::process::Stdio::from(file));
    cmd.stderr(std::process::Stdio::from(dup));
}

fn ensure_background_services(app_dir: &Path) {
    let settings = load_settings(app_dir);
    let data_dir = resolve_data_dir(&settings);
    write_agent_json_settings(&data_dir, &settings, None);

    let current_exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(_) => return,
    };
    let exe_dir = match current_exe.parent() {
        Some(p) => p,
        None => return,
    };

    // 1. Check Local Coordinator on 127.0.0.1:8080
    if std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], 8080)),
        std::time::Duration::from_millis(250),
    )
    .is_err()
    {
        let daemon_bin = exe_dir.join("mesh-daemon.exe");
        if daemon_bin.exists() {
            let coord_dir = data_dir.join("coordinator");
            let _ = std::fs::create_dir_all(&coord_dir);
            let db_path = coord_dir.join("mesh.db");
            let mut cmd = std::process::Command::new(&daemon_bin);
            cmd.args(["--coordinator", "--port", "8080", "--no-local-worker", "--db"]);
            cmd.arg(&db_path);
            cmd.current_dir(&coord_dir);
            attach_service_log(&mut cmd, &coord_dir.join("daemon.log"));
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(CREATE_NO_WINDOW);
            }
            let _ = cmd.spawn();
        }
    }

    // 2. Check Local Agent on configured control port (9797)
    let agent_port = settings.agent_port;
    let target_coordinator = if settings.network_role.eq_ignore_ascii_case("WORKER")
        && !is_loopback_url(&settings.coordinator_url)
    {
        settings.coordinator_url.clone()
    } else {
        DEFAULT_COORDINATOR.to_string()
    };

    if std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], agent_port)),
        std::time::Duration::from_millis(250),
    )
    .is_err()
    {
        let agent_bin = exe_dir.join("mesh-agent.exe");
        if agent_bin.exists() {
            let mut cmd = std::process::Command::new(&agent_bin);
            cmd.args([
                "--coordinator",
                &target_coordinator,
                "--name",
                &settings.display_name,
                "--control-port",
                &agent_port.to_string(),
            ]);
            if !settings.accept_remote_work {
                cmd.arg("--no-donation");
            }
            if settings.allow_on_battery {
                cmd.arg("--allow-on-battery");
            }
            cmd.current_dir(exe_dir);
            attach_service_log(&mut cmd, &data_dir.join("agent.log"));
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(CREATE_NO_WINDOW);
            }
            let _ = cmd.spawn();
        }
    }
}

// ---------------------------------------------------------------------------
// Windows Firewall
//
// The installer creates the rules, but a user who declined the UAC prompt (or
// an older build) ends up with a coordinator nothing on the LAN can reach:
// discovery broadcasts go out, and no reply ever comes back. That failure is
// invisible in the UI, so the app asks directly and repairs the rules on
// consent instead of leaving the user guessing.
// ---------------------------------------------------------------------------

/// The rules every working install needs, as (protocol, port) or program.
/// Every port the mesh binds, with the label the rule is named after.
///
/// `50052-50064` is the llama.cpp RPC device range (`RPC_PORT_ATTEMPTS` in
/// `rpc_device.rs`). Without it a peer can discover a room and still never
/// receive a model layer, which looks like a failed split rather than a closed
/// port.
fn mesh_firewall_ports() -> Vec<(&'static str, &'static str)> {
    vec![
        ("TCP", "8080"),
        ("TCP", "50051"),
        // 9797 is agent control on loopback only. The installer still creates a
        // rule for it, but it is not needed for another device to reach us, so
        // it is not part of the reachability test.
        ("TCP", "11434"),
        ("UDP", "50000"),
        ("UDP", "5353"),
        ("TCP", "50052-50064"),
        // "Stream with mesh": Moonlight players on other devices reach
        // Sunshine's ports on the host. Without them a stream is refused before
        // Sunshine ever sees the request.
        ("TCP", "47984"),
        ("TCP", "47989"),
        ("TCP", "47990"),
        ("TCP", "48010"),
        ("UDP", "47998"),
        ("UDP", "47999"),
        ("UDP", "48000"),
        ("UDP", "48002"),
        ("UDP", "48010"),
    ]
}

/// Count of enabled inbound allow rules this app owns.
async fn mesh_inbound_rule_count() -> usize {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if let Ok(output) = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "(Get-NetFirewallRule -DisplayName 'Mesh-Compute*' -ErrorAction SilentlyContinue | Where-Object { $_.Direction -eq 'Inbound' -and $_.Enabled -eq 'True' -and $_.Action -eq 'Allow' } | Measure-Object).Count",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            if output.status.success() {
                return String::from_utf8_lossy(&output.stdout)
                    .trim()
                    .parse::<usize>()
                    .unwrap_or(0);
            }
        }
    }
    0
}

/// Ports this app expects to have an inbound allow rule but does not.
///
/// Named individually so the UI can say *what* is missing. An empty vector means
/// the device is reachable; it does not mean the network is up.
async fn mesh_missing_firewall_ports() -> Vec<String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Match the rule name suffix the script writes, so a rule for another
        // port cannot satisfy this one.
        let script = "(Get-NetFirewallRule -DisplayName 'Mesh-Compute*' -ErrorAction SilentlyContinue | Where-Object { $_.Direction -eq 'Inbound' -and $_.Enabled -eq 'True' -and $_.Action -eq 'Allow' } | ForEach-Object { ($_ | Get-NetFirewallPortFilter).LocalPort }) -join ','";
        if let Ok(output) = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", script])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            if output.status.success() {
                let present = String::from_utf8_lossy(&output.stdout);
                let present: Vec<&str> = present
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                let mut missing = Vec::new();
                for (proto, port) in mesh_firewall_ports() {
                    // A range rule and its individual ports both count.
                    let covered = present.iter().any(|p| {
                        *p == port
                            || (*p).contains('-') && {
                                let mut halves = (*p).split('-');
                                let low = halves.next().and_then(|v| v.parse::<u32>().ok());
                                let high = halves.next().and_then(|v| v.parse::<u32>().ok());
                                match (low, high, port.parse::<u32>().ok()) {
                                    (Some(low), Some(high), Some(want)) => {
                                        want >= low && want <= high
                                    }
                                    _ => false,
                                }
                            }
                    });
                    if !covered {
                        missing.push(format!("{proto} {port}"));
                    }
                }
                return missing;
            }
        }
        Vec::new()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Whether this device can currently be reached by other devices on the LAN.
///
/// Deliberately reported as `reachable: false` only when the inbound rules are
/// missing, not when the user is offline: the two need different advice.
#[tauri::command]
async fn firewall_status() -> Result<Value, String> {
    let inbound = mesh_inbound_rule_count().await;
    let missing = mesh_missing_firewall_ports().await;
    Ok(json!({
        "inbound_rules": inbound,
        // Complete only when every port is covered. A count of rules was not
        // enough: a build that added four rules but omitted the RPC range read
        // as ready while layer splits were impossible.
        "reachable": missing.is_empty(),
        "missing": missing,
        "expected": mesh_firewall_ports()
            .iter()
            .map(|(proto, port)| format!("{proto} {port}"))
            .collect::<Vec<_>>(),
        "platform": std::env::consts::OS,
    }))
}

/// Ask Windows for firewall permission, elevating once through the UAC prompt.
///
/// This is the "allow or it stays blocked" step: the script only runs if the
/// user accepts the prompt, and the caller re-reads [`firewall_status`] after.
#[tauri::command]
async fn request_firewall_access() -> Result<Value, String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .unwrap_or_default();
        let install_dir = exe_dir.to_string_lossy().to_string();

        // Installed layout first, then the repo layout used when running from
        // `target/release` during development.
        let script = [
            exe_dir.join("config").join("register-permissions.ps1"),
            exe_dir.join("installer").join("register-permissions.ps1"),
            exe_dir
                .parent()
                .map(|p| p.join("installer").join("register-permissions.ps1"))
                .unwrap_or_default(),
        ]
        .into_iter()
        .find(|p| p.exists());

        let inner = match &script {
            Some(path) => format!(
                "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File \"{}\" -InstallDir \"{}\"",
                path.display(),
                install_dir
            ),
            // No script on disk: fall back to the rules themselves so a
            // portable build still works.
            None => {
                let mut parts: Vec<String> = Vec::new();
                for (proto, port) in mesh_firewall_ports() {
                    for dir in ["in", "out"] {
                        let edge = if dir == "in" && (proto == "UDP" || port == "8080") { " edge=yes" } else { "" };
                        let actual_port = if port == "8080" { "8080-8099" } else { port };
                        parts.push(format!(
                            "netsh advfirewall firewall delete rule name=\"Mesh-Compute {} {}\" dir={} | Out-Null; netsh advfirewall firewall add rule name=\"Mesh-Compute {} {}\" dir={} action=allow protocol={} localport={} profile=any enable=yes{} | Out-Null",
                            proto, actual_port, dir, proto, actual_port, dir, proto, actual_port, edge
                        ));
                    }
                }
                format!("-NoProfile -Command \"{}\"", parts.join("; "))
            }
        };

        let outer = format!(
            "$p = Start-Process powershell -ArgumentList '{}' -Verb RunAs -PassThru -Wait; if ($p) {{ Write-Output $p.ExitCode }} else {{ Write-Output 'cancelled' }}",
            inner.replace('\'', "''")
        );

        // The UAC dialog can stay open for as long as the person takes to read
        // it. This is an `async fn`, so waiting here on the runtime's own thread
        // would stall it; the blocking wait belongs on the blocking pool.
        let (text, code) = tokio::task::spawn_blocking(move || {
            let output = std::process::Command::new("powershell")
                .args(["-NoProfile", "-Command", &outer])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .map_err(|e| format!("could not start the permission prompt: {e}"))?;
            let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
            Ok::<(String, Option<i32>), String>((text, output.status.code()))
        })
        .await
        .map_err(|e| format!("the permission prompt could not be waited on: {e}"))??;

        let declined = text.to_lowercase().contains("cancelled")
            || text.contains("The operation was canceled")
            || code == Some(1223);

        // Re-probe by port rather than by rule count: a rule set that omits the
        // RPC range covers four of the five ports and is still not reachable.
        let missing = mesh_missing_firewall_ports().await;
        let inbound = mesh_inbound_rule_count().await;
        return Ok(json!({
            "declined": declined,
            "inbound_rules": inbound,
            "reachable": missing.is_empty(),
            "missing": missing,
            "detail": text,
        }));
    }
    #[cfg(not(windows))]
    {
        Ok(json!({ "declined": false, "reachable": true, "inbound_rules": 0 }))
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
/// The game or app being played gets its own full-screen window, like a game,
/// instead of a panel inside the dashboard. `async` because creating a window
/// from a synchronous command deadlocks on Windows.
#[tauri::command]
async fn open_player(app: tauri::AppHandle, game: String) -> Result<(), String> {
    use tauri::Manager;
    if let Some(old) = app.get_webview_window("player") {
        let _ = old.destroy();
    }
    let name = encode_query_value(&game);
    tauri::WebviewWindowBuilder::new(
        &app,
        "player",
        tauri::WebviewUrl::App(format!("index.html#player/{name}").into()),
    )
    .title(format!("{game} - Mesh-Compute"))
    .fullscreen(true)
    .focused(true)
    .build()
    .map(|_| ())
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn close_player(app: tauri::AppHandle) {
    use tauri::Manager;
    if let Some(window) = app.get_webview_window("player") {
        let _ = window.destroy();
    }
}

pub fn run() {
    tauri::Builder::default()
        .on_window_event(|window, event| {
            // Closing the player only leaves the game; the room stays.
            if window.label() != "main" {
                return;
            }
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();

                // Closing the host's window ends the room. It is the same act
                // as Quit from the tray: the process is going away, so joined
                // devices must be told rather than left polling a dead socket.
                // A worker closing its window keeps providing compute in the
                // tray, which is the whole point of leaving it running.
                let app = window.app_handle().clone();
                let hosting = {
                    let state = app.state::<DesktopState>();
                    let settings = state.settings();
                    !settings.network_role.eq_ignore_ascii_case("WORKER")
                        && is_loopback_url(&settings.coordinator_url)
                };

                if hosting {
                    tauri::async_runtime::spawn(async move {
                        let state = app.state::<DesktopState>();
                        quit_application(&app, &state).await;
                        app.exit(0);
                    });
                } else {
                    let _ = window.hide();
                }
            }
        })
        .setup(|app| {
            let dir = app
                .path()
                .app_data_dir()
                .unwrap_or_else(|_| std::env::temp_dir().join("mesh-compute"));
            std::fs::create_dir_all(&dir).ok();
            ensure_background_services(&dir);
            app.manage(DesktopState::new(dir));

            // System Tray Menu: "Show Mesh-Compute", "Leave Network", "Quit"
            let show_item = MenuItem::with_id(app, "show", "Show Mesh-Compute", true, None::<&str>)?;
            let leave_item = MenuItem::with_id(app, "leave", "Leave Network", true, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let tray_menu = Menu::with_items(app, &[&show_item, &leave_item, &quit_item])?;

            let mut tray_builder = TrayIconBuilder::new()
                .menu(&tray_menu)
                .show_menu_on_left_click(false)
                .tooltip("Mesh-Compute")
                .on_menu_event(|app, event| {
                    match event.id().as_ref() {
                        "show" => {
                            if let Some(window) = app.get_webview_window("main") {
                                let _ = window.unminimize();
                                let _ = window.show();
                                let _ = window.set_focus();
                            }
                        }
                        "leave" => {
                            let app_handle = app.clone();
                            tauri::async_runtime::spawn(async move {
                                let state = app_handle.state::<DesktopState>();
                                leave_network(&app_handle, &state).await;
                            });
                        }
                        "quit" => {
                            let app_handle = app.clone();
                            tauri::async_runtime::spawn(async move {
                                let state = app_handle.state::<DesktopState>();
                                quit_application(&app_handle, &state).await;
                                app_handle.exit(0);
                            });
                        }
                        _ => {}
                    }
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::DoubleClick {
                        button: MouseButton::Left,
                        ..
                    } = event
                    {
                        let app = tray.app_handle();
                        if let Some(window) = app.get_webview_window("main") {
                            let _ = window.unminimize();
                            let _ = window.show();
                            let _ = window.set_focus();
                        }
                    }
                });

            if let Some(icon) = app.default_window_icon().cloned() {
                tray_builder = tray_builder.icon(icon);
            }

            let _tray = tray_builder.build(app)?;

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            open_player,
            close_player,
            settings_load,
            settings_save,
            agent_identity,
            agent_status,
            agent_policy,
            agent_policy_set,
            agent_apps,
            agent_llama_split,
            agent_moving,
            agent_dry_run,
            blocked_devices,
            launch_managed,
            set_launch_managed,
            agent_remote,
            agent_remote_do,
            agent_app_rule,
            agent_decide,
            agent_decisions,
            agent_coverage,
            agent_pause,
            agent_resume,
            agent_panic,
            agent_tasks,
            agent_cancel,
            agent_run,
            local_session,
            coordinator_health,
            coordinator_cluster,
            coordinator_ha_status,
            coordinator_pairing,
            coordinator_network_create,
            coordinator_network_join,
            coordinator_network_session,
            coordinator_network_leave,
            coordinator_network_reset,
            discover_network_rooms,
            firewall_status,
            request_firewall_access,
            coordinator_nodes,
            coordinator_tasks,
            coordinator_stream,
            coordinator_task_submit,
            coordinator_task_cancel,
            coordinator_events,
            coordinator_harness,
            coordinator_models,
            coordinator_llm_config,
            coordinator_llm_config_set,
            coordinator_chat,
            host_ip,
            host_ips,
            app_quit,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coordinator_url_is_normalised() {
        assert_eq!(normalize_coordinator(""), DEFAULT_COORDINATOR);
        assert_eq!(normalize_coordinator("192.168.1.4:8080"), "http://192.168.1.4:8080");
        assert_eq!(
            normalize_coordinator("https://example.test/"),
            "https://example.test"
        );
    }

    #[test]
    fn conflict_policy_falls_back_to_refuse() {
        let settings = sanitize(Settings {
            conflict_policy: "nonsense".into(),
            ..Settings::default()
        });
        assert_eq!(settings.conflict_policy, DEFAULT_CONFLICT_POLICY);
    }

    #[test]
    fn agent_port_zero_is_replaced() {
        let settings = sanitize(Settings {
            agent_port: 0,
            ..Settings::default()
        });
        assert_eq!(settings.agent_port, DEFAULT_AGENT_PORT);
    }

    #[test]
    fn settings_default_contains_thresholds() {
        let settings = Settings::default();
        assert_eq!(settings.reserve_cpu_percent, DEFAULT_RESERVE_CPU_PERCENT);
        assert_eq!(settings.reserve_memory_bytes, DEFAULT_RESERVE_MEMORY_BYTES);
        assert_eq!(settings.reserve_vram_bytes, DEFAULT_RESERVE_VRAM_BYTES);
    }

    #[test]
    fn sanitize_clamps_reserve_cpu_percent() {
        let settings_neg = sanitize(Settings {
            reserve_cpu_percent: -10.0,
            ..Settings::default()
        });
        assert_eq!(settings_neg.reserve_cpu_percent, 0.0);

        let settings_over = sanitize(Settings {
            reserve_cpu_percent: 150.0,
            ..Settings::default()
        });
        assert_eq!(settings_over.reserve_cpu_percent, 100.0);
    }

    #[test]
    fn safety_reason_body_trims_or_defaults_empty() {
        assert_eq!(safety_reason_body(None), json!({}));
        assert_eq!(safety_reason_body(Some("   ".into())), json!({}));
        assert_eq!(
            safety_reason_body(Some(" operator paused ".into())),
            json!({ "reason": "operator paused" })
        );
    }

    #[test]
    fn decisions_path_handles_optional_limit() {
        assert_eq!(decisions_path(None), "/v1/decisions");
        assert_eq!(decisions_path(Some(0)), "/v1/decisions");
        assert_eq!(decisions_path(Some(25)), "/v1/decisions?limit=25");
    }
}
