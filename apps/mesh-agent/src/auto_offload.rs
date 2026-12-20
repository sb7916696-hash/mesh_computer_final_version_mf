//! Always-on process observation, classification, Freeze-Decide-Resume, and
//! automatic offloading / local relief for `mesh-agent`.
//!
//! When `auto_offload.enabled` is true, this supervisor watches newly started
//! processes on the host (via ETW `MeshProcWatch` when elevated, plus a fast
//! `sysinfo` process-table diff so it also works unelevated), classifies them
//! with `mesh-classifier`, and when local headroom is exhausted (or system
//! memory/CPU pressure exceeds policy reserves), freezes the process within the
//! dead-man budget and either:
//! - Terminates & restarts it remotely via `offload::prepare` + `offload::execute`
//!   if it is `Restartable` (Class A1/A2) and a coordinator is connected, or
//! - Thaws it and applies the `mesh-winplat::governor` relief ladder (EcoQoS,
//!   `BelowNormal` priority, working-set trim).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use mesh_classifier::{classify, ClassifyInput};
use mesh_types::v2::{DecisionAction, ReasonCode};
use mesh_types::{
    AdmissionOutcome, Restartability, TaskClass, WorkloadType,
};
use mesh_winplat::governor::{
    freeze_process_with_deadman, set_process_eco_qos, set_process_priority, trim_working_set,
    FreezeOutcome, ReliefPriority,
};
use mesh_winplat::watcher::MeshProcWatch;
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use tokio::sync::watch;

use crate::app_rules::{is_console_program, AppRule};
use crate::config::AgentConfig;
use crate::control::{
    evaluate_decision, ControlState, CoverageStrategy, DecisionLogEntry, RunRequest,
};
use crate::offload;

const POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Minimum resident memory (64 MiB) before a newly launched process is evaluated
/// for automatic offload/relief, unless system is already under memory pressure.
const HEAVY_RSS_BYTES: u64 = 64 * 1024 * 1024;
/// Extra safety: never intercept Mesh's own binaries, shells/IDEs, or OS hosts.
const SELF_PROTECTED_EXES: &[&str] = &[
    "mesh-agent.exe",
    "mesh-daemon.exe",
    "mesh-desktop.exe",
    "mesh-launch.exe",
    "mesh.exe",
    "antigravity.exe",
    "language_server.exe",
    "code.exe",
    "chrome.exe",
    "msedge.exe",
    "msedgewebview2.exe",
    "conhost.exe",
    "openconsole.exe",
    "windowsterminal.exe",
    "powershell.exe",
    "pwsh.exe",
    "cmd.exe",
    "cargo.exe",
    "rustc.exe",
    "taskkill.exe",
    "tasklist.exe",
    "netsh.exe",
    "sc.exe",
    "reg.exe",
    "timeout.exe",
    "ping.exe",
    "arp.exe",
    "ipconfig.exe",
    "wmic.exe",
    "findstr.exe",
    "where.exe",
    "msiexec.exe",
    "unins000.exe",
    "git.exe",
    "ssh.exe",
    "dllhost.exe",
    "rundll32.exe",
    "svchost.exe",
    "backgroundtaskhost.exe",
    "searchprotocolhost.exe",
    "smartscreen.exe",
    "taskmgr.exe",
    // AI coding tools, version control and device bridges hold live sessions
    // and credentials. Killing and replaying one destroys the user's work.
    "claude.exe",
    "codex.exe",
    "cursor.exe",
    "antigravity ide.exe",
    "git-remote-https.exe",
    "git-remote-http.exe",
    "git-lfs.exe",
    "gh.exe",
    "adb.exe",
    "winget.exe",
    "explorer.exe",
];

const PROTECTED_PARENTS: &[&str] = &[
    // Already decided at launch; never stopped afterwards.
    "mesh-launch.exe",
    "antigravity.exe",
    "language_server.exe",
    "code.exe",
    "chrome.exe",
    "msedge.exe",
    "msedgewebview2.exe",
];

/// Whether an invocation is a finite batch job that can be killed here and
/// started again elsewhere without losing anything.
///
/// This is deliberately a short list of what is allowed, not a list of what is
/// forbidden. Offloading terminates a running process, so anything unknown
/// (an editor, an assistant, a sync client, a server) must be left alone.
pub fn is_offload_candidate(exe_name: &str, args: &[String]) -> bool {
    let exe = exe_name.trim().to_ascii_lowercase();
    let lower: Vec<String> = args.iter().map(|a| a.to_ascii_lowercase()).collect();
    let has = |flag: &str| lower.iter().any(|a| a == flag);

    if talks_to_a_partner(args) {
        return false;
    }
    let first = lower.first().map(String::as_str);
    let script = |endings: &[&str]| {
        lower
            .iter()
            .any(|a| !a.starts_with('-') && endings.iter().any(|e| a.ends_with(e)))
    };

    match exe.as_str() {
        // A Blender window may hold unsaved work; only headless renders move.
        "blender.exe" | "blender" => has("-b") || has("--background"),
        "ffmpeg.exe" | "ffmpeg" => has("-i"),
        "ollama.exe" | "ollama" => lower.first().is_some_and(|a| a == "run") && args.len() > 2,
        "handbrakecli.exe" | "magick.exe" | "whisper-cli.exe" | "llama-cli.exe"
        | "llama-bench.exe" | "pandoc.exe" | "tesseract.exe" => !args.is_empty(),
        "java.exe" => has("-jar") || script(&[".java"]),
        "ruby.exe" => script(&[".rb"]) && !has("-e"),
        "rscript.exe" => script(&[".r"]) && !has("-e"),
        "deno.exe" | "bun.exe" => first == Some("run") && script(&[".js", ".ts", ".mjs"]),
        "go.exe" => first == Some("run") && script(&[".go"]),
        "7z.exe" => matches!(first, Some("a" | "x" | "e")),
        "soffice.exe" | "soffice.com" => has("--headless") && has("--convert-to"),
        _ if exe.starts_with("python")
            && lower.windows(2).any(|w| {
                w[0] == "-m" && matches!(w[1].as_str(), "pytest" | "unittest")
            }) =>
        {
            true
        }
        _ if exe.starts_with("python") || exe == "node.exe" || exe == "node" => {
            // Only a script named on the command line; never a REPL, a `-m`
            // module (often a long-running service) or inline code.
            lower
                .iter()
                .find(|a| !a.starts_with('-'))
                .is_some_and(|a| {
                    a.ends_with(".py") || a.ends_with(".js") || a.ends_with(".mjs")
                })
                && !has("-m")
                && !has("-c")
        }
        _ => false,
    }
}

/// A process talking over stdin/stdout, or serving, has a partner on this
/// machine that would be left holding a dead pipe.
pub fn talks_to_a_partner(args: &[String]) -> bool {
    args.iter().map(|a| a.to_ascii_lowercase()).any(|a| {
        a == "--stdio"
            || a == "serve"
            || a == "server"
            || a.contains("stream-json")
            || a.contains("mcp")
    })
}

/// Returns `true` if `exe_name` is a protected/host/IDE/OS utility process
/// that the background watcher must never freeze or terminate.
pub fn is_protected_host_exe(exe_name: &str) -> bool {
    let lower = exe_name.trim().to_ascii_lowercase();
    SELF_PROTECTED_EXES.iter().any(|p| *p == lower)
}

/// Returns `true` if the command line or working directory belongs to an IDE,
/// MCP plugin server, browser extension, or system/AppData internal runtime.
pub fn is_internal_runtime_context(cmd_args: &[String], cwd: Option<&Path>) -> bool {
    let cwd_lower = cwd
        .map(|p| p.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let check_str = |s: &str| {
        let l = s.to_ascii_lowercase();
        let is_temp = l.contains("\\appdata\\local\\temp");
        l.contains(".gemini")
            || (!is_temp && l.contains("\\appdata\\"))
            || l.contains("\\program files")
            || l.contains("\\windows\\")
            || l.contains("node_modules")
            || l.contains("mcp_proxy")
            || l.contains("mcp/dist")
            || l.contains("mcp\\dist")
            || l.contains("--mode=visualization")
            || l.contains("vscode")
            || l.contains("antigravity")
    };
    // A job the mesh is already running is never moved again. Without this a
    // busy peer took the job it had just been given and sent it back, and the
    // two laptops passed it between them forever.
    if cwd_lower.contains("\\mesh-tasks\\") || cwd_lower.contains("/mesh-tasks/") {
        return true;
    }
    if check_str(&cwd_lower) {
        return true;
    }
    // Check arguments (skip argv[0], which is the executable path itself and may live
    // under `C:\Program Files\WindowsApps\` for Python/Winget tools).
    cmd_args.iter().skip(1).any(|a| check_str(a))
}

/// Returns `true` if the command looks like an interactive shell/REPL rather
/// than a restartable script/batch workload.
pub fn extract_restartable_run_request(
    exe_path: &Path,
    cmd_args: &[String],
    cwd: Option<&Path>,
    rss_bytes: u64,
) -> Option<RunRequest> {
    run_request(exe_path, cmd_args, cwd, rss_bytes, false)
}

/// As above; `allowed` means the user has said this program may be moved.
pub(crate) fn run_request(
    exe_path: &Path,
    cmd_args: &[String],
    cwd: Option<&Path>,
    rss_bytes: u64,
    allowed: bool,
) -> Option<RunRequest> {
    let exe_name = exe_path
        .file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let program = if exe_name.starts_with("python") {
        "python".to_string()
    } else if exe_name == "ffmpeg.exe" {
        "ffmpeg".to_string()
    } else if exe_name == "blender.exe" {
        "blender".to_string()
    } else if exe_name == "node.exe" {
        "node".to_string()
    } else if exe_name == "rustc.exe" {
        "rustc".to_string()
    } else if exe_name == "cargo.exe" {
        "cargo".to_string()
    } else if exe_name == "ollama.exe" {
        // Replay by name, not by absolute path: the worker has its own ollama
        // install and its own model store.
        "ollama".to_string()
    } else {
        // The peer does not share this machine's install paths, so send the
        // tool's name and let the peer find its own copy.
        exe_name.clone()
    };

    let args: Vec<String> = if cmd_args.len() > 1 {
        cmd_args[1..].to_vec()
    } else {
        Vec::new()
    };

    // "Allow" widens the list to any command-line program, but never to one
    // with windows (unsaved work) or a live partner on this machine.
    let user_allowed = allowed && !talks_to_a_partner(&args) && is_console_program(exe_path);
    if !user_allowed && !is_offload_candidate(&exe_name, &args) {
        return None;
    }

    // `ollama serve` is a server, not a job. Classifying it as Restartable is
    // the only way it reaches this function, so guard it here too: a server
    // has no replayable invocation.
    if exe_name == "ollama.exe" && args.first().is_some_and(|a| a.eq_ignore_ascii_case("serve")) {
        return None;
    }

    // Shells and whole-string commands cannot be replayed safely: the remote
    // end would not have the same quoting, variables or builtins.
    if matches!(exe_name.as_str(), "cmd.exe" | "powershell.exe" | "pwsh.exe") {
        return None;
    }

    // For interpreters (python/node), require a script or -c/-m argument so we
    // never hijack an interactive REPL.
    if exe_name.starts_with("python") || exe_name == "node.exe" {
        if args.is_empty() {
            return None;
        }
        let has_target = args.iter().any(|a| {
            !a.starts_with('-')
                || a == "-c"
                || a == "-m"
                || a.ends_with(".py")
                || a.ends_with(".js")
        });
        if !has_target {
            return None;
        }
    }

    let cwd_dir = cwd
        .filter(|p| p.exists())
        .map(|p| p.to_path_buf())
        .or_else(|| exe_path.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(std::env::temp_dir);

    Some(RunRequest {
        program,
        args,
        cwd: cwd_dir.to_string_lossy().to_string(),
        // Only what this job actually reads. Capturing the whole folder was
        // wrong twice over: it shipped unrelated (sometimes personal) files off
        // the device without being asked, and one large neighbouring file could
        // fail the staging of a job that never referenced it.
        inputs: auto_capture_inputs(&cmd_args, &cwd_dir),
        memory_bytes: Some(rss_bytes.max(256 * 1024 * 1024)),
        cpu_millis: Some(1_000),
        ..Default::default()
    })
}

/// File extensions small enough to travel with a script: a job that imports a
/// neighbouring module or reads a config file keeps working, while media and
/// archives are only staged when the command names them.
const COMPANION_EXTENSIONS: &[&str] = &[
    "py", "pyw", "js", "mjs", "cjs", "ts", "json", "txt", "cfg", "ini", "toml", "yaml", "yml",
    "csv", "tsv", "md", "shade", "sh", "bat", "cmd", "ps1", "lua", "r", "sql", "glsl", "frag",
    "vert", "obj", "mtl", "svg", "html", "css", "xml", "java", "rb", "go", "mod",
];

/// Largest companion file that is assumed to belong to the job (1 MiB).
const COMPANION_MAX_BYTES: u64 = 1024 * 1024;

/// The files an automatically detected job needs, as workspace-relative names.
///
/// Two rules, both deliberately narrow because this happens without the user
/// asking for it:
/// 1. A file named on the command line is an input (`ffmpeg -i clip.mp4`,
///    `python train.py`, `blender scene.blend`) - whatever its size.
/// 2. Small source/config files beside it are inputs too, so a script that
///    imports a sibling module still runs.
///
/// Paths outside the working directory are never staged: they are not ours to
/// copy, and the remote end could not place them anyway.
fn auto_capture_inputs(args: &[String], cwd: &Path) -> Vec<String> {
    let mut inputs: Vec<String> = Vec::new();

    for arg in args.iter().skip(1) {
        if arg.starts_with('-') {
            continue;
        }
        let candidate = Path::new(arg);
        let absolute = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            cwd.join(candidate)
        };
        if !absolute.is_file() {
            continue;
        }
        if let Some(relative) = relative_to(&absolute, cwd) {
            if !inputs.contains(&relative) {
                inputs.push(relative);
            }
        }
    }

    let Ok(entries) = std::fs::read_dir(cwd) else {
        return inputs;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() || meta.len() > COMPANION_MAX_BYTES {
            continue;
        }
        let extension = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if !COMPANION_EXTENSIONS.iter().any(|e| *e == extension) {
            continue;
        }
        if let Some(relative) = relative_to(&path, cwd) {
            if !inputs.contains(&relative) {
                inputs.push(relative);
            }
        }
    }

    inputs
}

/// `path` as a `/`-separated name relative to `root`, when it really is inside.
fn relative_to(path: &Path, root: &Path) -> Option<String> {
    let absolute = std::fs::canonicalize(path).ok()?;
    let base = std::fs::canonicalize(root).ok()?;
    let relative = absolute.strip_prefix(&base).ok()?;
    let text = relative.to_string_lossy().replace('\\', "/");
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// Returns `true` when measured CPU utilization reaches or exceeds the
/// configured CPU offload ceiling (`100 - reserve_cpu_percent`).
pub fn is_cpu_under_pressure(utilization_percent: f32, reserve_cpu_percent: f32) -> bool {
    let ceiling = (100.0 - reserve_cpu_percent.clamp(0.0, 95.0)).clamp(5.0, 100.0);
    utilization_percent >= ceiling
}

/// Start the always-on auto-offload watcher loop.
pub fn spawn(
    config: Arc<AgentConfig>,
    state: ControlState,
    mut shutdown: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if !config.auto_offload.enabled {
            tracing::info!("auto_offload disabled in configuration");
            return;
        }

        // Reconcile stale IFEO keys at startup if not joined to a room.
        if config.coordinator_url.is_none() {
            let root = mesh_winplat::ifeo::IfeoRoot::production_hklm();
            let _ = mesh_winplat::ifeo::reconcile_ifeo_on_startup(&root, false, &[]);
        }

        let etw_watch = MeshProcWatch::start_or_degrade("MeshProcWatch", None);
        tracing::info!(
            mode = ?etw_watch.mode(),
            launch_window_ms = config.auto_offload.launch_window_ms,
            "always-on auto-offload watcher started"
        );

        let mut sys = System::new();
        let refresh_kind = ProcessRefreshKind::new()
            .with_memory()
            .with_cpu()
            .with_exe(UpdateKind::OnlyIfNotSet)
            .with_cmd(UpdateKind::OnlyIfNotSet)
            .with_cwd(UpdateKind::OnlyIfNotSet);

        sys.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh_kind);

        // Seed existing PIDs so we don't kill pre-existing apps on agent startup.
        let self_pid = std::process::id();
        let mut seen_pids: HashSet<u32> = sys.processes().keys().map(|p| p.as_u32()).collect();
        let mut relieved_pids: HashSet<u32> = HashSet::new();
        let mut first_seen_ms: HashMap<u32, i64> = HashMap::new();
        // Jobs brought back here after a peer could not start them.
        let exempt: Arc<std::sync::Mutex<HashSet<u32>>> = Arc::default();
        let mut saved_ms = 0i64;
        let mut started: HashMap<u32, (String, i64)> = HashMap::new();

        loop {
            tokio::select! {
                _ = tokio::time::sleep(POLL_INTERVAL) => {}
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
            }
            if *shutdown.borrow() {
                break;
            }

            // Respect safe-mode pause / panic.
            let safety = state.runtime.safety_state();
            if safety.observe_only {
                continue;
            }

            sys.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh_kind);
            let now_ms = chrono::Utc::now().timestamp_millis();

            if now_ms - saved_ms >= 15_000 {
                saved_ms = now_ms;
                if let Err(error) = state.apps.save() {
                    tracing::warn!(%error, "could not save what was learned about apps");
                }
            }

            // Prune exited PIDs.
            let live_pids: HashSet<u32> = sys.processes().keys().map(|p| p.as_u32()).collect();
            started.retain(|pid, (name, at)| {
                let alive = live_pids.contains(pid);
                if !alive {
                    state.apps.finished(name, (now_ms - *at) as f64 / 1000.0);
                }
                alive
            });
            seen_pids.retain(|pid| live_pids.contains(pid));
            relieved_pids.retain(|pid| live_pids.contains(pid));
            first_seen_ms.retain(|pid, _| live_pids.contains(pid));

            let caps = state.runtime.capabilities().await;
            let policy = state.policy.read().await.clone();
            let avail_mem = caps.memory.available_bytes;
            let under_mem_pressure = avail_mem <= policy.reserve_memory_bytes;
            let under_cpu_pressure =
                is_cpu_under_pressure(caps.cpu.utilization_percent, policy.reserve_cpu_percent);
            let system_struggling = under_mem_pressure || under_cpu_pressure;

            // Collect candidate PIDs to evaluate (newly launched or heavy un-relieved).
            let mut candidates: Vec<(u32, PathBuf, Vec<String>, Option<PathBuf>, u64)> = Vec::new();
            for (pid_obj, proc_info) in sys.processes() {
                let pid = pid_obj.as_u32();
                if pid == 0 || pid == 4 || pid == self_pid {
                    continue;
                }
                if proc_info.parent().map(|p| p.as_u32()) == Some(self_pid) {
                    continue;
                }
                // Never touch child processes of the IDE, browsers, or language servers.
                if let Some(ppid) = proc_info.parent() {
                    if let Some(parent_proc) = sys.process(ppid) {
                        let parent_name = parent_proc.name().to_string_lossy().to_ascii_lowercase();
                        if PROTECTED_PARENTS.iter().any(|p| *p == parent_name) {
                            continue;
                        }
                    }
                }
                let Some(exe_path) = proc_info.exe() else {
                    continue;
                };
                let exe_name = exe_path
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
                if exe_name.is_empty() || is_protected_host_exe(&exe_name) {
                    continue;
                }
                let cmd_check: Vec<String> = proc_info
                    .cmd()
                    .iter()
                    .map(|s| s.to_string_lossy().to_string())
                    .collect();
                if is_internal_runtime_context(&cmd_check, proc_info.cwd()) {
                    continue;
                }

                let is_new = seen_pids.insert(pid);
                if is_new {
                    first_seen_ms.insert(pid, now_ms);
                }

                if relieved_pids.contains(&pid) {
                    continue;
                }

                if exempt.lock().is_ok_and(|set| set.contains(&pid)) {
                    continue;
                }
                if state.apps.rule(&exe_name) == AppRule::Never {
                    continue;
                }

                let rss = proc_info.memory();
                let proc_cpu = proc_info.cpu_usage();
                state.apps.observe(&exe_name, rss, proc_cpu, now_ms);
                if is_new {
                    started.insert(pid, (exe_name.clone(), now_ms));
                }
                // What it used last time counts, because at launch it is small.
                let expected = rss.max(state.apps.expected_memory(&exe_name));
                let in_launch_window = first_seen_ms
                    .get(&pid)
                    .is_some_and(|t| now_ms - *t <= config.auto_offload.launch_window_ms as i64);

                // Evaluate newly launched processes OR already-running heavy/active processes
                // whenever the host has crossed its CPU/RAM threshold.
                let is_heavy_or_active = rss >= HEAVY_RSS_BYTES || proc_cpu >= 10.0;
                if ((is_new || in_launch_window)
                    && (system_struggling || expected >= HEAVY_RSS_BYTES))
                    || (system_struggling && is_heavy_or_active)
                {
                    let cmd: Vec<String> = proc_info
                        .cmd()
                        .iter()
                        .map(|s| s.to_string_lossy().to_string())
                        .collect();
                    let cwd = proc_info.cwd().map(|p| p.to_path_buf());
                    candidates.push((pid, exe_path.to_path_buf(), cmd, cwd, rss));
                }
            }

            for (pid, exe_path, cmd, cwd, rss) in candidates {
                let exe_name = exe_path
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
                let args = if cmd.len() > 1 {
                    cmd[1..].to_vec()
                } else {
                    Vec::new()
                };
                let mut input = ClassifyInput::for_exe(&exe_name).with_args(args);
                input.exe_path = Some(exe_path.to_string_lossy().to_string());
                input.try_populate_pe_from_disk();
                let class_res = classify(&input);

                // Never touch Class D (OS, security, anti-cheat, protected).
                if class_res.class == TaskClass::D || class_res.restartability == Restartability::Pinned
                {
                    relieved_pids.insert(pid);
                    continue;
                }

                // Only act if system is struggling or process exceeds headroom.
                let headroom = avail_mem.saturating_sub(policy.reserve_memory_bytes);
                let expected = rss.max(state.apps.expected_memory(&exe_name));
                if !system_struggling && expected <= headroom {
                    continue;
                }

                relieved_pids.insert(pid);

                // Freeze-Decide-Resume within dead-man budget.
                let deadman = Duration::from_millis(config.decision.deadman_ms.clamp(500, 2500));
                let freeze_guard = match freeze_process_with_deadman(pid, false, deadman) {
                    Ok(FreezeOutcome::Frozen(guard)) => Some(guard),
                    Ok(FreezeOutcome::AbortedOverBudget { .. }) => None,
                    Err(_) => None,
                };

                let task_id = format!("auto-{}", uuid::Uuid::new_v4().simple());
                // Chunkable work is offloadable too: an ffmpeg transcode or a
                // Blender render is the most parallel thing a person runs, and
                // sending it whole to one worker is still better than freezing
                // this laptop. It was previously left out because only
                // `Restartable` was accepted, so the best candidates were the
                // ones that got relieved locally.
                let placeable = matches!(
                    class_res.restartability,
                    Restartability::Restartable | Restartability::Chunkable(_)
                );
                let just_launched = first_seen_ms.get(&pid).is_some_and(|t| {
                    now_ms - *t <= config.auto_offload.launch_window_ms as i64
                });
                let can_restart_remote = placeable
                    && just_launched
                    && state.coordinator.is_some()
                    && state.runtime.registered();

                if can_restart_remote {
                    let allowed = state.apps.rule(&exe_name) == AppRule::Allow;
                    if let Some(req) =
                        run_request(&exe_path, &cmd, cwd.as_deref(), expected, allowed)
                    {
                        let (prepared, decision, _v2, _strategy, log_entry) =
                            evaluate_decision(&state, &task_id, &req, now_ms, false).await;

                        if decision.outcome == AdmissionOutcome::Offload {
                            if let (Some(coordinator), Ok(plan)) = (
                                state.coordinator.clone(),
                                offload::prepare(&state.config, &task_id, &req, &prepared, &decision),
                            ) {
                                // Terminate local process before dispatching remotely.
                                let killed = sys
                                    .process(sysinfo::Pid::from_u32(pid))
                                    .is_some_and(|p| p.kill());
                                if killed {
                                    drop(freeze_guard);
                                    state.runtime.record_decision(log_entry);
                                    tracing::info!(
                                        pid,
                                        exe = %exe_name,
                                        task = %task_id,
                                        "auto-offloaded struggling local process to mesh"
                                    );
                                    let job = offload::OffloadJob {
                                        coordinator,
                                        config: state.config.clone(),
                                        task_id: task_id.clone(),
                                        cwd: PathBuf::from(&req.cwd),
                                        plan,
                                        decision,
                                    };
                                    let outbox = state.runtime.outbox();
                                    let start_event = mesh_notifications::NotificationEvent {
                                        event_id: mesh_notifications::NotificationEvent::stable_id(
                                            &task_id,
                                            mesh_notifications::NotificationKind::Offloaded,
                                        ),
                                        task_id: Some(task_id.clone()),
                                        kind: mesh_notifications::NotificationKind::Offloaded,
                                        title: format!("Offloaded {exe_name}"),
                                        body: format!(
                                            "{exe_name} ({} MiB) exceeded local headroom and was offloaded to the mesh",
                                            rss / (1024 * 1024),
                                        ),
                                        device: None,
                                        strategy: job
                                            .decision
                                            .execution_strategy
                                            .map(|s| format!("{s:?}")),
                                        reason: Some(job.decision.reason.clone()),
                                        progress: Some(0.0),
                                        bytes_in: 0,
                                        bytes_out: 0,
                                        latency_ms: 0,
                                        created_ms: now_ms,
                                    };
                                    let start_outbox = Arc::clone(&outbox);
                                    tokio::spawn(async move {
                                        let _ = crate::notifications::deliver_now(
                                            &start_outbox,
                                            &start_event,
                                        )
                                        .await;
                                    });
                                    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
                                    let (cancel_tx, cancel_rx) = watch::channel(false);
                                    let exempt = Arc::clone(&exempt);
                                    let local_exe = exe_path.clone();
                                    let local_args: Vec<String> =
                                        cmd.iter().skip(1).cloned().collect();
                                    let local_cwd = PathBuf::from(&req.cwd);
                                    tokio::spawn(async move {
                                        let _keep_cancel = cancel_tx;
                                        // The remote worker streams chunks back; keep
                                        // draining so the pipe never blocks, but keep
                                        // the final report's stdout/stderr too. Those
                                        // used to be dropped here, so a user whose
                                        // process was killed saw "Completed" and
                                        // nothing else.
                                        let drain = tokio::spawn(async move {
                                            while rx.recv().await.is_some() {}
                                        });
                                        let report =
                                            offload::execute(job, tx, cancel_rx, outbox).await;
                                        let _ = drain.await;
                                        tracing::info!(
                                            task = %report.remote_task_id,
                                            state = %report.state,
                                            device = ?report.device,
                                            "auto-offloaded external process finished"
                                        );
                                        // The original was stopped, so a job that
                                        // never ran anywhere must still happen.
                                        let never_ran = !report.succeeded()
                                            && (report.device.is_none()
                                                || report
                                                    .stderr
                                                    .as_deref()
                                                    .is_some_and(|e| e.contains("cannot start")));
                                        if never_ran {
                                            match std::process::Command::new(&local_exe)
                                                .args(&local_args)
                                                .current_dir(&local_cwd)
                                                .spawn()
                                            {
                                                Ok(child) => {
                                                    if let Ok(mut set) = exempt.lock() {
                                                        set.insert(child.id());
                                                    }
                                                    tracing::warn!(
                                                        task = %report.remote_task_id,
                                                        "no device could start the job; running it here again"
                                                    );
                                                }
                                                Err(error) => tracing::error!(
                                                    %error,
                                                    "no device could start the job and it could not be restarted here"
                                                ),
                                            }
                                        }
                                        // Leave a durable record on the origin so the
                                        // result outlives the toast.
                                        match (&report.stdout, &report.stderr) {
                                            (Some(out), stderr) => {
                                                tracing::info!(
                                                    task = %report.remote_task_id,
                                                    stdout = %out,
                                                    stderr = ?stderr,
                                                    "auto-offload result"
                                                );
                                            }
                                            (None, Some(err)) => {
                                                tracing::warn!(
                                                    task = %report.remote_task_id,
                                                    stderr = %err,
                                                    "auto-offload finished with no stdout"
                                                );
                                            }
                                            _ => {}
                                        }
                                    });
                                    continue;
                                }
                            }
                        }
                    }
                }

                // Not restartable or no peer available: thaw immediately and apply local relief.
                if let Some(guard) = freeze_guard {
                    let _ = guard.thaw();
                }
                let _ = set_process_priority(pid, ReliefPriority::BelowNormal);
                let _ = set_process_eco_qos(pid, true);
                if under_mem_pressure {
                    let _ = trim_working_set(pid);
                }

                let reason = format!(
                    "Applied local relief (EcoQoS + BelowNormal) to `{exe_name}` (pid {pid}, rss {} MiB) under system pressure",
                    rss / (1024 * 1024)
                );
                let wl = match class_res.class {
                    TaskClass::B => WorkloadType::Llm,
                    TaskClass::C => WorkloadType::RemoteSession,
                    _ => WorkloadType::Native,
                };
                state.runtime.record_decision(DecisionLogEntry {
                    seq: 0,
                    timestamp_ms: now_ms,
                    task_id,
                    program: exe_name,
                    workload_type: wl,
                    outcome: AdmissionOutcome::RunLocal,
                    action: DecisionAction::Relief,
                    strategy: CoverageStrategy::Relief,
                    constraint: Some(if under_mem_pressure { "memory" } else { "cpu" }.into()),
                    reason: reason.clone(),
                    explanation: reason.clone(),
                    reasons: vec![ReasonCode {
                        code: "LOCAL_RELIEF_APPLIED".to_string(),
                        message: reason,
                    }],
                    observe_only: false,
                    dry_run: false,
                });
            }
        }

        let _ = etw_watch.stop();
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A throwaway working directory with the files a real job folder holds.
    fn job_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mesh-auto-capture-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).expect("create job dir");
        std::fs::write(dir.join("mesh_job.py"), "print('hi')\n").expect("script");
        std::fs::write(dir.join("helper.py"), "VALUE = 1\n").expect("module");
        std::fs::write(dir.join("source_clip.mp4"), vec![0u8; 4096]).expect("media");
        std::fs::write(dir.join("notes.bin"), vec![0u8; 4096]).expect("binary");
        dir
    }

    #[test]
    fn only_finite_batch_jobs_are_ever_moved() {
        let args = |list: &[&str]| list.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        // What once went wrong: an assistant and a git helper were killed here.
        assert!(!is_offload_candidate(
            "claude.exe",
            &args(&["--output-format", "stream-json"])
        ));
        assert!(!is_offload_candidate("git-remote-https.exe", &args(&["origin"])));
        assert!(!is_offload_candidate("notepad.exe", &args(&["a.txt"])));
        assert!(!is_offload_candidate("node.exe", &args(&["server.js", "--stdio"])));
        assert!(!is_offload_candidate("python.exe", &args(&["-m", "http.server"])));
        assert!(!is_offload_candidate("blender.exe", &args(&["scene.blend"])));
        assert!(is_offload_candidate("blender.exe", &args(&["-b", "scene.blend", "-a"])));
        assert!(is_offload_candidate("ffmpeg.exe", &args(&["-i", "in.mp4", "out.mkv"])));
        assert!(is_offload_candidate("python.exe", &args(&["train.py"])));
    }

    #[test]
    fn more_kinds_of_finite_work_are_recognised() {
        let args = |list: &[&str]| list.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        for (exe, line) in [
            ("java.exe", &["-jar", "tool.jar"][..]),
            ("Rscript.exe", &["model.r"][..]),
            ("deno.exe", &["run", "job.ts"][..]),
            ("go.exe", &["run", "main.go"][..]),
            ("7z.exe", &["a", "out.7z", "data"][..]),
            ("python.exe", &["-m", "pytest"][..]),
            ("soffice.exe", &["--headless", "--convert-to", "pdf", "a.docx"][..]),
        ] {
            assert!(is_offload_candidate(exe, &args(line)), "{exe} {line:?}");
        }
        assert!(!is_offload_candidate("go.exe", &args(&["build"])));
        assert!(!is_offload_candidate("java.exe", &args(&["-jar", "s.jar", "server"])));
    }

    #[test]
    fn a_job_the_mesh_is_running_is_never_moved_again() {
        let args = vec!["python".to_string(), "job.py".to_string()];
        let task_dir = Path::new(r"C:\Users\a\AppData\Local\Temp\mesh-tasks\task-1");
        assert!(is_internal_runtime_context(&args, Some(task_dir)));
    }

    #[test]
    fn a_script_named_on_the_command_line_is_staged() {
        let dir = job_dir();
        let inputs = auto_capture_inputs(
            &["python".to_string(), "mesh_job.py".to_string()],
            &dir,
        );
        assert!(inputs.contains(&"mesh_job.py".to_string()), "got {inputs:?}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_sibling_module_is_staged_so_imports_keep_working() {
        let dir = job_dir();
        let inputs = auto_capture_inputs(
            &["python".to_string(), "mesh_job.py".to_string()],
            &dir,
        );
        assert!(inputs.contains(&"helper.py".to_string()), "got {inputs:?}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn unrelated_media_next_to_the_script_is_not_shipped() {
        // The failure this prevents: a 50 MB video beside a 2 KB script failed
        // the staging of a job that never opened it, so the job failed too.
        let dir = job_dir();
        let inputs = auto_capture_inputs(
            &["python".to_string(), "mesh_job.py".to_string()],
            &dir,
        );
        assert!(
            !inputs.contains(&"source_clip.mp4".to_string()),
            "media nobody asked for must not leave the device: {inputs:?}"
        );
        assert!(
            !inputs.contains(&"notes.bin".to_string()),
            "unknown files must not leave the device: {inputs:?}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn media_named_on_the_command_line_is_staged() {
        // ffmpeg -i clip.mp4: the file *is* the job, so it must travel whatever
        // its size or extension.
        let dir = job_dir();
        let inputs = auto_capture_inputs(
            &[
                "ffmpeg".to_string(),
                "-i".to_string(),
                "source_clip.mp4".to_string(),
                "out.mp4".to_string(),
            ],
            &dir,
        );
        assert!(
            inputs.contains(&"source_clip.mp4".to_string()),
            "a named input must be staged: {inputs:?}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn files_outside_the_working_directory_are_never_staged() {
        let dir = job_dir();
        let outside = std::env::temp_dir().join(format!(
            "mesh-outside-{}.py",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::write(&outside, "secret = 1\n").expect("outside file");

        let inputs = auto_capture_inputs(
            &[
                "python".to_string(),
                outside.to_string_lossy().to_string(),
            ],
            &dir,
        );
        assert!(
            inputs.iter().all(|name| !name.contains("mesh-outside-")),
            "a path outside the job folder is not ours to copy: {inputs:?}"
        );
        std::fs::remove_file(&outside).ok();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn cpu_pressure_uses_inverse_of_reserve_as_ceiling() {
        // Reserve 85% free -> offload ceiling is 15% utilisation; 73% load is over limit.
        assert!(is_cpu_under_pressure(73.0, 85.0));
        assert!(is_cpu_under_pressure(15.0, 85.0));
        assert!(!is_cpu_under_pressure(14.0, 85.0));
        // Default reserve 25% free -> ceiling 75%.
        assert!(!is_cpu_under_pressure(60.0, 25.0));
        assert!(is_cpu_under_pressure(75.0, 25.0));
    }

    #[test]
    fn protected_host_exes_are_never_intercepted() {
        assert!(is_protected_host_exe("mesh-agent.exe"));
        assert!(is_protected_host_exe("Antigravity.exe"));
        assert!(is_protected_host_exe("powershell.exe"));
        assert!(!is_protected_host_exe("python.exe"));
        assert!(!is_protected_host_exe("ffmpeg.exe"));
        assert!(is_protected_host_exe("taskkill.exe"));
        assert!(is_internal_runtime_context(
            &["node.exe".into(), "mcp/dist/index.js".into(), "--mode=visualization".into()],
            Some(Path::new(r"C:\Users\u\.gemini\config\plugins\foo")),
        ));
        assert!(!is_internal_runtime_context(
            &["python.exe".into(), "heavy.py".into()],
            Some(Path::new(r"C:\Users\u\AppData\Local\Temp\mesh-work")),
        ));
    }

    #[test]
    fn extracts_restartable_python_script_and_skips_repl() {
        let py = Path::new(r"C:\Python314\python.exe");
        // Interactive REPL (no script/args) -> None
        assert!(extract_restartable_run_request(py, &["python.exe".into()], None, 512).is_none());
        // Script -> Some(RunRequest)
        let req = extract_restartable_run_request(
            py,
            &["python.exe".into(), "heavy.py".into()],
            None,
            512 * 1024 * 1024,
        )
        .expect("should build RunRequest");
        assert_eq!(req.args, vec!["heavy.py"]);
        assert_eq!(req.memory_bytes, Some(512 * 1024 * 1024));
    }

    #[test]
    fn ollama_one_shot_is_replayable_but_server_is_not() {
        let ollama = Path::new(r"C:\Users\u\AppData\Local\Programs\Ollama\ollama.exe");
        // `ollama run ...` is a batch generation: replay it by name, not by the
        // origin's absolute path, so the worker uses its own install.
        let req = extract_restartable_run_request(
            ollama,
            &["ollama.exe".into(), "run".into(), "llama3".into(), "hi".into()],
            None,
            1_000,
        )
        .expect("one-shot ollama run should be offloadable");
        assert_eq!(req.program, "ollama");
        assert_eq!(req.args, vec!["run", "llama3", "hi"]);

        // `ollama serve` holds a model in memory. Killing it to replay elsewhere
        // destroys what the user was using, so it must never be turned into a job.
        assert!(extract_restartable_run_request(
            ollama,
            &["ollama.exe".into(), "serve".into()],
            None,
            1_000,
        )
        .is_none());
    }

    #[test]
    fn shells_are_never_replayed_on_a_peer() {
        // A shell command's meaning depends on the origin's quoting, variables
        // and builtins; replaying the string elsewhere is not the same work.
        for exe in ["cmd.exe", "powershell.exe", "pwsh.exe"] {
            let path = PathBuf::from(format!(r"C:\Windows\System32\{exe}"));
            assert!(
                extract_restartable_run_request(
                    &path,
                    &[exe.into(), "/c".into(), "echo".into(), "hi".into()],
                    None,
                    1_000,
                )
                .is_none(),
                "{exe} must not be offloaded"
            );
        }
    }
}
