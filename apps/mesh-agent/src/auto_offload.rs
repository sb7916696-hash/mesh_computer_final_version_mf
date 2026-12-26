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
/// Rounds the processor must be busy for, on average, so that a short burst
/// moves nothing.
const LOAD_READINGS: usize = 3;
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
    // Other shells. Moved, a `cd` to a folder the other laptop lacks fails and
    // the commands after it run wherever the shell happens to be.
    "bash.exe",
    "sh.exe",
    "zsh.exe",
    "fish.exe",
    "nu.exe",
    "wsl.exe",
    "opencode.exe",
    "opencode-cli.exe",
    "opencode-desktop.exe",
    "freecode.exe",
    "agy.exe",
];

/// AI coding assistants, by program name without `.exe`.
const AI_TOOLS: &[&str] = &[
    "claude",
    "codex",
    "opencode",
    "opencode-cli",
    "opencode-desktop",
    "freecode",
    "agy",
    "aider",
    "gemini",
    "goose",
    "cursor",
    "antigravity",
    "antigravity ide",
    "language_server",
];

/// The same assistants when they run as a script inside `node`.
const AI_PACKAGES: &[&str] = &["claude-code", r"@openai\codex", "gemini-cli", "opencode-ai"];

fn is_ai_tool(name: &str, args: &[String]) -> bool {
    let name = name.to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    AI_TOOLS.contains(&name)
        || (name == "node"
            && args.iter().any(|arg| {
                let arg = arg.to_ascii_lowercase().replace('/', "\\");
                AI_PACKAGES.iter().any(|package| arg.contains(package))
            }))
}

/// Whether an AI assistant is anywhere above this process. Everything it starts,
/// a shell and then the script in that shell, belongs to its session: it uses
/// this laptop's paths and waits for the result here.
pub(crate) fn under_an_ai_tool(sys: &sysinfo::System, pid: sysinfo::Pid) -> bool {
    let Some(mut child) = sys.process(pid) else {
        return false;
    };
    // Bounded, so a reused process number cannot make this loop.
    for _ in 0..16 {
        let Some(parent) = child.parent().and_then(|p| sys.process(p)) else {
            return false;
        };
        // A parent younger than its child is another program with the old number.
        if parent.start_time() > child.start_time() {
            return false;
        }
        let args: Vec<String> = parent.cmd().iter().map(|a| a.to_string_lossy().into_owned()).collect();
        if is_ai_tool(&parent.name().to_string_lossy(), &args) {
            return true;
        }
        child = parent;
    }
    false
}

/// Python libraries that do their work on a graphics card when there is one.
const GPU_LIBRARIES: &[&str] = &[
    "torch",
    "tensorflow",
    "jax",
    "diffusers",
    "transformers",
    "cupy",
    "ultralytics",
];

/// Whether what this program starts belongs to it.
pub(crate) fn is_protected_parent(name: &str) -> bool {
    PROTECTED_PARENTS.iter().any(|p| p.eq_ignore_ascii_case(name))
}

/// Installed as a Windows package, such as the `python` launcher. No other
/// laptop can start it; the program it starts here is the one to move.
pub(crate) fn is_packaged(exe: &Path) -> bool {
    exe.to_string_lossy().to_ascii_lowercase().contains(r"\windowsapps\")
}

/// Whether this command is the kind that runs far faster on a graphics card.
pub(crate) fn wants_gpu(exe_name: &str, args: &[String], cwd: Option<&Path>) -> bool {
    let name = exe_name.to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    let has = |wanted: &[&str]| args.iter().any(|a| wanted.contains(&a.as_str()));
    match name {
        "blender" => {
            has(&["-b", "--background"]) && has(&["-f", "-a", "--render-frame", "--render-anim"])
        }
        "ffmpeg" => args.iter().any(|a| a.contains("nvenc") || a.contains("cuda")),
        "llama-completion" => has(&["-ngl", "--n-gpu-layers", "--gpu-layers"]),
        "python" | "pythonw" | "python3" => args
            .iter()
            .find(|a| a.to_ascii_lowercase().ends_with(".py"))
            .and_then(|script| {
                let script = Path::new(script);
                let path = if script.is_absolute() {
                    script.to_path_buf()
                } else {
                    cwd?.join(script)
                };
                std::fs::metadata(&path).ok().filter(|m| m.len() < 1 << 20)?;
                std::fs::read_to_string(path).ok()
            })
            .is_some_and(|text| imports_a_gpu_library(&text)),
        _ => false,
    }
}

/// Whether this is a Python program that shares its own work with the room
/// (`mesh.py`). Moving it too would only put it further from its pieces.
pub(crate) fn shares_itself(args: &[String], cwd: Option<&Path>) -> bool {
    let Some(script) = args.iter().find(|a| a.to_ascii_lowercase().ends_with(".py")) else {
        return false;
    };
    let path = cwd.map_or_else(|| PathBuf::from(script), |cwd| cwd.join(script));
    path.file_name().is_some_and(|name| name.eq_ignore_ascii_case("mesh.py"))
        || std::fs::metadata(&path).is_ok_and(|m| m.len() < 1 << 20)
            && std::fs::read_to_string(path).is_ok_and(|text| imports_any(&text, &["mesh"]))
}

fn imports_a_gpu_library(script: &str) -> bool {
    imports_any(script, GPU_LIBRARIES)
}

fn imports_any(script: &str, wanted: &[&str]) -> bool {
    script.lines().map(str::trim).any(|line| {
        let Some(rest) = line.strip_prefix("import ").or_else(|| line.strip_prefix("from ")) else {
            return false;
        };
        let rest = rest.split(" import ").next().unwrap_or(rest);
        rest.split(',').any(|module| {
            let root = module.trim().split(['.', ' ']).next().unwrap_or_default();
            wanted.contains(&root)
        })
    })
}

/// Messages that mean the other device could not run the program at all.
const MOVE_FAILED: &[&str] = &[
    "cannot start",
    "cannot reach the laptop",
    "No module named",
    "Cannot find module",
];

/// Messages that mean the program looked for something on the laptop it was
/// started on, such as a database, and did not find it on the other one.
///
/// General words on purpose: any program in any language may be moved, and
/// their messages cannot all be known. A wrong guess only runs it once more.
const NEEDS_THIS_LAPTOP: &[&str] = &[
    "10061",
    "econnrefused",
    "refused",
    "certificate",
    "not found",
    "no such file",
    "no such module",
    "no module named",
    "cannot find",
    "can't find",
    "can not find",
    "could not find",
    "couldn't find",
    "could not be found",
    "cannot open",
    "could not open",
    "could not load",
    "failed to load",
    "unable to locate",
    "unable to find",
    "not recognized",
    "not installed",
    "not registered",
    "does not exist",
    "doesn't exist",
    "permission denied",
    "access is denied",
    "is missing",
    "no license",
    "winerror",
];

/// A large file did not come over the network in time. What did arrive is
/// kept over there, so the same command may well work next time.
const TOO_SLOW: &[&str] = &["winerror 1359", "internal error occurred", "network name is no longer"];

/// How Windows ends a program it could not even start: a missing or wrong DLL.
const COULD_NOT_LOAD: &[i32] = &[0xC000_0135_u32 as i32, 0xC000_007B_u32 as i32, 0xC000_0142_u32 as i32, 0xC000_0139_u32 as i32];

/// Whether `pid` was started, directly or not, by one of `moved`.
fn started_by(sys: &System, pid: sysinfo::Pid, moved: &HashSet<u32>) -> bool {
    let mut at = pid;
    for _ in 0..16 {
        let Some(parent) = sys.process(at).and_then(|p| p.parent()) else {
            return false;
        };
        if moved.contains(&parent.as_u32()) {
            return true;
        }
        at = parent;
    }
    false
}

const PROTECTED_PARENTS: &[&str] = &[
    // Already decided at launch; never stopped afterwards.
    "mesh-launch.exe",
    // Helpers Mesh started for itself, such as the screen capture.
    "mesh-agent.exe",
    "mesh-daemon.exe",
    "mesh-guest.exe",
    "mesh-desktop.exe",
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

/// As above, but a server counts as movable: its port is opened here too.
pub(crate) fn holds_a_pipe(args: &[String]) -> bool {
    args.iter().map(|a| a.to_ascii_lowercase()).any(|a| a == "--stdio" || a.contains("stream-json") || a.contains("mcp"))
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

/// As above; `allowed` means the caller found that this program may be moved,
/// though it is not one of the known kinds.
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

    if !allowed && !is_offload_candidate(&exe_name, &args) {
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

/// Whether a program with this name as parent was typed or opened by a person.
pub(crate) fn started_by_person(parent: &str) -> bool {
    ["cmd.exe", "powershell.exe", "pwsh.exe", "bash.exe", "nu.exe", "explorer.exe", "windowsterminal.exe"]
        .iter()
        .any(|s| s.eq_ignore_ascii_case(parent))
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
            .with_cwd(UpdateKind::OnlyIfNotSet)
            .with_environ(UpdateKind::OnlyIfNotSet);

        sys.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh_kind);

        // Seed existing PIDs so we don't kill pre-existing apps on agent startup.
        let self_pid = std::process::id();
        let mut seen_pids: HashSet<u32> = sys.processes().keys().map(|p| p.as_u32()).collect();
        let mut relieved_pids: HashSet<u32> = HashSet::new();
        let mut first_seen_ms: HashMap<u32, i64> = HashMap::new();
        // Jobs brought back here after a peer could not start them.
        let exempt: Arc<std::sync::Mutex<HashSet<u32>>> = Arc::default();
        // Moved whole, with whatever they start.
        let mut moved: HashSet<u32> = HashSet::new();
        // Commands that did not work elsewhere, though their program may.
        let here_only: Arc<std::sync::Mutex<HashSet<Vec<String>>>> = Arc::default();
        // The processor's last few readings. What the rest of the app uses comes too
        // seldom to notice a program before it is too late to move it.
        let mut load = std::collections::VecDeque::from([0f32; LOAD_READINGS]);
        sys.refresh_cpu_usage();
        let mut saved_ms = 0i64;
        let mut started: HashMap<u32, (String, i64)> = HashMap::new();
        // How far the user lets it go, read again on every round.
        let mut wish;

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

            sys.refresh_cpu_usage();
            load.pop_front();
            load.push_back(sys.global_cpu_usage());
            sys.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh_kind);
            let now_ms = chrono::Utc::now().timestamp_millis();
            wish = crate::moving::Moving::load(&state.config.data_dir);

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
            moved.retain(|pid| live_pids.contains(pid));
            first_seen_ms.retain(|pid, _| live_pids.contains(pid));

            let caps = state.runtime.capabilities().await;
            let policy = state.policy.read().await.clone();
            let avail_mem = caps.memory.available_bytes;
            let under_mem_pressure = avail_mem <= policy.reserve_memory_bytes;
            let recent = load.iter().sum::<f32>() / load.len() as f32;
            let under_cpu_pressure =
                is_cpu_under_pressure(caps.cpu.utilization_percent.max(recent), policy.reserve_cpu_percent);
            let system_struggling = under_mem_pressure || under_cpu_pressure;

            // Collect candidate PIDs to evaluate (newly launched or heavy un-relieved).
            // `broad`: only because the user chose "everything". `eager`: to be moved
            // even though this laptop has room.
            let mut candidates: Vec<(u32, PathBuf, Vec<String>, Option<PathBuf>, u64, bool, bool)> = Vec::new();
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
                if under_an_ai_tool(&sys, *pid_obj) {
                    continue;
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
                // Another laptop's program, running here for it.
                let guest = mesh_guest::in_store(exe_path)
                    || proc_info.cwd().is_some_and(mesh_guest::in_store)
                    || proc_info.environ().iter().any(|v| {
                        v.to_str().is_some_and(|v| v.starts_with(mesh_guest::GUEST_MARK))
                    });
                let arguments = cmd_check.get(1..).unwrap_or_default();
                let by_hand = crate::moving::by_person(&sys, *pid_obj);
                let broad = wish.everything && by_hand && crate::moving::anything(exe_path, arguments);
                if guest
                    || is_packaged(exe_path)
                    || (!broad && is_internal_runtime_context(&cmd_check, proc_info.cwd()))
                {
                    continue;
                }

                let is_new = seen_pids.insert(pid);
                if is_new && shares_itself(arguments, proc_info.cwd()) {
                    relieved_pids.insert(pid);
                }
                if is_new {
                    first_seen_ms.insert(pid, now_ms);
                }

                // Learned from even when nothing will be done about it: a busy
                // laptop is exactly the one that needs to know next time.
                let rss = proc_info.memory();
                let proc_cpu = proc_info.cpu_usage();
                state.apps.observe(&exe_name, rss, proc_cpu, now_ms);
                if is_new {
                    started.insert(pid, (exe_name.clone(), now_ms));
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

                // What it used last time counts, because at launch it is small.
                let expected = rss.max(state.apps.expected_memory(&exe_name));
                let in_launch_window = first_seen_ms
                    .get(&pid)
                    .is_some_and(|t| now_ms - *t <= config.auto_offload.launch_window_ms as i64);

                // Evaluate newly launched processes OR already-running heavy/active processes
                // whenever the host has crossed its CPU/RAM threshold.
                let is_heavy_or_active = rss >= HEAVY_RSS_BYTES || proc_cpu >= 10.0;
                // GPU work is small when it starts, and moves even from an idle laptop.
                let for_gpu = is_new
                    && wants_gpu(&exe_name, arguments, proc_info.cwd());
                // Given a second first: most commands are over by then, and
                // starting one elsewhere takes longer than it would.
                let settled = first_seen_ms.get(&pid).is_some_and(|t| now_ms - *t >= 1_000);
                let rule = state.apps.rule(&exe_name);
                let app = state.apps.get(&exe_name).unwrap_or_default();
                let eager = in_launch_window
                    && settled
                    && (rule == AppRule::Always
                        || (wish.when_idle
                            && by_hand
                            && (broad || is_offload_candidate(&exe_name, arguments))
                            && app.worth_it_when_idle()
                            && !app.resting(now_ms)));
                if ((is_new || in_launch_window)
                    && (system_struggling || expected >= HEAVY_RSS_BYTES))
                    || (system_struggling && is_heavy_or_active)
                    || for_gpu
                    || eager
                {
                    let cmd: Vec<String> = proc_info
                        .cmd()
                        .iter()
                        .map(|s| s.to_string_lossy().to_string())
                        .collect();
                    let cwd = proc_info.cwd().map(|p| p.to_path_buf());
                    candidates.push((pid, exe_path.to_path_buf(), cmd, cwd, rss, broad, eager));
                }
            }

            // Whoever started the others first: they go with it.
            let depth = |pid: u32| {
                std::iter::successors(sys.process(sysinfo::Pid::from_u32(pid)), |p| sys.process(p.parent()?)).take(16).count()
            };
            candidates.sort_by_key(|c| depth(c.0));

            for (pid, exe_path, cmd, cwd, rss, broad, eager) in candidates {
                if started_by(&sys, sysinfo::Pid::from_u32(pid), &moved) {
                    relieved_pids.insert(pid);
                    continue;
                }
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
                // The user's own word that this windowed program may move.
                input.user_marked_streamable = matches!(state.apps.rule(&exe_name), AppRule::Allow | AppRule::Always);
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
                let needs_gpu = wants_gpu(&exe_name, cmd.get(1..).unwrap_or_default(), cwd.as_deref())
                    && match &state.coordinator {
                        Some(c) => crate::guest::room(c).await.gpu,
                        None => false,
                    };
                let fits_here = !system_struggling && expected <= headroom;
                if fits_here && !needs_gpu && !eager {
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
                let app = state.apps.get(&exe_name).unwrap_or_default();
                // Only what a person started. A step another program started,
                // such as a compiler's inner stage, fails that program if moved.
                let by_hand = sys
                    .process(sysinfo::Pid::from_u32(pid))
                    .and_then(|p| p.parent())
                    .and_then(|p| sys.process(p))
                    .is_some_and(|p| started_by_person(&p.name().to_string_lossy()));
                let learned = by_hand && crate::guest::learned_candidate(
                    &exe_path,
                    cmd.get(1..).unwrap_or_default(),
                    app.runs,
                    app.avg_duration_s,
                );
                // A program with a window moves when the user said it may, or
                // in "everything" mode when it is heavy. Games are streamed.
                let allowed = matches!(state.apps.rule(&exe_name), AppRule::Allow | AppRule::Always);
                let window = !is_console_program(&exe_path);
                let heavy_window = broad
                    && window
                    && system_struggling
                    && class_res.class != TaskClass::C
                    && crate::moving::heavy_window(&exe_path, &app);
                let resting = !allowed && app.resting(now_ms);
                let command: Vec<String> = cmd.iter().cloned().chain(cwd.iter().map(|c| c.to_string_lossy().into())).collect();
                let needed_here = here_only.lock().is_ok_and(|set| set.contains(&command));
                let partner = talks_to_a_partner(cmd.get(1..).unwrap_or_default());
                let can_restart_remote = (allowed || heavy_window || ((placeable || learned || broad) && !window))
                    && !resting
                    && !needed_here
                    && just_launched
                    && state.coordinator.is_some()
                    && state.runtime.registered();

                // With nobody to take it, stopping it would only lose time.
                let mut widened = learned;
                let has_peer = match &state.coordinator {
                    Some(c) if can_restart_remote => {
                        let room = crate::guest::room(c).await;
                        // Unlisted programs and servers need the drive method.
                        widened |= room.guest && (broad || allowed) || (allowed && !partner);
                        // Only the drive method can show a window.
                        (if window { room.guest } else { room.any })
                            // For speed alone, only to a laptop with time for it.
                            && (!fits_here || needs_gpu || room.free)
                    }
                    _ => false,
                };
                // Why the program stays here, kept with the decision.
                let mut stayed = if !just_launched {
                    "noticed too long after it started".to_string()
                } else if resting {
                    format!("it did not work on another laptop {} times", app.failed_moves)
                } else if needed_here {
                    "this command did not work on another laptop".to_string()
                } else if state.coordinator.is_none() || !state.runtime.registered() {
                    "the room could not be reached".to_string()
                } else if !can_restart_remote {
                    "not a kind of program Mesh moves".to_string()
                } else {
                    "no other laptop can take it".to_string()
                };
                if can_restart_remote && has_peer {
                    stayed = format!("its command cannot be run elsewhere ({} words)", cmd.len());
                    if let Some(mut req) =
                        run_request(&exe_path, &cmd, cwd.as_deref(), expected, widened)
                    {
                        if needs_gpu {
                            req.gpu_required = Some(true);
                        }
                        let (prepared, mut decision, _v2, _strategy, log_entry) =
                            evaluate_decision(&state, &task_id, &req, now_ms, false).await;
                        // Also what keeps the scheduler from handing it back here.
                        if needs_gpu {
                            decision.outcome = AdmissionOutcome::Offload;
                            decision.reason = "needs a graphics card that another device has".into();
                        }
                        if eager && decision.outcome != AdmissionOutcome::Offload {
                            decision.outcome = AdmissionOutcome::Offload;
                            decision.reason = "you chose to use the other laptops even when this one is idle".into();
                        }
                        // An unlisted kind has no plan of its own to be judged by.
                        if broad && !fits_here {
                            decision.outcome = AdmissionOutcome::Offload;
                        }
                        stayed.clone_from(&decision.reason);

                        if decision.outcome == AdmissionOutcome::Offload || (window && (allowed || heavy_window)) {
                            // From this laptop's own disk when a peer can do that:
                            // nothing to install there, nothing left out.
                            let from_disk = match state.coordinator.clone() {
                                Some(c) if crate::guest::peer_ready(&c).await => {
                                    let env = sys.process(sysinfo::Pid::from_u32(pid)).map(|p| p.environ());
                                    // A virtual environment's python starts the
                                    // base python, which alone finds none of the
                                    // environment's packages.
                                    let launcher = env
                                        .unwrap_or_default()
                                        .iter()
                                        .filter_map(|v| v.to_str()?.split_once('='))
                                        .find(|(k, _)| *k == "__PYVENV_LAUNCHER__")
                                        .map(|(_, v)| v.to_string())
                                        .filter(|v| !v.is_empty() && exe_name.to_ascii_lowercase().starts_with("python"));
                                    let started = mesh_guest::Command {
                                        window: !is_console_program(&exe_path),
                                        held: pid,
                                        exe: launcher.unwrap_or_else(|| exe_path.to_string_lossy().into()),
                                        args: req.args.clone(),
                                        cwd: req.cwd.clone(),
                                        env: env
                                            .unwrap_or_default()
                                            .iter()
                                            .filter_map(|v| v.to_str()?.split_once('='))
                                            .map(|(k, v)| (k.to_string(), v.to_string()))
                                            .collect(),
                                    };
                                    crate::guest::admit(&state.identity.node_id, started).await
                                }
                                _ => None,
                            };
                            let (lease, live) = from_disk.unzip();
                            let plan = match &lease {
                                Some(lease) => Ok(offload::prepare_guest(&req, &prepared, &decision, lease)),
                                None => offload::prepare(&state.config, &task_id, &req, &prepared, &decision),
                            };
                            if let Err(error) = &plan {
                                stayed = format!("the job could not be prepared: {error}");
                            }
                            if let (Some(coordinator), Ok(plan)) = (state.coordinator.clone(), plan) {
                                // A console program is held, not stopped: it ends with the
                                // result's exit code, or runs on after all. A window cannot
                                // be held without looking hung, so that one is stopped.
                                let mut hold = match window {
                                    false => crate::launch::Hold::take(pid).await,
                                    true => None,
                                };
                                stayed = "it could not be paused for the move".to_string();
                                let taken = hold.is_some()
                                    || (window
                                        && sys
                                            .process(sysinfo::Pid::from_u32(pid))
                                            .is_some_and(|p| p.kill()));
                                if taken {
                                    // Held or stopped early, so its short life
                                    // says nothing about how long it runs.
                                    started.remove(&pid);
                                    moved.insert(pid);
                                    if hold.is_some() {
                                        let _ = trim_working_set(pid);
                                    }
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
                                        guest: lease,
                                    };
                                    let parent = sys
                                        .process(sysinfo::Pid::from_u32(pid))
                                        .and_then(|p| p.parent())
                                        .map(|p| p.as_u32());
                                    // A held program still has its own terminal to print in.
                                    let terminal = if hold.is_some() { Some(pid) } else { parent };
                                    // Set once the program has been given something typed.
                                    let typed = Arc::<std::sync::atomic::AtomicBool>::default();
                                    let printer = tokio::spawn(crate::launch::show_in_terminal(
                                        terminal,
                                        live,
                                        typed.clone(),
                                    ));
                                    let apps = state.apps.clone();
                                    let name = exe_name.clone();
                                    // Not yet seen working elsewhere, so a failure there
                                    // may be the other laptop's and not the program's.
                                    let unproven = broad && !placeable && app.moved_runs == 0;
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
                                    let here_only = Arc::clone(&here_only);
                                    let local_exe = exe_path.clone();
                                    let local_args: Vec<String> =
                                        cmd.iter().skip(1).cloned().collect();
                                    let local_cwd = PathBuf::from(&req.cwd);
                                    tokio::spawn(async move {
                                        // The remote worker streams chunks back; keep
                                        // draining so the pipe never blocks, but keep
                                        // the final report's stdout/stderr too. Those
                                        // used to be dropped here, so a user whose
                                        // process was killed saw "Completed" and
                                        // nothing else.
                                        let drain = tokio::spawn(async move {
                                            while rx.recv().await.is_some() {}
                                        });
                                        let run = offload::execute(job, tx, cancel_rx, outbox);
                                        tokio::pin!(run);
                                        let mut closed = false;
                                        let report = loop {
                                            tokio::select! {
                                                report = &mut run => break report,
                                                () = crate::launch::gone(&mut hold) => {
                                                    // The person closed it: stop the work too.
                                                    closed = true;
                                                    hold = None;
                                                    let _ = cancel_tx.send(true);
                                                }
                                            }
                                        };
                                        let _ = drain.await;
                                        tracing::info!(
                                            task = %report.remote_task_id,
                                            state = %report.state,
                                            device = ?report.device,
                                            "auto-offloaded external process finished"
                                        );
                                        // Unless the other device gave a real answer,
                                        // the program still has to run here.
                                        let failed = !closed && !report.succeeded() && report.state != "cancelled";
                                        let says = |list: &[&str]| {
                                            [&report.stderr, &report.error, &report.stdout]
                                                .into_iter()
                                                .flatten()
                                                .any(|e| list.iter().any(|m| e.contains(m) || e.to_lowercase().contains(m)))
                                        };
                                        let needs_this_laptop = failed
                                            && (says(NEEDS_THIS_LAPTOP) || report.exit_code.is_some_and(|c| COULD_NOT_LOAD.contains(&c)));
                                        let run_here = failed
                                            // What was typed is gone; it cannot be read again.
                                            && !typed.load(std::sync::atomic::Ordering::SeqCst)
                                            && (report.device.is_none()
                                                || unproven
                                                || matches!(report.exit_code, None | Some(0))
                                                || needs_this_laptop
                                                || says(MOVE_FAILED));
                                        // One script's trouble says little about the next
                                        // one, so for programs known to move it is the
                                        // command that stays, not the program.
                                        let for_command = run_here && report.device.is_some() && (placeable || needs_this_laptop);
                                        // The other laptop's doing, not the program's.
                                        let left = failed && says(&[mesh_types::DEVICE_LEFT]);
                                        if for_command && !left && !says(TOO_SLOW) {
                                            if let Ok(mut set) = here_only.lock() {
                                                set.insert(command);
                                            }
                                        }
                                        if !for_command && !left && !closed && report.device.is_some() && report.state != "cancelled" {
                                            let seconds = report.latency_ms as f64 / 1000.0;
                                            apps.moved(&name, !run_here, seconds, chrono::Utc::now().timestamp_millis());
                                        }
                                        let held = hold.take();
                                        let respawn = run_here && window && held.is_none();
                                        match held {
                                            // Dropping the hold lets it run.
                                            Some(_held) if run_here => tracing::warn!(
                                                task = %report.remote_task_id,
                                                "the move did not work; running it here"
                                            ),
                                            Some(held) => {
                                                // The last output first: its terminal closes with it.
                                                let _ = tokio::time::timeout(Duration::from_secs(5), printer).await;
                                                let code = report
                                                    .exit_code
                                                    .unwrap_or(i32::from(!report.succeeded()));
                                                held.end(code).await;
                                            }
                                            None => {}
                                        }
                                        if respawn {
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
                // It was only to be moved for speed; it is no trouble here.
                if fits_here {
                    tracing::info!(pid, exe = %exe_name, %stayed, "not moved");
                    continue;
                }
                let _ = set_process_priority(pid, ReliefPriority::BelowNormal);
                let _ = set_process_eco_qos(pid, true);
                if under_mem_pressure {
                    let _ = trim_working_set(pid);
                }

                let reason = format!(
                    "Applied local relief (EcoQoS + BelowNormal) to `{exe_name}` (pid {pid}, rss {} MiB) under system pressure; not moved: {stayed}",
                    rss / (1024 * 1024)
                );
                tracing::info!(pid, exe = %exe_name, %stayed, "not moved");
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
    fn only_a_persons_own_programs_are_learned_and_moved() {
        assert!(started_by_person("PowerShell.exe"));
        assert!(!started_by_person("g++.exe"));
    }

    #[test]
    fn windows_packaged_launchers_are_left_alone() {
        assert!(is_packaged(Path::new(
            r"C:\Program Files\WindowsApps\PythonSoftwareFoundation.PythonManager_1\python.exe"
        )));
        assert!(!is_packaged(Path::new(
            r"C:\Users\me\AppData\Local\Python\pythoncore-3.14-64\python.exe"
        )));
    }

    #[test]
    fn graphics_card_work_is_recognised() {
        assert!(imports_a_gpu_library("import os, torch\n"));
        assert!(imports_a_gpu_library("    from tensorflow.keras import layers\n"));
        assert!(!imports_a_gpu_library("import torchless\nfrom os import path\n"));
        assert!(wants_gpu("ffmpeg.exe", &["-c:v".into(), "h264_nvenc".into()], None));
        assert!(!wants_gpu("ffmpeg.exe", &["-c:v".into(), "libx264".into()], None));
        assert!(wants_gpu("blender.exe", &["-b".into(), "a.blend".into(), "-a".into()], None));
    }

    #[test]
    fn shells_and_ai_tools_stay_on_this_laptop() {
        assert!(is_protected_host_exe("bash.exe"));
        assert!(is_protected_host_exe("opencode-cli.exe"));
        assert!(is_ai_tool("Claude.exe", &[]));
        assert!(is_ai_tool(
            "node.exe",
            &["node".into(), "C:/npm/node_modules/@anthropic-ai/claude-code/cli.js".into()],
        ));
        assert!(!is_ai_tool("node.exe", &["node".into(), "build.js".into()]));
        assert!(!is_ai_tool("powershell.exe", &[]));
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
