//! Two ways of acting before work starts, instead of stopping it afterwards.
//!
//! 1. `mesh-launch.exe`, registered by Windows for chosen programs, asks here
//!    over a named pipe whether to run locally or on a peer.
//! 2. llama.cpp reads `LLAMA_ARG_RPC`, so while the switch is on that variable
//!    names the peers and any llama.cpp run splits its layers with them.

use std::path::{Path, PathBuf};
use std::time::Duration;

use mesh_types::AdmissionOutcome;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, watch};

use mesh_algorithms::offload_plan::{self, Device, Limits, Profile, Target};

use crate::app_rules::AppRule;
use crate::control::{evaluate_decision, ControlState};
use crate::{auto_offload, guest, offload};

pub const PIPE: &str = r"\\.\pipe\mesh-agent";
/// Exit code meaning "no device could take it, run it here after all".
pub const RUN_LOCAL: i32 = -999;

/// Frame: 4 bytes of big-endian length, then JSON. Matches `mesh-launch`.
async fn send<W: AsyncWriteExt + Unpin>(pipe: &mut W, value: &Value) -> std::io::Result<()> {
    let body = serde_json::to_vec(value)?;
    pipe.write_all(&(body.len() as u32).to_be_bytes()).await?;
    pipe.write_all(&body).await?;
    pipe.flush().await
}

async fn receive<R: AsyncReadExt + Unpin>(pipe: &mut R) -> std::io::Result<Value> {
    let mut length = [0u8; 4];
    pipe.read_exact(&mut length).await?;
    let length = u32::from_be_bytes(length) as usize;
    if length > 1024 * 1024 {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut body = vec![0; length];
    pipe.read_exact(&mut body).await?;
    Ok(serde_json::from_slice(&body)?)
}

fn decision(action: &str) -> Value {
    json!({ "action": action, "job_name": null, "memory_limit_bytes": null, "remote_task_id": null })
}

#[cfg(windows)]
pub async fn serve_pipe(state: ControlState) {
    use tokio::net::windows::named_pipe::ServerOptions;
    if !state.config.auto_offload.enabled {
        return;
    }
    // One owner, so no other process can answer for this agent.
    let mut server = match ServerOptions::new().first_pipe_instance(true).create(PIPE) {
        Ok(server) => server,
        Err(error) => {
            tracing::warn!(%error, "launch decisions unavailable");
            return;
        }
    };
    loop {
        if server.connect().await.is_err() {
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        }
        let Ok(next) = ServerOptions::new().create(PIPE) else {
            return;
        };
        let pipe = std::mem::replace(&mut server, next);
        tokio::spawn(answer(state.clone(), pipe));
    }
}

#[cfg(not(windows))]
pub async fn serve_pipe(_state: ControlState) {}

/// Decide one launch and, if it goes to a peer, carry it through.
#[cfg(windows)]
async fn answer(state: ControlState, mut pipe: tokio::net::windows::named_pipe::NamedPipeServer) {
    let Ok(request) = receive(&mut pipe).await else {
        return;
    };
    let Some((job, mut live)) = plan(&state, &request).await else {
        let _ = send(&mut pipe, &decision("local")).await;
        // Keep the pipe until the shim has read the answer.
        let _ = tokio::time::timeout(Duration::from_secs(2), pipe.read_u8()).await;
        return;
    };
    // Only a shim that answers is still waiting. One that gave up has already
    // run the program here.
    let sent_answer = send(&mut pipe, &decision("remote")).await;
    let ack = tokio::time::timeout(Duration::from_secs(5), receive(&mut pipe)).await;
    if !matches!(ack, Ok(Ok(Value::Bool(true)))) {
        tracing::warn!(?sent_answer, ?ack, "the launcher stopped waiting; not sending the job");
        let _ = std::fs::remove_dir_all(job.cwd.join(OUTSIDE));
        return;
    }
    let (tx, mut rx) = mpsc::channel::<axum::body::Bytes>(32);
    let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let (cancel, cancel_rx) = watch::channel(false);
    let (mut from_shim, mut pipe) = tokio::io::split(pipe);
    // The shim's end closes when the user presses Ctrl+C
    // or shuts the terminal, and then the job must stop on the peer too.
    let asking = std::sync::Arc::<std::sync::Mutex<Option<mpsc::Sender<axum::body::Bytes>>>>::default();
    let answers = asking.clone();
    let watch_shim = tokio::spawn(async move {
        // Only what was typed, when the program asked for it.
        while let Ok(typed) = receive(&mut from_shim).await {
            let to = answers.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let (Some(to), Ok(bytes)) = (to, serde_json::from_value::<Vec<u8>>(typed)) {
                let _ = to.send(bytes.into()).await;
            }
        }
        let _ = cancel.send(true);
        // `offload` treats a dropped sender as a cancel as well, so hold it.
        std::future::pending::<()>().await;
    });
    let sent = job.cwd.join(OUTSIDE);
    let was_live = live.is_some();
    let mut printed = false;
    let name = job.plan.submit.name.clone();
    let running = tokio::spawn(offload::execute(job, tx, cancel_rx, state.runtime.outbox()));
    // Closes when the job ends, because the job holds the other half.
    while let Some(output) = match &mut live {
        Some(live) => live.recv().await,
        None => None,
    } {
        let (kind, bytes) = match output {
            mesh_guest::owner::Output::Out(bytes) => ("stdout", bytes),
            mesh_guest::owner::Output::Err(bytes) => ("stderr", bytes),
            mesh_guest::owner::Output::Window(url) => {
                guest::open_window(&url);
                continue;
            }
            mesh_guest::owner::Output::Ask(answer) => {
                *asking.lock().unwrap_or_else(|e| e.into_inner()) = Some(answer);
                printed = true;
                if send(&mut pipe, &json!({ "type": "ask" })).await.is_err() {
                    break;
                }
                continue;
            }
            // Decided before it started, so there is no paused original.
            mesh_guest::owner::Output::PortTaken => continue,
        };
        printed = true;
        if send(&mut pipe, &json!({ "type": kind, "data": &bytes[..] })).await.is_err() {
            break;
        }
    }
    let Ok(mut report) = running.await else {
        return;
    };
    let _ = std::fs::remove_dir_all(sent);
    let _ = drain.await;
    if was_live {
        // Already shown as it happened.
        (report.stdout, report.stderr) = (None, None);
    }
    for (kind, text) in [("stdout", &report.stdout), ("stderr", &report.stderr)] {
        for chunk in text.as_deref().unwrap_or_default().as_bytes().chunks(32 * 1024) {
            let _ = send(&mut pipe, &json!({ "type": kind, "data": chunk })).await;
        }
    }
    let never_ran = !report.succeeded()
        && (report.device.is_none()
            || [&report.stderr, &report.error]
                .into_iter()
                .flatten()
                .any(|e| e.contains("cannot start") || e.contains("cannot reach the laptop")));
    if report.device.is_some() && report.state != "cancelled" {
        let seconds = report.latency_ms as f64 / 1000.0;
        state.apps.moved(&name, !never_ran, seconds, chrono::Utc::now().timestamp_millis());
    }
    let code = match (report.succeeded(), never_ran && !printed) {
        (true, _) => 0,
        (_, true) => RUN_LOCAL,
        _ => report.exit_code.filter(|c| *c != 0).unwrap_or(1),
    };
    let _ = send(&mut pipe, &json!({ "type": "exit", "code": code })).await;
    // Give the shim a moment to read the last words before the pipe closes.
    tokio::time::sleep(Duration::from_millis(500)).await;
    watch_shim.abort();
}

/// An AI assistant's own commands stay with its session, and a helper that
/// Mesh, an editor or a browser started for itself (the screen capture is an
/// FFmpeg) stays with the program that started it. Returns that, and whether a
/// person started this one.
fn origin(request: &Value) -> (bool, bool) {
    let Some(pid) = request["launcher_pid"].as_u64() else {
        return (false, false);
    };
    let mut sys = sysinfo::System::new();
    sys.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::All,
        true,
        sysinfo::ProcessRefreshKind::new()
            .with_cmd(sysinfo::UpdateKind::Always)
            .with_exe(sysinfo::UpdateKind::Always),
    );
    let pid = sysinfo::Pid::from_u32(pid as u32);
    let started_by = sys.process(pid).and_then(|p| p.parent()).and_then(|p| sys.process(p));
    let stays = auto_offload::under_an_ai_tool(&sys, pid)
        || started_by.is_some_and(|p| auto_offload::is_protected_parent(&p.name().to_string_lossy()));
    (stays, crate::moving::by_person(&sys, pid))
}

/// The offload to run, or `None` to run the program here.
async fn plan(
    state: &ControlState,
    request: &Value,
) -> Option<(offload::OffloadJob, Option<mpsc::Receiver<mesh_guest::owner::Output>>)> {
    let exe = PathBuf::from(request["exe_path"].as_str()?);
    let exe_name = exe.file_name()?.to_string_lossy().to_ascii_lowercase();
    let cwd = PathBuf::from(request["cwd"].as_str()?);
    let mut command = vec![exe_name.clone()];
    command.extend(
        request["args"]
            .as_array()?
            .iter()
            .filter_map(|a| a.as_str().map(str::to_string)),
    );
    let rule = state.apps.rule(&exe_name);
    let coordinator = state.coordinator.clone()?;
    let (belongs_to_another, by_hand) = origin(request);
    let wish = crate::moving::Moving::load(&state.config.data_dir);
    let broad = wish.everything && by_hand && crate::moving::anything(&exe, &command[1..]);
    let chosen = matches!(rule, AppRule::Allow | AppRule::Always);
    if rule == AppRule::Never
        || request["env"].get(mesh_guest::GUEST_MARK).is_some()
        || !state.config.auto_offload.enabled
        || state.runtime.safety_state().observe_only
        || !state.runtime.registered()
        || (!broad && auto_offload::is_internal_runtime_context(&command, Some(Path::new(&cwd))))
        || auto_offload::is_packaged(&exe)
        || belongs_to_another
        || auto_offload::shares_itself(&command[1..], Some(&cwd))
    {
        return None;
    }
    // A graphics card another laptop has decides it, however idle this one is.
    let needs_gpu = auto_offload::wants_gpu(&exe_name, &command[1..], Some(&cwd))
        && guest::room(&coordinator).await.gpu;
    let capabilities = state.runtime.capabilities().await;
    let policy = state.policy.read().await.clone();
    let expected = state.apps.expected_memory(&exe_name);
    let available = capabilities.memory.available_bytes;
    // Once a program's cost is known, compare finishing here with finishing
    // on each peer. Until then only an already overloaded laptop moves it.
    let app = state.apps.get(&exe_name).unwrap_or_default();
    let now = chrono::Utc::now().timestamp_millis();
    if !chosen && app.resting(now) {
        return None;
    }
    // Before it starts nothing says how long it will take, so for speed alone
    // only a program known to be long goes.
    let eager = rule == AppRule::Always
        || (wish.when_idle && by_hand && app.runs > 0 && app.worth_it_when_idle() && guest::room(&coordinator).await.free);
    let known = Some(&app).filter(|a| a.runs > 0);
    let busy = available <= policy.reserve_memory_bytes
        || expected > available.saturating_sub(policy.reserve_memory_bytes)
        || auto_offload::is_cpu_under_pressure(
            capabilities.cpu.utilization_percent,
            policy.reserve_cpu_percent,
        );
    if let Some(app) = known.filter(|_| !needs_gpu && !eager) {
        let url = format!("{}/api/v1/nodes", coordinator.base().trim_end_matches('/'));
        let nodes: Value = reqwest::get(url).await.ok()?.json().await.ok()?;
        let here = Device {
            id: state.identity.node_id.clone(),
            ram_free_bytes: available,
            cpu_pct: f64::from(capabilities.cpu.utilization_percent),
            cores: capabilities.cpu.logical_cores,
        };
        let plan = offload_plan::decide(
            &Profile {
                runs: app.runs,
                avg_duration_s: app.avg_duration_s,
                peak_ram_bytes: app.peak_memory_bytes,
                avg_cpu_pct: f64::from(app.peak_cpu_percent).min(100.0),
            },
            &here,
            &peers(&nodes, &here.id),
            &Limits {
                ram_reserve_bytes: policy.reserve_memory_bytes,
                cpu_limit_pct: f64::from(100.0 - policy.reserve_cpu_percent),
                min_duration_s: 5.0,
                remote_overhead_s: 2.0,
                accept_slower_factor: 1.2,
            },
        );
        tracing::info!(program = %exe_name, reason = %plan.reason, "launch plan");
        if plan.target == Target::Local {
            return None;
        }
    } else if !busy && !needs_gpu && !eager {
        return None;
    }
    if state.config.data_dir.join("dry_run").is_file() {
        tracing::info!(program = %exe_name, "dry run: would have moved this to another device");
        return None;
    }
    let room = guest::room(&coordinator).await;
    if !room.any {
        return None;
    }
    let args = command[1..].to_vec();
    let may_move = auto_offload::is_offload_candidate(&exe_name, &args)
        || broad
        || chosen
        || guest::learned_candidate(&exe, &args, app.runs, app.avg_duration_s);
    if may_move && room.guest {
        let env = request["env"].as_object().into_iter().flatten();
        let started = mesh_guest::Command {
            exe: exe.to_string_lossy().into(),
            args,
            cwd: cwd.to_string_lossy().into(),
            env: env.filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect(),
            window: !crate::app_rules::is_console_program(&exe),
            held: 0,
        };
        return guest_job(state, coordinator, exe_name, started, expected, needs_gpu).await;
    }
    if !crate::app_rules::is_console_program(&exe) {
        return None;
    }
    let extra = bring_outside_files(&cwd, &mut command);
    let mut run =
        auto_offload::run_request(&exe, &command, Some(&cwd), expected, chosen && !auto_offload::talks_to_a_partner(&command[1..]))?;
    run.inputs.extend(extra);
    run.gpu_required = needs_gpu.then_some(true);
    let id = format!("launch-{}", uuid::Uuid::new_v4().simple());
    let (prepared, mut decided, ..) = evaluate_decision(state, &id, &run, now, false).await;
    if needs_gpu || eager {
        decided.outcome = AdmissionOutcome::Offload;
    }
    if decided.outcome != AdmissionOutcome::Offload {
        return None;
    }
    let plan = offload::prepare(&state.config, &id, &run, &prepared, &decided).ok()?;
    let job = offload::OffloadJob {
        coordinator,
        config: state.config.clone(),
        task_id: id,
        cwd,
        plan,
        decision: decided,
        guest: None,
    };
    Some((job, None))
}

/// A job for a program that runs from this laptop's disk.
pub(crate) async fn guest_job(
    state: &ControlState,
    coordinator: crate::coordinator::Coordinator,
    name: String,
    started: mesh_guest::Command,
    expected_memory: u64,
    needs_gpu: bool,
) -> Option<(offload::OffloadJob, Option<mpsc::Receiver<mesh_guest::owner::Output>>)> {
    let run = crate::control::RunRequest {
        gpu_required: needs_gpu.then_some(true),
        program: name,
        args: started.args.clone(),
        cwd: started.cwd.clone(),
        memory_bytes: Some(expected_memory.max(256 * 1024 * 1024)),
        cpu_millis: Some(1_000),
        ..Default::default()
    };
    let id = format!("launch-{}", uuid::Uuid::new_v4().simple());
    let now = chrono::Utc::now().timestamp_millis();
    let (prepared, mut decided, ..) = evaluate_decision(state, &id, &run, now, false).await;
    // The caller has already decided to move it, with better knowledge.
    decided.outcome = AdmissionOutcome::Offload;
    let cwd = PathBuf::from(&started.cwd);
    let (lease, output) = guest::admit(&state.identity.node_id, started).await?;
    let plan = offload::prepare_guest(&run, &prepared, &decided, &lease);
    let job = offload::OffloadJob {
        coordinator,
        config: state.config.clone(),
        task_id: id,
        cwd,
        plan,
        decision: decided,
        guest: Some(lease),
    };
    Some((job, Some(output)))
}

fn peers(nodes: &Value, own: &str) -> Vec<Device> {
    nodes
        .as_array()
        .into_iter()
        .flatten()
        .filter(|n| n["node_id"] != own && n["status"] == "online")
        .map(|n| Device {
            id: n["display_name"].as_str().unwrap_or("peer").to_string(),
            ram_free_bytes: n["memory_available_bytes"].as_u64().unwrap_or(0),
            cpu_pct: n["cpu_utilization"].as_f64().unwrap_or(0.0),
            cores: n["cpu_cores"].as_u64().unwrap_or(1) as u32,
        })
        .collect()
}

/// Where files named from outside the job folder are placed for the trip.
const OUTSIDE: &str = "mesh-inputs";

/// A file named by a full path elsewhere (a model on another drive) is copied
/// into the job folder and the argument rewritten, so it travels with the job.
/// Returns the new relative names.
fn bring_outside_files(cwd: &Path, command: &mut [String]) -> Vec<String> {
    let mut added = Vec::new();
    for argument in command.iter_mut().skip(1) {
        let path = PathBuf::from(argument.as_str());
        if !path.is_absolute() || !path.is_file() || path.starts_with(cwd) {
            continue;
        }
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_string()) else {
            continue;
        };
        let relative = format!("{OUTSIDE}/{}-{name}", added.len());
        let target = cwd.join(&relative);
        let placed = std::fs::create_dir_all(cwd.join(OUTSIDE)).is_ok()
            && (std::fs::hard_link(&path, &target).is_ok() || std::fs::copy(&path, &target).is_ok());
        if placed {
            tracing::info!(from = %path.display(), to = %relative, "sending a file from outside the folder");
            *argument = relative.clone();
            added.push(relative);
        }
    }
    added
}

/// The local copy of a moved program, kept suspended by `mesh-launch` until the
/// result is known. Dropping this lets the program run here, and so does this
/// process dying, because the helper's pipe closes.
pub(crate) struct Hold {
    helper: tokio::process::Child,
    says: tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>,
}

impl Hold {
    pub(crate) async fn take(pid: u32) -> Option<Hold> {
        use tokio::io::AsyncBufReadExt as _;
        let path = std::env::current_exe().ok()?.with_file_name("mesh-launch.exe");
        let mut helper = tokio::process::Command::new(path)
            .args(["--hold", &pid.to_string()])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .creation_flags(0x0000_0008) // no console of its own
            .spawn()
            .ok()?;
        let mut says = tokio::io::BufReader::new(helper.stdout.take()?).lines();
        let first = tokio::time::timeout(Duration::from_secs(2), says.next_line()).await;
        matches!(first, Ok(Ok(Some(line))) if line == "held").then_some(Hold { helper, says })
    }

    /// End the program with the exit code its work produced elsewhere.
    pub(crate) async fn end(mut self, code: i32) {
        if let Some(mut stdin) = self.helper.stdin.take() {
            let _ = stdin.write_all(format!("end {}\n", code as u32).as_bytes()).await;
            let _ = stdin.flush().await;
        }
        let _ = tokio::time::timeout(Duration::from_secs(3), self.helper.wait()).await;
    }
}

/// Resolves when a held program is closed or killed by someone else.
pub(crate) async fn gone(hold: &mut Option<Hold>) {
    if let Some(hold) = hold {
        if matches!(hold.says.next_line().await, Ok(Some(line)) if line == "gone") {
            return;
        }
    }
    std::future::pending::<()>().await;
}

/// Print a moved program's output where it was going to go: the file it was
/// redirected to, or the terminal it was started from. The program is not
/// printing there, so `mesh-launch` does it.
pub(crate) async fn show_in_terminal(
    terminal: Option<u32>,
    live: Option<mpsc::Receiver<mesh_guest::owner::Output>>,
    typed: std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    let Some(mut live) = live else {
        return;
    };
    let terminal = terminal.unwrap_or_default();
    let printer = std::env::current_exe().map(|p| p.with_file_name("mesh-launch.exe"));
    let mut printer = printer.ok().and_then(|path| {
        tokio::process::Command::new(path)
            .args(["--console", &terminal.to_string()])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .creation_flags(0x0000_0008) // no console of its own
            .spawn()
            .ok()
    });
    let spent = typed.clone();
    // What the person types comes back on the helper's own output.
    let asking = std::sync::Arc::<std::sync::Mutex<Option<mpsc::Sender<axum::body::Bytes>>>>::default();
    if let Some(mut from) = printer.as_mut().and_then(|p| p.stdout.take()) {
        let asking = asking.clone();
        tokio::spawn(async move {
            let mut head = [0u8; 5];
            while from.read_exact(&mut head).await.is_ok() {
                let mut text = vec![0u8; u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize];
                if from.read_exact(&mut text).await.is_err() {
                    break;
                }
                if head[0] != 0 {
                    typed.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                if head[0] == 2 {
                    continue; // only a notice, not an answer
                }
                let to = asking.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if let Some(to) = to {
                    let _ = to.send(text.into()).await;
                }
            }
        });
    }
    // Keep receiving even with nowhere to print, or the program would stall.
    while let Some(output) = live.recv().await {
        let (stream, bytes) = match output {
            mesh_guest::owner::Output::Out(bytes) => (1u8, bytes),
            mesh_guest::owner::Output::Err(bytes) => (2u8, bytes),
            mesh_guest::owner::Output::Window(url) => {
                guest::open_window(&url);
                continue;
            }
            mesh_guest::owner::Output::Ask(answer) => {
                if printer.is_none() {
                    let _ = answer.send(Default::default()).await;
                }
                *asking.lock().unwrap_or_else(|e| e.into_inner()) = Some(answer);
                (3u8, Default::default())
            }
            mesh_guest::owner::Output::PortTaken => {
                spent.store(true, std::sync::atomic::Ordering::SeqCst);
                continue;
            }
        };
        if let Some(stdin) = printer.as_mut().and_then(|p| p.stdin.as_mut()) {
            let mut head = [stream, 0, 0, 0, 0];
            head[1..].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
            let _ = stdin.write_all(&head).await;
            let _ = stdin.write_all(&bytes).await;
        }
    }
    if let Some(mut printer) = printer {
        drop(printer.stdin.take());
        let _ = tokio::time::timeout(Duration::from_secs(3), printer.wait()).await;
    }
}

// --- llama.cpp room split ----------------------------------------------------

fn switch_file(state: &ControlState) -> PathBuf {
    state.config.data_dir.join("llama_split")
}

pub fn llama_split_on(state: &ControlState) -> bool {
    switch_file(state).is_file()
}

pub fn set_llama_split(state: &ControlState, on: bool) -> std::io::Result<()> {
    if on {
        std::fs::create_dir_all(&state.config.data_dir)?;
        std::fs::write(switch_file(state), b"on")
    } else {
        match std::fs::remove_file(switch_file(state)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

/// The peers' RPC addresses, comma separated; empty when there is no peer.
pub fn peer_rpc_list(nodes: &Value, own_node: &str) -> String {
    nodes
        .as_array()
        .map(|list| {
            list.iter()
                .filter(|n| n["node_id"] != own_node && n["status"] == "online")
                .filter_map(|n| n["rpc_endpoint"].as_str())
                // Only plain host:port ever reaches the environment.
                .filter(|e| e.chars().all(|c| c.is_ascii_alphanumeric() || ".:-".contains(c)))
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default()
}

fn write_variable(value: &str) {
    let value = if value.is_empty() {
        "$null".to_string()
    } else {
        format!("'{value}'")
    };
    let script =
        format!("[Environment]::SetEnvironmentVariable('LLAMA_ARG_RPC', {value}, 'User')");
    let mut command = std::process::Command::new("powershell");
    command.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    if let Err(error) = command.status() {
        tracing::warn!(%error, "could not set LLAMA_ARG_RPC");
    }
}

/// Keep the variable matching the room. It is removed whenever the switch is
/// off or no peer is there, or llama.cpp would fail to start.
pub async fn keep_llama_split(state: ControlState) {
    // `None` until first written, so a value left by a killed app is cleared.
    let mut written: Option<String> = None;
    let marker = state.config.data_dir.join("llama_split_set");
    loop {
        let mut wanted = String::new();
        if llama_split_on(&state) {
            if let Some(coordinator) = &state.coordinator {
                let url = format!("{}/api/v1/nodes", coordinator.base().trim_end_matches('/'));
                if let Ok(response) = reqwest::get(url).await {
                    let nodes: Value = response.json().await.unwrap_or(Value::Null);
                    wanted = peer_rpc_list(&nodes, &state.identity.node_id);
                }
            }
        }
        // Never touch a variable the user set themselves.
        if written.as_deref() != Some(wanted.as_str()) && (!wanted.is_empty() || marker.is_file()) {
            let value = wanted.clone();
            let _ = tokio::task::spawn_blocking(move || write_variable(&value)).await;
            if wanted.is_empty() {
                let _ = std::fs::remove_file(&marker);
            } else {
                let _ = std::fs::write(&marker, b"set");
            }
            written = Some(wanted);
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_named_outside_the_folder_travels_with_the_job() {
        let root = std::env::temp_dir().join(format!("mesh-out-{}", uuid::Uuid::new_v4().simple()));
        let (cwd, other) = (root.join("job"), root.join("models"));
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("m.gguf"), b"x").unwrap();
        let mut command = vec![
            "llama-cli.exe".to_string(),
            other.join("m.gguf").to_string_lossy().to_string(),
        ];
        let added = bring_outside_files(&cwd, &mut command);
        assert_eq!(added, vec!["mesh-inputs/0-m.gguf".to_string()]);
        assert_eq!(command[1], added[0]);
        assert!(cwd.join(&added[0]).is_file());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn the_launcher_can_read_both_answers() {
        for word in ["local", "remote"] {
            let action = decision(word)["action"].clone();
            serde_json::from_value::<mesh_types::v2::DecisionAction>(action).expect(word);
        }
    }

    #[test]
    fn only_online_peers_are_named_for_the_split() {
        let nodes = json!([
            {"node_id": "me", "status": "online", "rpc_endpoint": "10.0.0.1:50052"},
            {"node_id": "a", "status": "online", "rpc_endpoint": "10.0.0.2:50052"},
            {"node_id": "b", "status": "offline", "rpc_endpoint": "10.0.0.3:50052"},
            {"node_id": "c", "status": "online", "rpc_endpoint": "x'; rm"},
        ]);
        assert_eq!(peer_rpc_list(&nodes, "me"), "10.0.0.2:50052");
        assert_eq!(peer_rpc_list(&Value::Null, "me"), "");
    }
}
