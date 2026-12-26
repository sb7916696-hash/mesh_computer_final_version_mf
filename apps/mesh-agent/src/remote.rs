//! "Run on another laptop", asked for by the user: a folder and a command are
//! sent to a peer and the files it makes come back. Because the whole folder
//! travels, a tool kept in it runs on a laptop that never had it installed.
//! With a port, the program is a website or API: the peer serves it and this
//! laptop forwards `127.0.0.1:port` to it.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use mesh_types::AdmissionOutcome;
use serde::{Deserialize, Serialize};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};

use crate::control::{evaluate_decision, ControlState, RunRequest};
use crate::offload;

#[derive(Debug, Clone, Deserialize)]
pub struct RemoteRequest {
    pub folder: String,
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub port: Option<u16>,
    /// Variables for the program, on top of this laptop's.
    #[serde(default)]
    pub env: HashMap<String, String>,
    /// The one device that should run it.
    #[serde(default)]
    pub node: Option<String>,
    /// A Python script to run here with its pool spread over the room.
    #[serde(default)]
    pub share: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct RemoteJob {
    pub id: String,
    pub command: String,
    pub state: String,
    pub device: Option<String>,
    pub port: Option<u16>,
    pub output: String,
    /// Where the program's window can be seen, while it is open.
    pub window: Option<String>,
}

type Jobs = Mutex<HashMap<String, (RemoteJob, watch::Sender<bool>)>>;

fn jobs() -> &'static Jobs {
    static JOBS: std::sync::OnceLock<Jobs> = std::sync::OnceLock::new();
    JOBS.get_or_init(Default::default)
}

fn update(id: &str, change: impl FnOnce(&mut RemoteJob)) {
    if let Some((job, _)) = jobs().lock().unwrap_or_else(|e| e.into_inner()).get_mut(id) {
        change(job);
    }
}

pub fn list() -> Vec<RemoteJob> {
    let guard = jobs().lock().unwrap_or_else(|e| e.into_inner());
    let mut list: Vec<RemoteJob> = guard.values().map(|(j, _)| j.clone()).collect();
    list.sort_by(|a, b| b.id.cmp(&a.id));
    list
}

/// Show a job's window again after it was closed here.
pub fn reopen(id: &str) -> bool {
    let url = list().into_iter().find(|j| j.id == id).and_then(|j| j.window);
    url.inspect(|url| crate::guest::open_window(url)).is_some()
}

pub fn stop(id: &str) -> bool {
    let guard = jobs().lock().unwrap_or_else(|e| e.into_inner());
    guard.get(id).is_some_and(|(_, cancel)| cancel.send(true).is_ok())
}

/// A program kept inside the folder is named relative to it, so the peer runs
/// the copy that was sent instead of looking for its own.
pub fn program_name(folder: &std::path::Path, program: &str) -> String {
    let trimmed = program.trim().trim_start_matches(".\\").trim_start_matches("./");
    for candidate in [trimmed.to_string(), format!("{trimmed}.exe")] {
        if folder.join(&candidate).is_file() {
            return format!("./{}", candidate.replace('\\', "/"));
        }
    }
    program.trim().to_string()
}

pub async fn start(state: ControlState, request: RemoteRequest) -> anyhow::Result<RemoteJob> {
    let folder = PathBuf::from(request.folder.trim().trim_matches('"'));
    anyhow::ensure!(folder.is_dir(), "that folder does not exist");
    anyhow::ensure!(folder.parent().is_some(), "choose a project folder, not a whole drive");
    anyhow::ensure!(!request.program.trim().is_empty(), "enter the program to run");
    let coordinator = state
        .coordinator
        .clone()
        .ok_or_else(|| anyhow::anyhow!("join or create a room first"))?;

    if request.share {
        return share(&folder, &request);
    }

    // Bind first: a taken port must fail now, not after the files have gone.
    let listener = match request.port {
        Some(port) => Some(
            TcpListener::bind(("127.0.0.1", port))
                .await
                .map_err(|e| anyhow::anyhow!("port {port} is not free here: {e}"))?,
        ),
        None => None,
    };

    let now = chrono::Utc::now().timestamp_millis();
    // Several may be started in the same millisecond.
    static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let id = format!("remote-{now}-{}", COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let run = RunRequest {
        program: match std::path::Path::new(request.program.trim()) {
            full if full.is_absolute() => {
                full.file_name().unwrap_or_default().to_string_lossy().into_owned()
            }
            _ => program_name(&folder, &request.program),
        },
        args: request.args.clone(),
        cwd: folder.to_string_lossy().to_string(),
        timeout_ms: Some(24 * 60 * 60 * 1000),
        ..Default::default()
    };
    let (prepared, mut decision, ..) = evaluate_decision(&state, &id, &run, now, false).await;
    // The user asked for another laptop, so local headroom does not decide.
    decision.outcome = AdmissionOutcome::Offload;
    decision.reason = "asked to run on another laptop".into();
    // A laptop with an old version takes these one at a time.
    for _ in 0..60 {
        if !crate::guest::busy() || crate::guest::room(&coordinator).await.any {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    // From this laptop's disk when a peer can: any program, nothing copied.
    let from_disk = match crate::guest::find_program(request.program.trim(), &folder) {
        Some(exe) if crate::guest::peer_ready(&coordinator).await => {
            let started = mesh_guest::Command {
                window: !crate::app_rules::is_console_program(&exe) && exe.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")),
                exe: exe.to_string_lossy().into(),
                args: request.args.clone(),
                cwd: folder.to_string_lossy().into(),
                held: 0,
                env: std::env::vars_os()
                    .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
                    .filter(|(k, _)| !request.env.contains_key(k))
                    .chain(request.env.clone())
                    .collect(),
            };
            crate::guest::admit(&state.identity.node_id, started).await
        }
        _ => None,
    };
    let (lease, live) = from_disk.unzip();
    if let Some(mut live) = live {
        let id = id.clone();
        tokio::spawn(async move {
            while let Some(output) = live.recv().await {
                let b = match output {
                    mesh_guest::owner::Output::Out(b) | mesh_guest::owner::Output::Err(b) => b,
                    mesh_guest::owner::Output::Window(url) => {
                        crate::guest::open_window(&url);
                        update(&id, |j| j.window = Some(url));
                        continue;
                    }
                    // Started from the app, where there is nowhere to type.
                    mesh_guest::owner::Output::Ask(answer) => {
                        let _ = answer.send(Default::default()).await;
                        continue;
                    }
                    mesh_guest::owner::Output::PortTaken => continue,
                };
                update(&id, |j| append(&mut j.output, &b));
            }
        });
    }
    let mut plan = match &lease {
        Some(lease) => offload::prepare_guest(&run, &prepared, &decision, lease),
        None => offload::prepare(&state.config, &id, &run, &prepared, &decision)?,
    };

    plan.submit.payload["remote_only"] = true.into();
    if let Some(node) = &request.node {
        plan.submit.payload["node"] = node.as_str().into();
    }

    let job = RemoteJob {
        id: id.clone(),
        command: format!("{} {}", request.program, request.args.join(" ")),
        state: "starting".into(),
        device: None,
        port: request.port,
        output: String::new(),
        window: None,
    };
    let (cancel, cancel_rx) = watch::channel(false);
    jobs()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id.clone(), (job.clone(), cancel));

    let offload = offload::OffloadJob {
        coordinator: coordinator.clone(),
        config: state.config.clone(),
        task_id: id.clone(),
        cwd: folder,
        plan,
        decision,
        guest: lease,
    };
    let outbox = state.runtime.outbox();
    let base = coordinator.base().to_string();
    tokio::spawn(async move {
        let (tx, mut rx) = mpsc::channel::<axum::body::Bytes>(32);
        let job_id = id.clone();
        let port = request.port;
        let watcher = tokio::spawn(async move {
            let mut listener = listener;
            let mut proxy = None;
            while let Some(line) = rx.recv().await {
                let Ok(event) = serde_json::from_slice::<serde_json::Value>(&line) else {
                    continue;
                };
                if let Some(device) = event["device"].as_str() {
                    update(&job_id, |j| j.device = Some(device.to_string()));
                }
                if let Some(state) = event["state"].as_str() {
                    let state = state.to_ascii_lowercase();
                    if state == "running" && listener.is_some() {
                        let device = list()
                            .into_iter()
                            .find(|j| j.id == job_id)
                            .and_then(|j| j.device);
                        if let (Some(host), Some(port)) = (peer_host(&base, device).await, port) {
                            if let Some(listener) = listener.take() {
                                proxy = Some(tokio::spawn(forward(listener, host, port)));
                            }
                        }
                    }
                    // The files are still on their way until the report comes.
                    let state = match state.as_str() {
                        "completed" | "failed" => "finishing".to_string(),
                        _ => state,
                    };
                    update(&job_id, |j| j.state = state);
                }
            }
            proxy
        });
        let report = offload::execute(offload, tx, cancel_rx, outbox).await;
        if let Ok(Some(proxy)) = watcher.await {
            proxy.abort();
        }
        update(&id, |j| {
            j.window = None;
            j.state = report.state.to_string();
            let error = report.error.as_deref().filter(|_| !report.succeeded());
            j.output = [report.stdout.as_deref(), report.stderr.as_deref(), error]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join("\n");
        });
    });
    Ok(job)
}

/// Run a Python script here through `mesh.py`, which shares its work.
fn share(folder: &std::path::Path, request: &RemoteRequest) -> anyhow::Result<RemoteJob> {
    use tokio::io::AsyncReadExt as _;
    let mut words = std::iter::once(request.program.trim()).chain(request.args.iter().map(String::as_str)).peekable();
    // "python work.py" and "work.py" mean the same here.
    words.next_if(|w| matches!(w.to_ascii_lowercase().as_str(), "python" | "python.exe" | "python3" | "py"));
    let script = words.next().map(|w| folder.join(w)).filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "py"));
    let script = script.ok_or_else(|| anyhow::anyhow!("only a Python script (.py) in that folder can be shared"))?;
    let sharer = std::env::current_exe()?.with_file_name("python").join("mesh.py");
    anyhow::ensure!(sharer.is_file(), "{} is missing; install Mesh again", sharer.display());
    let python = crate::guest::find_program("python", folder).unwrap_or_else(|| "python".into());
    let mut child = tokio::process::Command::new(python)
        .arg("-u")
        .arg(sharer)
        .arg(&script)
        .args(words)
        .current_dir(folder)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .creation_flags(0x0800_0000) // no console window
        .spawn()
        .map_err(|e| anyhow::anyhow!("cannot start Python: {e}"))?;

    let id = format!("remote-{}-s", chrono::Utc::now().timestamp_millis());
    let job = RemoteJob {
        id: id.clone(),
        command: format!("{} {}", request.program, request.args.join(" ")),
        state: "running".into(),
        device: Some("all laptops".into()),
        port: None,
        output: String::new(),
        window: None,
    };
    let (cancel, mut cancelled) = watch::channel(false);
    jobs().lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), (job.clone(), cancel));
    let show = |mut from: Box<dyn tokio::io::AsyncRead + Send + Unpin>| {
        let id = id.clone();
        tokio::spawn(async move {
            let mut buffer = vec![0u8; 8 * 1024];
            while let Ok(read @ 1..) = from.read(&mut buffer).await {
                update(&id, |j| append(&mut j.output, &buffer[..read]));
            }
        })
    };
    let out = child.stdout.take().map(|o| show(Box::new(o)));
    let err = child.stderr.take().map(|e| show(Box::new(e)));
    tokio::spawn(async move {
        let state = tokio::select! {
            status = child.wait() => match status {
                Ok(status) if status.success() => "completed",
                _ => "failed",
            },
            _ = cancelled.changed() => {
                let _ = child.kill().await;
                "cancelled"
            }
        };
        for reader in [out, err].into_iter().flatten() {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), reader).await;
        }
        update(&id, |j| j.state = state.into());
    });
    Ok(job)
}

/// Add output, keeping only the last of it.
fn append(output: &mut String, bytes: &[u8]) {
    output.push_str(&String::from_utf8_lossy(bytes));
    let excess = output.len().saturating_sub(64 * 1024);
    let cut = (excess..=output.len()).find(|i| output.is_char_boundary(*i)).unwrap_or(0);
    output.drain(..cut);
}

/// The address of the device named `name`.
async fn peer_host(base: &str, name: Option<String>) -> Option<String> {
    let name = name?;
    let url = format!("{}/api/v1/nodes", base.trim_end_matches('/'));
    let nodes: serde_json::Value = reqwest::get(url).await.ok()?.json().await.ok()?;
    let node = nodes
        .as_array()?
        .iter()
        .find(|n| n["display_name"] == name.as_str() || n["node_id"] == name.as_str())?;
    node["rpc_endpoint"]
        .as_str()
        .and_then(|e| e.rsplit_once(':'))
        .map(|(host, _)| host.to_string())
        .or_else(|| node["hostname"].as_str().map(str::to_string))
}

async fn forward(listener: TcpListener, host: String, port: u16) {
    while let Ok((mut inbound, _)) = listener.accept().await {
        let host = host.clone();
        tokio::spawn(async move {
            if let Ok(mut outbound) = TcpStream::connect((host.as_str(), port)).await {
                let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
            }
        });
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tool_in_the_folder_is_run_from_the_copy_sent() {
        let dir = std::env::temp_dir().join(format!("mesh-tool-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("tool.exe"), b"x").unwrap();
        assert_eq!(program_name(&dir, "tool"), "./tool.exe");
        assert_eq!(program_name(&dir, "python"), "python");
        std::fs::remove_dir_all(&dir).ok();
    }
}
