//! Worker agent runtime.
//!
//! A worker registers its real hardware capabilities with the coordinator, sends
//! heartbeats, pulls assigned tasks and executes them. The same code path runs
//! for a remote worker process and for the in-process worker used by the desktop
//! application, so nothing is simulated.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use tokio::sync::watch;

use mesh_telemetry::TelemetryCollector;

const MAX_OUTPUT_BYTES: usize = 64 * 1024;
/// Battery, thermal and GPU state is re-read this often on a blocking thread.
const SLOW_TELEMETRY_REFRESH: Duration = Duration::from_secs(30);
/// How often the slow thread wakes to notice a shutdown request.
const SHUTDOWN_TICK: Duration = Duration::from_millis(250);

/// The agent's one telemetry collector.
///
/// Both the heartbeat loop and the slow probe thread share it, so the battery,
/// thermal and GPU cache filled by [`TelemetryCollector::refresh_slow`] is
/// visible to every heartbeat. Creating a collector per heartbeat (as the
/// agent used to) always reported those three as unknown.
type SharedTelemetry = Arc<Mutex<TelemetryCollector>>;

fn shared_telemetry() -> SharedTelemetry {
    Arc::new(Mutex::new(TelemetryCollector::new()))
}

/// Cheap sample: CPU/memory now, battery/thermal/GPU from the slow cache.
fn sample_cached(collector: &SharedTelemetry) -> mesh_types::NodeCapabilities {
    match collector.lock() {
        Ok(mut collector) => collector.sample(),
        // A panicking probe must not silence telemetry for the rest of the run.
        Err(poisoned) => poisoned.into_inner().sample(),
    }
}

/// Blocking probe pass; only ever called from a blocking thread.
fn refresh_slow_cached(collector: &SharedTelemetry) {
    match collector.lock() {
        Ok(mut collector) => collector.refresh_slow(),
        Err(poisoned) => poisoned.into_inner().refresh_slow(),
    }
}

/// Sample off the async runtime.
///
/// `sample()` is cheap, but it still takes the collector lock, and the slow
/// thread can hold it while a platform tool runs. Doing the wait on the
/// blocking pool keeps a heartbeat from stalling task polling.
async fn sample_off_thread(collector: SharedTelemetry) -> Option<mesh_types::NodeCapabilities> {
    tokio::task::spawn_blocking(move || sample_cached(&collector))
        .await
        .ok()
}

/// Keep the shared collector's slow cache fresh without blocking the runtime.
///
/// Returns the thread handle so a caller (or a test) can join it. The thread
/// exits once `shutdown` flips to `true`, which is the same signal the agent
/// loop watches.
fn spawn_slow_telemetry(
    collector: SharedTelemetry,
    shutdown: watch::Receiver<bool>,
) -> Option<std::thread::JoinHandle<()>> {
    let spawned = std::thread::Builder::new()
        .name("mesh-slow-telemetry".into())
        .spawn(move || loop {
            if *shutdown.borrow() {
                return;
            }
            refresh_slow_cached(&collector);
            // Refresh roughly every 30 s, waking often enough to stop promptly.
            let mut waited = Duration::ZERO;
            while waited < SLOW_TELEMETRY_REFRESH {
                if *shutdown.borrow() {
                    return;
                }
                std::thread::sleep(SHUTDOWN_TICK);
                waited += SHUTDOWN_TICK;
            }
        });
    match spawned {
        Ok(handle) => Some(handle),
        Err(error) => {
            // Without the thread heartbeats still carry CPU/memory; the slow
            // fields stay absent rather than being invented.
            tracing::warn!(%error, "could not start the slow telemetry thread");
            None
        }
    }
}

#[derive(Debug, Clone)]
pub struct AgentConfig {
    pub coordinator_url: String,
    pub node_id: Option<String>,
    pub display_name: String,
    pub role: String,
    pub heartbeat_ms: u64,
    pub poll_ms: u64,
    /// Jobs run at the same time. Open windows are not counted: one can stay
    /// open all day, mostly idle.
    pub max_jobs: usize,
}

impl AgentConfig {
    pub fn new(coordinator_url: impl Into<String>, display_name: impl Into<String>) -> Self {
        Self {
            coordinator_url: coordinator_url.into(),
            node_id: None,
            display_name: display_name.into(),
            role: "WORKER".into(),
            heartbeat_ms: 5_000,
            poll_ms: 1_000,
            max_jobs: 1,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AgentHandle {
    pub node_id: String,
    /// Flips to `true` when the host dissolves the room and the agent leaves.
    /// A `--worker` process waits on this as well as Ctrl-C, so "disconnected"
    /// means the process ends rather than idling.
    pub left: watch::Receiver<bool>,
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(180))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

/// Runtimes this daemon declares to the coordinator.
///
/// `run_llm` serves an `llm` task through an OpenAI-compatible endpoint: either
/// one the submitting device advertised in `payload.endpoints`, or a local
/// `llama-server` this daemon auto-starts from a discovered `.gguf`. The host
/// therefore does not need a model installed to execute the task, so `llm` is
/// always advertised.
///
/// This is a declaration of capability, not a gate. `node_matches_runtime`
/// already accepts any workload for a node advertising `native`, so an `llm`
/// task was never blocked by its absence; this makes the report truthful and
/// keeps the gate meaningful if the `native` wildcard is ever tightened.
fn advertised_capabilities(
    mut caps: mesh_types::NodeCapabilities,
) -> mesh_types::NodeCapabilities {
    if !caps.runtimes.iter().any(|r| r.eq_ignore_ascii_case("llm")) {
        caps.runtimes.push("llm".to_string());
    }
    // Publishing the RPC device is what lets another node split a model onto
    // this one. Absent when llama.cpp's RPC server is not installed, because a
    // device that is not listening must not be offered as a target.
    caps.rpc_endpoint = crate::rpc_device::endpoint();
    // What this device has installed, so the router never sends it a job it
    // cannot run.
    for label in crate::router::installed_tool_labels() {
        if !caps.runtimes.contains(label) {
            caps.runtimes.push(label.clone());
        }
    }
    caps
}

/// Register this node and start the long-running agent loop.
///
/// The telemetry collector is created once and shared with [`run_loop`], which
/// is what lets a heartbeat report the battery/thermal/GPU values the slow
/// probe thread cached.
pub async fn start_agent(cfg: AgentConfig, shutdown: watch::Receiver<bool>) -> Result<AgentHandle> {
    let collector = shared_telemetry();
    let caps = advertised_capabilities(
        sample_off_thread(Arc::clone(&collector))
            .await
            .unwrap_or_default(),
    );
    let body = json!({
        "node_id": cfg.node_id,
        "display_name": cfg.display_name,
        "role": cfg.role,
        "public_key": "",
        "capabilities": caps,
    });

    let resp = client()
        .post(format!("{}/api/v1/worker/register", cfg.coordinator_url))
        .json(&body)
        .send()
        .await
        .map_err(|e| anyhow!("cannot reach coordinator: {e}"))?
        .error_for_status()
        .map_err(|e| anyhow!("coordinator rejected registration: {e}"))?;

    let reg: Value = resp.json().await?;
    let node_id = reg
        .get("node_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("coordinator did not return node_id"))?
        .to_string();

    tracing::info!(node = %node_id, coordinator = %cfg.coordinator_url, "agent registered");

    let cfg2 = cfg.clone();
    let node2 = node_id.clone();
    let (left_tx, left_rx) = watch::channel(false);
    tokio::spawn(async move {
        if run_loop(cfg2, node2, shutdown, collector).await {
            // Report the reason to whoever awaited the handle, and to the
            // shutdown watcher main() is listening on.
            let _ = left_tx.send(true);
        }
    });

    Ok(AgentHandle {
        node_id,
        left: left_rx,
    })
}

/// Run the heartbeat/poll loop until shutdown. Returns `true` when the room was
/// dissolved by the host, which is the case the caller must react to.
async fn run_loop(
    cfg: AgentConfig,
    node_id: String,
    mut shutdown: watch::Receiver<bool>,
    collector: SharedTelemetry,
) -> bool {
    let http = client();
    let mut hb = tokio::time::interval(Duration::from_millis(cfg.heartbeat_ms));
    let mut poll = tokio::time::interval(Duration::from_millis(cfg.poll_ms));
    hb.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    // Seed the heartbeat with a real sample, then let the dedicated thread fill
    // the slow caches every 30 s. The heartbeat path only reads them.
    let mut last_caps = advertised_capabilities(
        sample_off_thread(Arc::clone(&collector))
            .await
            .unwrap_or_default(),
    );
    spawn_slow_telemetry(Arc::clone(&collector), shutdown.clone());

    // Everything running here. A job is asked for only while there is room for
    // it, so none is claimed that this device cannot start.
    let mut inflight = tokio::task::JoinSet::<bool>::new();
    let mut jobs = 0usize;

    // Set when the coordinator says the host dissolved the room. Checked at the
    // top of the loop so the `continue`s in the poll branch cannot skip it.
    let mut room_closed = false;

    loop {
        if room_closed {
            tracing::info!(node = %node_id, "the host closed this room; worker leaving");
            return true;
        }
        // Reap a finished task before anything else, so its slot frees up
        // promptly and a panic is reported rather than silently swallowed.
        // This runs on every iteration, including the `continue` taken when a
        // poll is skipped while a task is in flight.
        while let Some(ended) = inflight.try_join_next() {
            match ended {
                Ok(window) => jobs -= usize::from(!window),
                Err(e) => {
                    tracing::warn!(node = %node_id, "task runner ended abnormally: {e}");
                    jobs = jobs.saturating_sub(1);
                }
            }
        }

        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    tracing::info!(node = %node_id, "agent shutting down");
                    return false;
                }
            }
            _ = hb.tick() => {
                if let Some(caps) = sample_off_thread(Arc::clone(&collector)).await {
                    last_caps = advertised_capabilities(caps);
                }
                let body = json!({
                    "node_id": node_id,
                    "rtt_ms": 0.0,
                    "capabilities": last_caps,
                });
                match http
                    .post(format!("{}/api/v1/worker/heartbeat", cfg.coordinator_url))
                    .json(&body)
                    .send()
                    .await
                {
                    Ok(r) => {
                        if let Ok(v) = r.json::<Value>().await {
                            // `closed` is deliberate: the host ended the network.
                            // Re-registering here would recreate the room it just
                            // deleted, so the only correct answer is to leave.
                            if v.get("cluster_status").and_then(Value::as_str) == Some("closed") {
                                room_closed = true;
                                continue;
                            }
                            if v.get("ok").and_then(|b| b.as_bool()) == Some(false) {
                                tracing::warn!(node = %node_id, "coordinator lost our registration; re-registering");
                                let _ = re_register(&http, &cfg, &node_id, &collector).await;
                            }
                        }
                    }
                    Err(e) => tracing::warn!(node = %node_id, "heartbeat failed: {e}"),
                }
            }
            _ = poll.tick() => {
                if jobs >= cfg.max_jobs.max(1) {
                    // Polling now would claim a task that cannot start, and the
                    // coordinator would count it as a stalled attempt.
                    continue;
                }
                let body = json!({ "node_id": node_id });
                let resp = match http
                    .post(format!("{}/api/v1/worker/next", cfg.coordinator_url))
                    .json(&body)
                    .send()
                    .await
                {
                    Ok(r) => r,
                    Err(e) => {
                        tracing::warn!(node = %node_id, "poll failed: {e}");
                        continue;
                    }
                };
                let Ok(v) = resp.json::<Value>().await else { continue };
                let Some(task) = v.get("task").filter(|t| !t.is_null()).cloned() else { continue };

                // Run the task on its own future rather than inline. A generation
                // can take minutes; if the body ran here the loop could not
                // heartbeat, the coordinator would stop seeing this node as live,
                // and the task would be requeued while its answer was still
                // being produced. Spawning keeps heartbeat and poll responsive.
                let http_task = http.clone();
                let coordinator_url = cfg.coordinator_url.clone();
                let node_for_task = node_id.clone();
                let window = task["payload"]["window"] == true;
                jobs += usize::from(!window);
                inflight.spawn(async move {
                    run_one_task(http_task, coordinator_url, node_for_task, task).await;
                    window
                });
            }
        }
    }
}

/// Pull, execute and report exactly one task.
///
/// Resolves once the coordinator says this task was cancelled.
async fn cancelled(http: &reqwest::Client, coordinator_url: &str, task_id: &str) {
    let url = format!(
        "{}/api/v1/tasks/{task_id}",
        coordinator_url.trim_end_matches('/')
    );
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let Ok(response) = http.get(&url).send().await else {
            continue;
        };
        let task: Value = response.json().await.unwrap_or(Value::Null);
        if task["state"] == "CANCELLED" {
            return;
        }
    }
}

/// Split out of `run_loop` so it can run concurrently with the heartbeat. The
/// task body is the same as before: stage inputs, execute, upload outputs, then
/// POST the completion with the fence that authorises this attempt.
async fn run_one_task(
    http: reqwest::Client,
    coordinator_url: String,
    node_id: String,
    task: Value,
) {
    let task_id = task.get("task_id").and_then(|s| s.as_str()).unwrap_or("").to_string();
    let workload = task
        .get("workload_type")
        .and_then(|s| s.as_str())
        .unwrap_or("native")
        .to_string();
    let payload = task.get("payload").cloned().unwrap_or_else(|| json!({}));
    let timeout_ms = task.get("timeout_ms").and_then(|v| v.as_u64()).unwrap_or(120_000);
    // The fence that authorises this attempt. It is sent back with the
    // completion so a re-issued task refuses this worker's result instead of
    // overwriting the newer one.
    let fencing_token = task.get("fencing_token").cloned().unwrap_or(Value::Null);
    let started = std::time::Instant::now();

    tracing::info!(task = %task_id, workload = %workload, "executing task");

    // The task directory holds this job's inputs and its output.
    // Anything wrong with the files is reported before the job runs,
    // so a render cannot "succeed" because its scene was missing.
    let mut artifacts: Vec<Value> = Vec::new();
    let (outcome, work_dir) = match crate::transfer::prepare_work_dir(&task_id) {
        Ok(dir) => {
            match crate::transfer::download_inputs(
                &http,
                &coordinator_url,
                &task_id,
                &payload,
                &dir,
            )
            .await
            {
                Ok(_staged) => {
                    // Dropping the run kills the process, so a cancel from
                    // the submitter really stops a long-running job.
                    let outcome = tokio::select! {
                        outcome = execute_task_in(&workload, &payload, timeout_ms, Some(&dir)) => outcome,
                        () = cancelled(&http, &coordinator_url, &task_id) => ExecOutcome {
                            success: false,
                            result: Value::Null,
                            error: Some("cancelled".into()),
                        },
                    };
                    (outcome, Some(dir))
                }
                Err(e) => (
                    ExecOutcome {
                        success: false,
                        result: Value::Null,
                        error: Some(format!("could not stage the task's inputs: {e}")),
                    },
                    Some(dir),
                ),
            }
        }
        Err(e) => (
            ExecOutcome {
                success: false,
                result: Value::Null,
                error: Some(format!("could not create a task directory: {e}")),
            },
            None,
        ),
    };
    let duration_ms = started.elapsed().as_millis() as u64;

    // Collect the products before the directory is removed. A failed
    // job still uploads what it managed to write, because a partial
    // frame range is useful evidence.
    if let Some(dir) = &work_dir {
        artifacts = crate::transfer::upload_outputs(
            &http,
            &coordinator_url,
            &task_id,
            &payload,
            dir,
        )
        .await;
    }

    let mut result = outcome.result;
    if !artifacts.is_empty() {
        if let Some(obj) = result.as_object_mut() {
            obj.insert("artifacts".into(), Value::Array(artifacts.clone()));
        }
    }

    let body = json!({
        "node_id": node_id,
        "task_id": task_id,
        "success": outcome.success,
        "result": result,
        "error": outcome.error,
        "duration_ms": duration_ms,
        "fencing_token": fencing_token,
    });
    if let Err(e) = http
        .post(format!("{}/api/v1/worker/complete", coordinator_url))
        .json(&body)
        .send()
        .await
    {
        tracing::warn!(task = %task_id, "failed to report completion: {e}");
    }
}

async fn re_register(
    http: &reqwest::Client,
    cfg: &AgentConfig,
    node_id: &str,
    collector: &SharedTelemetry,
) -> Result<()> {
    // Same advertisement as the first registration: a node that re-registers
    // must not quietly stop offering its split target.
    let caps = advertised_capabilities(
        sample_off_thread(Arc::clone(collector))
            .await
            .unwrap_or_default(),
    );
    let body = json!({
        "node_id": node_id,
        "display_name": cfg.display_name,
        "role": cfg.role,
        "public_key": "",
        "capabilities": caps,
    });
    http.post(format!("{}/api/v1/worker/register", cfg.coordinator_url))
        .json(&body)
        .send()
        .await?
        .error_for_status()?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct ExecOutcome {
    pub success: bool,
    pub result: Value,
    pub error: Option<String>,
}

/// The first non-empty line of a child's stderr, for a failure message.
///
/// A bare "exited with 1" leaves the user with nothing to act on; the process
/// almost always said why, and that text was being thrown away.
fn exit_reason(kind: &str, code: i32, stderr: &str) -> String {
    match stderr.lines().map(str::trim).find(|l| !l.is_empty()) {
        Some(line) => format!("{kind} exited with {code}: {line}"),
        None => format!("{kind} exited with {code} and wrote nothing to stderr"),
    }
}

/// Execute one task according to its workload type.
pub async fn execute_task(workload: &str, payload: &Value, timeout_ms: u64) -> ExecOutcome {
    execute_task_in(workload, payload, timeout_ms, None).await
}

/// Same, but with a working directory that holds the task's staged inputs and
/// receives the files it produces.
pub async fn execute_task_in(
    workload: &str,
    payload: &Value,
    timeout_ms: u64,
    work_dir: Option<&std::path::Path>,
) -> ExecOutcome {
    match workload.to_lowercase().as_str() {
        "python" => run_python(payload, timeout_ms, work_dir).await,
        // A split is still an LLM run: it is the same work with the model's
        // layers on more than one device, so it belongs to the same runner.
        "llm" | "distributed_llm" | "model_serving" => {
            run_llm(payload, timeout_ms, work_dir).await
        }
        "harness" | "thevel" | "agent" => run_harness(payload, timeout_ms).await,
        "render" => run_render(payload, timeout_ms, work_dir).await,
        // Training is a real job on real data; it is not a separate scheduler.
        "train" => run_train(payload, timeout_ms, work_dir).await,
        "wasm" => ExecOutcome {
            success: false,
            result: Value::Null,
            error: Some("this build has no WASM runtime enabled".into()),
        },
        // Framework adapters: Mesh-Compute orchestrates the real cluster tools
        // instead of reimplementing them.
        "spark" => run_framework("spark", payload, timeout_ms, work_dir).await,
        "ray" => run_framework("ray", payload, timeout_ms, work_dir).await,
        "hadoop" => run_framework("hadoop", payload, timeout_ms, work_dir).await,
        "docker" | "container" => run_framework("docker", payload, timeout_ms, work_dir).await,
        "stream" => run_framework("stream", payload, timeout_ms, work_dir).await,
        _ => run_native(payload, timeout_ms, work_dir).await,
    }
}

/// Run an external framework/orchestration CLI as an adapter.
///
/// `payload.program` + `payload.args` is the universal escape hatch; otherwise
/// the argv is built from the documented template for the framework. Nothing is
/// simulated: if the tool is missing, the task fails with the real OS error.
/// `payload.env` as key/value pairs. Used by every adapter that can honour it.
fn env_pairs(payload: &Value) -> Vec<(String, String)> {
    payload
        .get("env")
        .and_then(|v| v.as_object())
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

fn apply_env(
    exec: mesh_runtime_native::NativeTaskExecutor,
    payload: &Value,
) -> mesh_runtime_native::NativeTaskExecutor {
    env_pairs(payload)
        .into_iter()
        .fold(exec, |e, (k, v)| e.with_env(k, v))
}

fn apply_env_py(
    exec: mesh_runtime_python::PythonExecutor,
    payload: &Value,
) -> mesh_runtime_python::PythonExecutor {
    env_pairs(payload)
        .into_iter()
        .fold(exec, |e, (k, v)| e.with_env(k, v))
}

async fn run_framework(
    kind: &str,
    payload: &Value,
    timeout_ms: u64,
    work_dir: Option<&std::path::Path>,
) -> ExecOutcome {
    let strings = |key: &str| -> Vec<String> {
        payload
            .get(key)
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };

    // Windows ships the Hadoop and Spark launchers as `.cmd` wrappers; the
    // candidate list below retries an extensionless name through `cmd /C`,
    // because CreateProcess cannot start a batch file directly.

    let (program, args): (String, Vec<String>) = if let Some(program) =
        payload.get("program").and_then(|v| v.as_str())
    {
        (program.to_string(), strings("args"))
    } else {
        match kind {
            "spark" => {
                let mut args = Vec::new();
                if let Some(master) = payload.get("master").and_then(|v| v.as_str()) {
                    args.push("--master".to_string());
                    args.push(master.to_string());
                }
                if let Some(main) = payload.get("class").and_then(|v| v.as_str()) {
                    args.push("--class".to_string());
                    args.push(main.to_string());
                }
                for kv in strings("conf") {
                    args.push("--conf".to_string());
                    args.push(kv);
                }
                for jar in strings("jars") {
                    args.push("--jars".to_string());
                    args.push(jar);
                }
                let app = payload
                    .get("app")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                if app.is_empty() {
                    return ExecOutcome {
                        success: false,
                        result: Value::Null,
                        error: Some("spark adapter needs payload.app (or payload.program)".into()),
                    };
                }
                args.push(app);
                args.extend(strings("args"));
                ("spark-submit".to_string(), args)
            }
            "ray" => {
                let mut args = vec!["job".to_string(), "submit".to_string()];
                if let Some(address) = payload.get("address").and_then(|v| v.as_str()) {
                    args.push("--address".to_string());
                    args.push(address.to_string());
                }
                let command: Vec<String> = strings("command");
                let command = if command.is_empty() {
                    strings("args")
                } else {
                    command
                };
                if command.is_empty() {
                    return ExecOutcome {
                        success: false,
                        result: Value::Null,
                        error: Some("ray adapter needs payload.command (or payload.program)".into()),
                    };
                }
                args.push("--".to_string());
                args.extend(command);
                ("ray".to_string(), args)
            }
            "hadoop" => {
                let jar = payload
                    .get("jar")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                if jar.is_empty() {
                    return ExecOutcome {
                        success: false,
                        result: Value::Null,
                        error: Some("hadoop adapter needs payload.jar (or payload.program)".into()),
                    };
                }
                let mut args = vec!["jar".to_string(), jar.to_string()];
                if let Some(main) = payload.get("main").and_then(|v| v.as_str()) {
                    args.push(main.to_string());
                }
                args.extend(strings("args"));
                ("hadoop".to_string(), args)
            }
            "docker" => {
                let image = payload
                    .get("image")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                if image.is_empty() {
                    return ExecOutcome {
                        success: false,
                        result: Value::Null,
                        error: Some("docker adapter needs payload.image (or payload.program)".into()),
                    };
                }
                let mut args = vec!["run".to_string(), "--rm".to_string()];
                for mount in strings("volumes") {
                    args.push("-v".to_string());
                    args.push(mount);
                }
                for env in strings("env") {
                    args.push("-e".to_string());
                    args.push(env);
                }
                args.push(image.to_string());
                args.extend(strings("args"));
                ("docker".to_string(), args)
            }
            _ => {
                let command = payload
                    .get("command")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                if command.is_empty() {
                    return ExecOutcome {
                        success: false,
                        result: Value::Null,
                        error: Some(format!(
                            "{kind} adapter needs payload.command (or payload.program)"
                        )),
                    };
                }
                (command, strings("args"))
            }
        }
    };

    let started = std::time::Instant::now();

    // Per-task environment. Framework toolchains disagree about which JDK they
    // run on (Spark 4 needs 17+, Hadoop 3.3 wants 8/11) and Windows tools need
    // their own HOME/PATH entries, so the adapter sets exactly what the job
    // asks for instead of freezing one global environment for every task.
    const PATH_SEP: &str = if cfg!(windows) { ";" } else { ":" };
    let path_prepend: Vec<String> = payload
        .get("path_prepend")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let extra_env: Vec<(String, String)> = payload
        .get("env")
        .and_then(|v| v.as_object())
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default();

    let prepare = |cmd: &mut tokio::process::Command| {
        if let Some(dir) = work_dir {
            cmd.current_dir(dir);
        }
        if !path_prepend.is_empty() {
            let mut entries = path_prepend.clone();
            if let Some(existing) = std::env::var_os("PATH") {
                entries.push(existing.to_string_lossy().to_string());
            }
            cmd.env("PATH", entries.join(PATH_SEP));
        }
        for (key, value) in &extra_env {
            cmd.env(key, value);
        }
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
    };

    // Windows only resolves an extension-less name to `*.exe`, so a toolchain
    // that ships `spark-submit.cmd` or `hadoop.cmd` cannot be spawned by name.
    // Those get one retry through `cmd /c`, exactly how a person would run them.
    let mut candidates: Vec<(String, Vec<String>)> = vec![(program.clone(), args.clone())];
    #[cfg(windows)]
    if !program.contains('\\') && !program.contains('/') {
        let mut wrapped = vec!["/c".to_string(), program.clone()];
        wrapped.extend(args.iter().cloned());
        candidates.push(("cmd".to_string(), wrapped));
    }

    let timeout = Duration::from_millis(timeout_ms.clamp(5_000, 6 * 60 * 60 * 1_000));
    let mut last_error: Option<std::io::Error> = None;
    for (index, (exe, argv)) in candidates.iter().enumerate() {
        let mut cmd = tokio::process::Command::new(exe);
        cmd.args(argv);
        prepare(&mut cmd);
        match tokio::time::timeout(timeout, cmd.output()).await {
            Ok(Ok(output)) => {
                let stdout = truncate(&String::from_utf8_lossy(&output.stdout));
                let stderr = truncate(&String::from_utf8_lossy(&output.stderr));
                let code = output.status.code();
                return ExecOutcome {
                    success: output.status.success(),
                    result: json!({
                        "adapter": kind,
                        "program": program,
                        "args": args,
                        "exit_code": code,
                        "stdout": stdout,
                        "stderr": stderr,
                        "duration_ms": started.elapsed().as_millis() as u64,
                    }),
                    error: if output.status.success() {
                        None
                    } else {
                        Some(format!(
                            "{kind} exited with {code:?}: {}",
                            stderr.lines().next().unwrap_or("no stderr")
                        ))
                    },
                };
            }
            Ok(Err(e)) => {
                let not_found = e.kind() == std::io::ErrorKind::NotFound;
                last_error = Some(e);
                if not_found && index + 1 < candidates.len() {
                    continue;
                }
                break;
            }
            Err(_) => {
                return ExecOutcome {
                    success: false,
                    result: Value::Null,
                    error: Some(format!(
                        "{kind} adapter timed out after {} ms",
                        timeout.as_millis()
                    )),
                }
            }
        }
    }

    let detail = last_error
        .map(|e| e.to_string())
        .unwrap_or_else(|| "no runnable command was produced".to_string());
    ExecOutcome {
        success: false,
        result: Value::Null,
        error: Some(format!(
            "{kind} adapter could not start `{program}`: {detail}. Install it or send payload.program."
        )),
    }
}

/// Run a program that stays on its owner's disk.
async fn run_guest(ticket: &Value, timeout_ms: u64) -> ExecOutcome {
    let failed = |error: String| ExecOutcome { success: false, result: Value::Null, error: Some(error) };
    let ticket: mesh_guest::Ticket = match serde_json::from_value(ticket.clone()) {
        Ok(ticket) => ticket,
        Err(error) => return failed(format!("unreadable job ticket: {error}")),
    };
    let base = mesh_guest::store_folder();
    let started = std::time::Instant::now();
    let helper = match std::env::current_exe() {
        Ok(exe) => exe.with_file_name("mesh-guest.exe"),
        Err(error) => return failed(format!("cannot start: {error}")),
    };
    let run = mesh_guest::runner::run(&ticket, &base, &helper, crate::guest_view::show);
    match tokio::time::timeout(Duration::from_millis(timeout_ms), run).await {
        Err(_) => failed(format!("stopped after {timeout_ms} ms")),
        Ok(Err(error)) => failed(error.to_string()),
        Ok(Ok(done)) => {
            let lost = !done.problems.is_empty();
            ExecOutcome {
                success: done.exit_code == 0 && !lost,
                result: json!({
                    "exit_code": done.exit_code,
                    "stdout": truncate(&done.stdout_tail),
                    "stderr": truncate(&done.stderr_tail),
                    "duration_ms": started.elapsed().as_millis() as u64,
                }),
                error: if lost {
                    Some(format!("some files could not be sent back: {}", done.problems.join("; ")))
                } else if done.exit_code != 0 {
                    Some(exit_reason("program", done.exit_code, &done.stderr_tail))
                } else {
                    None
                },
            }
        }
    }
}

async fn run_native(
    payload: &Value,
    timeout_ms: u64,
    work_dir: Option<&std::path::Path>,
) -> ExecOutcome {
    if let Some(ticket) = payload.get("guest") {
        return run_guest(ticket, timeout_ms).await;
    }
    let mut exec = mesh_runtime_native::NativeTaskExecutor::new(timeout_ms);
    if let Some(dir) = work_dir {
        exec = exec.with_current_dir(dir);
    }
    exec = apply_env(exec, payload);
    if let Some(program) = payload.get("program").and_then(|v| v.as_str()) {
        let args: Vec<String> = payload
            .get("args")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        // A program that travelled with the job sits in the work directory, and
        // the OS does not look there for a relative name.
        let carried = program
            .strip_prefix("./")
            .zip(work_dir)
            .map(|(rest, dir)| dir.join(rest).to_string_lossy().into_owned());
        let program = carried.as_deref().unwrap_or(program);
        return match exec.execute_program(program, &refs).await {
            Ok(r) => ExecOutcome {
                success: r.exit_code == 0,
                result: json!({
                    "exit_code": r.exit_code,
                    "stdout": truncate(&r.stdout),
                    "stderr": truncate(&r.stderr),
                    "duration_ms": r.duration_ms,
                }),
                error: if r.exit_code == 0 {
                    None
                } else {
                    Some(exit_reason("program", r.exit_code, &r.stderr))
                },
            },
            Err(e) => ExecOutcome {
                success: false,
                result: Value::Null,
                error: Some(e.to_string()),
            },
        };
    }

    let command = match payload.get("command").and_then(|v| v.as_str()) {
        Some(c) if !c.trim().is_empty() => c,
        _ => {
            return ExecOutcome {
                success: false,
                result: Value::Null,
                error: Some("payload.command is required for native tasks".into()),
            }
        }
    };

    // `command` is a whole shell string, so `args` has nothing to attach to.
    // Refusing is the only honest option: silently dropping the args would run
    // a different program than the caller asked for. `{"command": "cmd",
    // "args": ["/c", "..."]}` is the usual shape of that mistake, and bare
    // `cmd` then waits on stdin until the timeout fires.
    let stray_args = payload
        .get("args")
        .and_then(|v| v.as_array())
        .is_some_and(|a| !a.is_empty());
    if stray_args {
        return ExecOutcome {
            success: false,
            result: Value::Null,
            error: Some(
                "payload.args cannot be combined with payload.command. Send either \
                 {\"program\": ..., \"args\": [...]} or a single {\"command\": \"...\"} string."
                    .into(),
            ),
        };
    }

    match exec.execute(command).await {
        Ok(r) => ExecOutcome {
            success: r.exit_code == 0,
            result: json!({
                "exit_code": r.exit_code,
                "stdout": truncate(&r.stdout),
                "stderr": truncate(&r.stderr),
                "duration_ms": r.duration_ms,
            }),
            error: if r.exit_code == 0 {
                None
            } else {
                Some(exit_reason("program", r.exit_code, &r.stderr))
            },
        },
        Err(e) => ExecOutcome {
            success: false,
            result: Value::Null,
            error: Some(e.to_string()),
        },
    }
}

async fn run_python(
    payload: &Value,
    timeout_ms: u64,
    work_dir: Option<&std::path::Path>,
) -> ExecOutcome {
    let mut exec = mesh_runtime_python::PythonExecutor::new(timeout_ms);
    if let Some(dir) = work_dir {
        exec = exec.with_current_dir(dir);
    }
    exec = apply_env_py(exec, payload);
    let result = if let Some(code) = payload.get("code").and_then(|v| v.as_str()) {
        exec.run_code(code).await
    } else if let Some(file) = payload.get("file").and_then(|v| v.as_str()) {
        let args: Vec<String> = payload
            .get("args")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        exec.run_file_with_args(file, &refs).await
    } else if payload.get("program").is_some() {
        return run_native(payload, timeout_ms, work_dir).await;
    } else {
        return ExecOutcome {
            success: false,
            result: Value::Null,
            error: Some("payload.code or payload.file is required for python tasks".into()),
        };
    };

    match result {
        Ok(r) => ExecOutcome {
            success: r.exit_code == 0,
            result: json!({
                "exit_code": r.exit_code,
                "stdout": truncate(&r.stdout),
                "stderr": truncate(&r.stderr),
                "duration_ms": r.duration_ms,
            }),
            error: if r.exit_code == 0 {
                None
            } else {
                Some(exit_reason("python", r.exit_code, &r.stderr))
            },
        },
        Err(e) => ExecOutcome {
            success: false,
            result: Value::Null,
            error: Some(e.to_string()),
        },
    }
}

async fn run_llm(
    payload: &Value,
    timeout_ms: u64,
    work_dir: Option<&std::path::Path>,
) -> ExecOutcome {
    run_llm_with_policy(payload, timeout_ms, work_dir, crate::llm::ChatPolicy::default()).await
}

/// Test seam for [`run_llm`]: the same body with the ambient fallbacks
/// (local port discovery, auto-starting `llama-server`, direct CLI) selectable.
/// Production always passes [`crate::llm::ChatPolicy::default`], so tests can
/// measure only the endpoints they supplied without depending on what happens
/// to be listening on this machine.
async fn run_llm_with_policy(
    payload: &Value,
    timeout_ms: u64,
    work_dir: Option<&std::path::Path>,
    policy: crate::llm::ChatPolicy,
) -> ExecOutcome {
    let prompt = payload
        .get("prompt")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if prompt.is_empty() {
        if payload.get("program").is_some() {
            return run_native(payload, timeout_ms, work_dir).await;
        }
        return ExecOutcome {
            success: false,
            result: Value::Null,
            error: Some("payload.prompt is required for llm tasks".into()),
        };
    }

    // Endpoint, key and model come from the coordinator's LLM settings: a
    // model announced by another device is used automatically.
    let payload_model = payload.get("model").and_then(|v| v.as_str());
    let max_tokens = payload
        .get("max_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(512)
        .clamp(1, 8192) as u32;
    let mut extra_endpoints: Vec<String> = Vec::new();
    if let Some(arr) = payload.get("endpoints").and_then(|v| v.as_array()) {
        for v in arr {
            if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                extra_endpoints.push(s.to_string());
            }
        }
    }
    for key in ["endpoint", "lan_endpoint", "base_url"] {
        if let Some(s) = payload.get(key).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
            extra_endpoints.push(s.to_string());
        }
    }

    // A task that carries RPC devices is a layer split: the coordinator named
    // the machines that will hold the layers, so no single endpoint is asked.
    // This runs before the endpoint path because there is no endpoint yet -
    // the server that answers does not exist until these devices are joined.
    if let Some(rpc) = payload.get("rpc_endpoints").and_then(|v| v.as_array()) {
        let devices: Vec<String> = rpc
            .iter()
            .filter_map(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if !devices.is_empty() {
            let Some(model_path) = payload
                .get("model_path")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return ExecOutcome {
                    success: false,
                    result: Value::Null,
                    error: Some(
                        "this task asked for a layer split but named no model_path, so there is \
                         nothing to divide between the devices"
                            .into(),
                    ),
                };
            };
            let started = std::time::Instant::now();
            let split = tokio::time::timeout(
                Duration::from_millis(timeout_ms.clamp(10_000, 30 * 60 * 1_000)),
                crate::llm_split::ask(&model_path, &devices, &prompt, max_tokens, timeout_ms),
            )
            .await;
            return match split {
                Ok(Ok(answer)) => ExecOutcome {
                    success: true,
                    result: json!({
                        "response": answer.response,
                        "model": answer.model,
                        "usage": answer.usage,
                        "mechanism": "layer_split",
                        // The placement llama.cpp reported: this is what proves
                        // the layers were divided rather than merely attempted.
                        "placement": answer.placement,
                        "rpc": answer.rpc,
                        "duration_ms": started.elapsed().as_millis() as u64,
                    }),
                    error: None,
                },
                Ok(Err(error)) => ExecOutcome {
                    success: false,
                    result: Value::Null,
                    error: Some(error.to_string()),
                },
                Err(_) => ExecOutcome {
                    success: false,
                    result: Value::Null,
                    error: Some(format!(
                        "the layer split did not produce an answer within {timeout_ms} ms"
                    )),
                },
            };
        }
    }

    let started = std::time::Instant::now();
    // The generation runs under the task's own deadline. Without this a slow or
    // hung llama-server would keep the worker busy past its lease, and the
    // coordinator would requeue a task whose answer is still in flight.
    let generation_ms = timeout_ms.clamp(1_000, 30 * 60 * 1_000);
    let generated = tokio::time::timeout(
        Duration::from_millis(generation_ms),
        crate::llm::chat_with_policy(&prompt, payload_model, max_tokens, &extra_endpoints, policy),
    )
    .await;
    match generated {
        Ok(Ok(value)) => ExecOutcome {
            success: true,
            result: json!({
                "response": value.get("response").cloned().unwrap_or(Value::String(String::new())),
                "model": value.get("model").cloned().unwrap_or(Value::Null),
                "usage": value.get("usage").cloned().unwrap_or(Value::Null),
                "endpoint": value.get("endpoint").cloned().unwrap_or(Value::Null),
                "duration_ms": started.elapsed().as_millis() as u64,
            }),
            error: None,
        },
        Ok(Err(e)) => ExecOutcome {
            success: false,
            result: Value::Null,
            error: Some(e.to_string()),
        },
        Err(_) => ExecOutcome {
            success: false,
            result: Value::Null,
            error: Some(format!(
                "llm generation timed out after {generation_ms} ms; the endpoint never answered"
            )),
        },
    }
}

async fn run_harness(payload: &Value, timeout_ms: u64) -> ExecOutcome {
    match crate::harness::run(payload, timeout_ms).await {
        Ok(exec) => {
            let success = !exec.timed_out && exec.exit_code == Some(0);
            let error = if exec.timed_out {
                Some(format!("harness timed out after {timeout_ms} ms"))
            } else if !success {
                let stderr = exec.stderr.trim();
                Some(if stderr.is_empty() {
                    format!("harness exited with {:?}", exec.exit_code)
                } else {
                    stderr.to_string()
                })
            } else {
                None
            };
            ExecOutcome {
                success,
                result: crate::harness::outcome(exec),
                error,
            }
        }
        Err(e) => ExecOutcome {
            success: false,
            result: Value::Null,
            error: Some(e),
        },
    }
}

/// Rendering lives in its own module because it is a media adapter, not a
/// scheduler concern. Kept here as the dispatch target for `render` tasks.
async fn run_render(
    payload: &Value,
    timeout_ms: u64,
    work_dir: Option<&std::path::Path>,
) -> ExecOutcome {
    crate::adapters::run_render(payload, timeout_ms, work_dir).await
}

async fn run_train(
    payload: &Value,
    timeout_ms: u64,
    work_dir: Option<&std::path::Path>,
) -> ExecOutcome {
    crate::adapters::run_train(payload, timeout_ms, work_dir).await
}
pub(crate) fn truncate(s: &str) -> String {
    if s.len() <= MAX_OUTPUT_BYTES {
        return s.to_string();
    }
    let mut end = MAX_OUTPUT_BYTES;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...[truncated {} bytes]", &s[..end], s.len() - end)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The old agent built a fresh collector on every heartbeat, so a slow
    /// refresh was thrown away before it could be reported. One shared
    /// collector must keep the snapshot: two consecutive samples agree on the
    /// battery, thermal and GPU state even though only the first was preceded
    /// by `refresh_slow`.
    #[test]
    fn shared_collector_keeps_the_slow_snapshot() {
        let collector = shared_telemetry();
        refresh_slow_cached(&collector);

        let first = sample_cached(&collector);
        let second = sample_cached(&collector);

        assert_eq!(first.power.is_some(), second.power.is_some());
        assert_eq!(first.thermal.is_some(), second.thermal.is_some());
        assert_eq!(first.gpus.len(), second.gpus.len());
        // A fresh collector would have reported `None`/empty here; a cached one
        // reports whatever the probe really found (possibly still nothing).
        if let Some(power) = &first.power {
            if let Some(percent) = power.battery_percent {
                assert!(
                    (0.0..=100.0).contains(&percent),
                    "battery percentage out of range: {percent}"
                );
            }
        }
    }

    /// Hardware that cannot report battery/thermal/GPU must stay absent rather
    /// than being guessed at. This is the "never invented" half of the contract.
    #[test]
    fn slow_fields_are_never_fabricated() {
        let collector = shared_telemetry();
        let caps = sample_cached(&collector);
        assert!(caps.power.is_none(), "no probe has run yet");
        assert!(caps.thermal.is_none(), "no probe has run yet");
        assert!(caps.gpus.is_empty(), "no probe has run yet");
    }

    /// The slow thread must exit as soon as the agent loop is told to stop.
    #[test]
    fn slow_telemetry_thread_stops_on_shutdown() {
        let collector = shared_telemetry();
        let (_tx, rx) = watch::channel(true);
        let handle = spawn_slow_telemetry(collector, rx).expect("telemetry thread");

        let (done, wait) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = handle.join();
            let _ = done.send(());
        });
        assert!(
            wait.recv_timeout(Duration::from_secs(5)).is_ok(),
            "the slow telemetry thread did not stop on shutdown"
        );
    }

    #[tokio::test]
    async fn native_command_executes() {
        let outcome = execute_task(
            "native",
            &json!({"command": "echo mesh-real"}),
            10_000,
        )
        .await;
        assert!(outcome.success);
        assert!(outcome.result["stdout"].as_str().unwrap().contains("mesh-real"));
    }

    #[tokio::test]
    async fn missing_command_is_reported() {
        let outcome = execute_task("native", &json!({}), 1_000).await;
        assert!(!outcome.success);
        assert!(outcome.error.unwrap().contains("command"));
    }

    /// `{"command": "cmd", "args": [...]}` used to run bare `cmd` — the args
    /// were dropped, so the child sat on stdin until the timeout and the job
    /// failed 30 seconds later with no hint about why.
    #[tokio::test]
    async fn args_alongside_command_are_refused_rather_than_dropped() {
        let outcome = execute_task(
            "native",
            &json!({"command": "cmd", "args": ["/c", "echo should-not-run"]}),
            5_000,
        )
        .await;
        assert!(!outcome.success);
        let error = outcome.error.unwrap_or_default();
        assert!(error.contains("payload.args"), "{error}");
        assert!(
            outcome.result["stdout"].as_str().unwrap_or_default().is_empty(),
            "the command must not run when its args cannot be applied"
        );
    }

    /// The supported shape: program plus argv, no shell string.
    #[tokio::test]
    async fn native_program_with_args_executes() {
        let payload = if cfg!(windows) {
            json!({"program": "cmd", "args": ["/c", "echo program-path-ok"]})
        } else {
            json!({"program": "echo", "args": ["program-path-ok"]})
        };
        let outcome = execute_task("native", &payload, 10_000).await;
        assert!(outcome.success, "{:?}", outcome.error);
        assert!(outcome.result["stdout"]
            .as_str()
            .unwrap()
            .contains("program-path-ok"));
    }

    #[tokio::test]
    async fn llm_without_prompt_is_reported() {
        let outcome = execute_task("llm", &json!({}), 1_000).await;
        assert!(!outcome.success);
    }

    /// Real check that a framework task can carry its own environment: the
    /// toolchain never has to be installed into the daemon's own environment.
    #[cfg(windows)]
    #[tokio::test]
    async fn framework_env_is_applied() {
        let outcome = execute_task(
            "spark",
            &json!({
                "program": "cmd",
                "args": ["/c", "echo tag=%MESH_FW_TAG%"],
                "env": { "MESH_FW_TAG": "applied" }
            }),
            10_000,
        )
        .await;
        assert!(outcome.success, "{:?}", outcome.error);
        assert!(outcome.result["stdout"]
            .as_str()
            .unwrap()
            .contains("tag=applied"));
    }

    /// Windows only resolves an extension-less name to `*.exe`, so a toolchain
    /// that ships `spark-submit.cmd` or `hadoop.cmd` needs the `cmd /c` retry.
    /// This writes a real `.cmd` launcher onto the task's own PATH and runs it
    /// by its bare name, which is exactly how a Spark job is submitted here.
    #[cfg(windows)]
    #[tokio::test]
    async fn cmd_launcher_is_resolved_from_path() {
        let dir = std::env::temp_dir().join(format!("mesh-cmd-probe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("mesh-probe.cmd");
        std::fs::write(&script, "@echo off\r\necho probe-ran %1\r\n").unwrap();

        let outcome = execute_task(
            "spark",
            &json!({
                "program": "mesh-probe",
                "args": ["arg1"],
                "path_prepend": [dir.to_string_lossy()]
            }),
            10_000,
        )
        .await;

        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            outcome.success,
            "{:?} {}",
            outcome.error, outcome.result
        );
        assert!(outcome.result["stdout"]
            .as_str()
            .unwrap()
            .contains("probe-ran arg1"));
    }

    #[tokio::test]
    async fn truncation_is_safe() {
        let s = "a".repeat(MAX_OUTPUT_BYTES + 100);
        let t = truncate(&s);
        assert!(t.len() < s.len());
    }

    /// The daemon executes `llm` tasks, so it must say so rather than relying on
    /// the `native` wildcard in `node_matches_runtime`.
    #[test]
    fn llm_runtime_is_advertised_once() {
        let caps = mesh_types::NodeCapabilities::default();
        let once = advertised_capabilities(caps);
        assert!(once.runtimes.iter().any(|r| r == "llm"), "{:?}", once.runtimes);

        let twice = advertised_capabilities(once);
        let count = twice.runtimes.iter().filter(|r| *r == "llm").count();
        assert_eq!(count, 1, "the runtime must not be duplicated per heartbeat");
    }

    /// A real end-to-end run of an `llm` task against a local OpenAI-compatible
    /// server: the answer has to land in `result.response`, with the model and
    /// endpoint that produced it, and the payload's `max_tokens` has to reach
    /// the server. This is the shape the coordinator stores as
    /// `result.output.response`.
    #[tokio::test]
    async fn llm_task_returns_the_model_answer() {
        use std::sync::Arc;
        use tokio::sync::Mutex;

        let seen: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
        let recorder = Arc::clone(&seen);

        let app = axum::Router::new()
            .route(
                "/v1/models",
                axum::routing::get(|| async {
                    axum::Json(json!({"data": [{"id": "mesh-test-model"}]}))
                }),
            )
            .route(
                "/v1/chat/completions",
                axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
                    let recorder = Arc::clone(&recorder);
                    async move {
                        let prompt = body["messages"][0]["content"]
                            .as_str()
                            .unwrap_or_default()
                            .to_string();
                        *recorder.lock().await = Some(body.clone());
                        axum::Json(json!({
                            "model": body["model"],
                            "choices": [{
                                "message": { "role": "assistant", "content": format!("echo:{prompt}") }
                            }],
                            "usage": { "total_tokens": 11 }
                        }))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let payload = json!({
            "prompt": "hello mesh",
            "model": "mesh-test-model",
            "max_tokens": 64,
            "endpoints": [endpoint],
        });
        let policy = crate::llm::ChatPolicy {
            discover_local: false,
            auto_start_local: false,
            direct_cli: false,
        };
        let outcome = run_llm_with_policy(&payload, 30_000, None, policy).await;

        assert!(outcome.success, "{:?}", outcome.error);
        assert_eq!(outcome.result["response"], json!("echo:hello mesh"));
        assert_eq!(outcome.result["model"], json!("mesh-test-model"));
        assert_eq!(outcome.result["usage"], json!({"total_tokens": 11}));
        assert!(
            outcome.result["endpoint"].as_str().is_some_and(|e| e.starts_with("http://127.0.0.1")),
            "{:?}",
            outcome.result["endpoint"]
        );

        let request = seen.lock().await.clone().expect("the server saw no chat request");
        assert_eq!(request["max_tokens"], json!(64));
        assert_eq!(request["messages"][0]["content"], json!("hello mesh"));
    }

    /// Nothing listening on the task's endpoint must produce a normal failure
    /// carrying the endpoint that was tried — not a panic, and not a hang.
    #[tokio::test]
    async fn llm_task_with_dead_endpoint_fails_cleanly() {
        // Bind then drop to get a port that is certainly closed on this host.
        let dead = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}", listener.local_addr().unwrap())
        };

        let payload = json!({ "prompt": "will not answer", "endpoints": [dead] });
        let policy = crate::llm::ChatPolicy {
            discover_local: false,
            auto_start_local: false,
            direct_cli: false,
        };
        let started = std::time::Instant::now();
        let outcome = run_llm_with_policy(&payload, 5_000, None, policy).await;

        assert!(!outcome.success);
        let error = outcome.error.unwrap_or_default();
        assert!(error.contains("no LLM answered at"), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "a dead endpoint must fail at the probe, not at the generation timeout"
        );
    }
}
