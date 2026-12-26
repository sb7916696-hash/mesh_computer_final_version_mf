//! Sending any program to another laptop without installing it there.
//!
//! The program is not copied. This laptop serves its own disk to the one job,
//! and the laptop running it fetches what the program opens.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use mesh_guest::owner::{Lease, Output, Owner};
use mesh_guest::Command;
use serde_json::Value;
use tokio::sync::{mpsc, OnceCell};

use crate::coordinator::Coordinator;

static OWNER: OnceCell<Owner> = OnceCell::const_new();

async fn owner(node_id: &str) -> Option<&'static Owner> {
    OWNER
        .get_or_try_init(|| Owner::start(node_id))
        .await
        .inspect_err(|error| tracing::warn!(%error, "cannot serve files to other devices"))
        .ok()
}

/// Some job is running elsewhere from this laptop's disk.
pub fn busy() -> bool {
    OWNER.get().is_some_and(Owner::busy)
}

/// This laptop's addresses, for the runner to try.
fn addresses() -> Vec<String> {
    let mut found: Vec<String> = sysinfo::Networks::new_with_refreshed_list()
        .iter()
        .flat_map(|(_, network)| network.ip_networks())
        .map(|network| network.addr)
        .filter(|ip| ip.is_ipv4() && !ip.is_loopback())
        // An adapter without a real address picks 169.254.x.x for itself.
        .map(|ip| ip.to_string())
        .filter(|ip| !ip.starts_with("169.254."))
        .collect();
    // Two agents on one computer, as in testing.
    found.push("127.0.0.1".into());
    found
}

/// What the rest of the room can do for this laptop right now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Room {
    /// Another device is online and takes programs.
    pub any: bool,
    /// One of them can run them from this laptop's disk.
    pub guest: bool,
    /// One of those has a graphics card this laptop cannot match.
    pub gpu: bool,
    /// One of those is not busy itself, so work may be sent to it for speed.
    pub free: bool,
    /// A laptop there has Mesh 2.12 or older, which must not be given two of
    /// this laptop's jobs at a time.
    pub old: bool,
}

/// Whether [`Room::old`] was so when the room was last looked at.
static OLD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl Room {
    /// Nobody, for as long as the one job an old version can take is running.
    fn now(self) -> Self {
        if self.old && busy() { Self::default() } else { self }
    }
}

/// Whether some other device in the room can run this laptop's programs.
pub async fn peer_ready(coordinator: &Coordinator) -> bool {
    room(coordinator).await.guest
}

/// The other devices that can run this laptop's programs now.
pub async fn helpers(coordinator: &Coordinator) -> anyhow::Result<Vec<Value>> {
    let url = format!("{}/api/v1/nodes", coordinator.base().trim_end_matches('/'));
    let reply = reqwest::Client::new().get(url).timeout(Duration::from_secs(4)).send().await?;
    let nodes: Value = reply.error_for_status()?.json().await?;
    let able = |node: &&Value| {
        others(&Value::from(vec![(*node).clone()]), &coordinator.node_id).guest
    };
    Ok(nodes
        .as_array()
        .into_iter()
        .flatten()
        .filter(able)
        .map(|n| serde_json::json!({ "id": n["node_id"], "name": n["display_name"], "cores": n["cpu_cores"] }))
        .collect())
}

pub async fn room(coordinator: &Coordinator) -> Room {
    static LAST: Mutex<Option<(Instant, Room)>> = Mutex::new(None);
    if let Some((at, ready)) = *LAST.lock().unwrap_or_else(|e| e.into_inner()) {
        if at.elapsed() < Duration::from_secs(5) {
            return ready.now();
        }
    }
    let url = format!("{}/api/v1/nodes", coordinator.base().trim_end_matches('/'));
    let reply = async {
        let reply = reqwest::Client::new().get(url).timeout(Duration::from_secs(4)).send().await?;
        reply.error_for_status()?.json::<Value>().await
    };
    let nodes = match reply.await {
        Ok(nodes) => nodes,
        Err(error) => {
            // One slow answer does not mean the room is empty.
            let last = *LAST.lock().unwrap_or_else(|e| e.into_inner());
            tracing::warn!(%error, "could not ask who is in the room");
            return last.filter(|(at, _)| at.elapsed() < Duration::from_secs(60)).map(|(_, r)| r.now()).unwrap_or_default();
        }
    };
    let ready = others(&nodes, &coordinator.node_id);
    OLD.store(ready.old, std::sync::atomic::Ordering::Relaxed);
    *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), ready));
    ready.now()
}

fn others(nodes: &Value, own: &str) -> Room {
    let mut room = Room::default();
    let mine = nodes.as_array().into_iter().flatten().find(|n| n["node_id"] == own);
    for node in nodes.as_array().into_iter().flatten() {
        if node["node_id"] == own || node["status"] != "online" {
            continue;
        }
        let offers = |what: &str| node["runtimes"].as_array().is_some_and(|r| r.iter().any(|r| r == what));
        if offers(mesh_daemon::router::RESTING) {
            continue;
        }
        room.any |= offers("native");
        room.guest |= offers("tool:guest");
        room.old |= offers("tool:guest") && !offers("tool:guest-many");
        room.free |= offers("tool:guest") && node["cpu_utilization"].as_f64().unwrap_or(100.0) < 60.0;
        room.gpu |= offers("tool:guest") && better_gpu(node, mine);
    }
    room
}

/// Whether `theirs` is an NVIDIA card that `mine` cannot match.
fn better_gpu(theirs: &Value, mine: Option<&Value>) -> bool {
    let nvidia = |n: &Value| {
        n["gpu_model"]
            .as_str()
            .is_some_and(|model| model.to_ascii_lowercase().contains("nvidia"))
    };
    let vram = |n: &Value| n["vram_total_bytes"].as_u64().unwrap_or(0);
    nvidia(theirs)
        && match mine {
            Some(mine) if nvidia(mine) => vram(theirs) > vram(mine) + vram(mine) / 4,
            _ => true,
        }
}

/// Open this laptop's files to one job.
pub async fn admit(node_id: &str, mut command: Command) -> Option<(Lease, mpsc::Receiver<Output>)> {
    // Windows fetches the certificates it trusts as they are needed, so the
    // other laptop can lack one that this one has.
    const TRUSTED: &str = "SSL_CERT_FILE";
    if !command.env.iter().any(|(k, _)| k.eq_ignore_ascii_case(TRUSTED)) {
        if let Some(file) = trusted() {
            command.env.push((TRUSTED.into(), file.to_string_lossy().into()));
        }
    }
    let name = Path::new(&command.exe).file_stem().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    if ["rustc", "cargo"].contains(&&*name) && !command.env.iter().any(|(k, _)| k.eq_ignore_ascii_case("VCINSTALLDIR")) {
        for (key, value) in compiler_settings().await {
            // The program's own PATH stays in front.
            let own = command.env.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(key));
            match own {
                Some((k, old)) if k.eq_ignore_ascii_case("PATH") => *old = format!("{old};{value}"),
                Some((_, old)) => value.clone_into(old),
                None => command.env.push((key.clone(), value.clone())),
            }
        }
    }
    if name == "cargo" {
        // Paths in the environment are translated for the other laptop; the
        // ones in its settings files are not.
        for (key, linker) in linkers(Path::new(&command.cwd)) {
            if !command.env.iter().any(|(k, _)| k.eq_ignore_ascii_case(&key)) {
                command.env.push((key, linker));
            }
        }
    }
    if let Some(folder) = python_folder() {
        match command.env.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case("PYTHONPATH")) {
            Some((_, old)) => *old = format!("{folder};{old}"),
            None => command.env.push(("PYTHONPATH".into(), folder.into())),
        }
    }
    if name == "node" && command.cwd.to_ascii_uppercase().starts_with("C:") {
        if let Some(option) = node_option() {
            match command.env.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case("NODE_OPTIONS")) {
                Some((_, old)) => *old = format!("{old} {option}"),
                None => command.env.push(("NODE_OPTIONS".into(), option)),
            }
        }
    }
    Some(owner(node_id).await?.admit(command, &addresses()))
}

/// Linkers named by full path in the Cargo settings that apply to `folder`, as
/// the variables that mean the same. The nearest settings win, as in Cargo.
fn linkers(folder: &Path) -> Vec<(String, String)> {
    let home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("USERPROFILE")?).join(".cargo")));
    let mut found: Vec<(String, String)> = Vec::new();
    for place in folder.ancestors().map(|p| p.join(".cargo")).chain(home) {
        let text = ["config.toml", "config"].iter().find_map(|n| std::fs::read_to_string(place.join(n)).ok());
        let Some(settings) = text.and_then(|t| t.parse::<toml::Table>().ok()) else { continue };
        for (target, value) in settings.get("target").and_then(|t| t.as_table()).into_iter().flatten() {
            let Some(linker) = value.get("linker").and_then(|l| l.as_str()).filter(|l| Path::new(l).is_absolute()) else {
                continue;
            };
            let key = format!("CARGO_TARGET_{}_LINKER", target.to_ascii_uppercase().replace(['-', '.'], "_"));
            if !found.iter().any(|(k, _)| *k == key) {
                found.push((key, linker.replace('/', "\\")));
            }
        }
    }
    found
}

/// The folder with `inside/sitecustomize.py`, which any Python loads by itself.
fn python_folder() -> Option<&'static str> {
    static FOLDER: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    FOLDER
        .get_or_init(|| {
            let folder = std::env::temp_dir().join("mesh-python");
            std::fs::create_dir_all(&folder).ok()?;
            std::fs::write(folder.join("sitecustomize.py"), include_str!("inside/sitecustomize.py")).ok()?;
            Some(folder.to_string_lossy().into())
        })
        .as_deref()
}

/// What Node is started with to load `inside/node.js`.
fn node_option() -> Option<String> {
    static FILE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    FILE.get_or_init(|| {
        let file = std::env::temp_dir().join("mesh-node.js");
        std::fs::write(&file, include_str!("inside/node.js")).ok()?;
        // On the drive the program starts on, whatever its letter is there; this
        // laptop's C: is its folder C.
        let path = file.to_string_lossy().replace('\\', "/");
        Some(format!("--require=\"/C{}\"", path.strip_prefix("C:")?))
    })
    .clone()
}

/// What Microsoft's compiler prompt sets. Rust looks for the linker in this
/// laptop's own settings otherwise, which the other laptop does not have.
async fn compiler_settings() -> &'static [(String, String)] {
    static SETTINGS: OnceCell<Vec<(String, String)>> = OnceCell::const_new();
    SETTINGS
        .get_or_init(|| async {
            let ask = async {
                let tools = PathBuf::from(std::env::var_os("ProgramFiles(x86)")?).join("Microsoft Visual Studio").join("Installer").join("vswhere.exe");
                let found = tokio::process::Command::new(tools)
                    .args(["-latest", "-products", "*", "-property", "installationPath"])
                    .creation_flags(0x0800_0000)
                    .output()
                    .await
                    .ok()?;
                let script = PathBuf::from(String::from_utf8(found.stdout).ok()?.trim()).join(r"VC\Auxiliary\Build\vcvars64.bat");
                let mut shell = tokio::process::Command::new("cmd.exe");
                shell.raw_arg(format!("/d /s /c \"\"{}\" >nul && set\"", script.display())).creation_flags(0x0800_0000);
                let said = String::from_utf8_lossy(&shell.output().await.ok()?.stdout).into_owned();
                let before: std::collections::HashMap<String, String> = std::env::vars().map(|(k, v)| (k.to_ascii_uppercase(), v)).collect();
                Some(
                    said.lines()
                        .filter_map(|line| line.split_once('='))
                        .filter(|(k, v)| !k.is_empty() && before.get(&k.to_ascii_uppercase()).is_none_or(|old| old != v))
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                        .collect(),
                )
            };
            tokio::time::timeout(Duration::from_secs(20), ask).await.ok().flatten().unwrap_or_default()
        })
        .await
}

/// A file with the certificates this laptop trusts, written once.
fn trusted() -> Option<&'static Path> {
    use windows::Win32::Security::Cryptography::{CertCloseStore, CertEnumCertificatesInStore, CertOpenSystemStoreW};
    static FILE: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    FILE.get_or_init(|| {
        use base64::Engine as _;
        let mut text = String::new();
        // SAFETY: each certificate stays valid until the next one is asked for,
        // which also releases it; the store is closed once.
        unsafe {
            let store = CertOpenSystemStoreW(None, windows::core::w!("ROOT")).ok()?;
            let mut at = CertEnumCertificatesInStore(store, None);
            while !at.is_null() {
                let bytes = std::slice::from_raw_parts((*at).pbCertEncoded, (*at).cbCertEncoded as usize);
                let body = base64::engine::general_purpose::STANDARD.encode(bytes);
                text.push_str("-----BEGIN CERTIFICATE-----\n");
                for line in body.as_bytes().chunks(64) {
                    text.push_str(&String::from_utf8_lossy(line));
                    text.push('\n');
                }
                text.push_str("-----END CERTIFICATE-----\n");
                at = CertEnumCertificatesInStore(store, Some(at));
            }
            let _ = CertCloseStore(store, 0);
        }
        let file = std::env::temp_dir().join("mesh-trusted.crt");
        std::fs::write(&file, text).ok()?;
        Some(file)
    })
    .as_deref()
}

/// Open the window of a program running on another laptop. Edge is on every
/// Windows; `--app` shows the page alone, like a program of its own.
pub fn open_window(url: &str) {
    let roots = ["ProgramFiles(x86)", "ProgramFiles"];
    let edge = roots
        .iter()
        .filter_map(|r| Some(PathBuf::from(std::env::var_os(r)?).join(r"Microsoft\Edge\Application\msedge.exe")))
        .find(|p| p.is_file());
    let started = match edge {
        Some(edge) => std::process::Command::new(edge).args([&format!("--app={url}"), "--start-maximized"]).spawn(),
        None => std::process::Command::new("explorer").arg(url).spawn(),
    };
    if let Err(error) = started {
        tracing::warn!(%error, url, "could not open the program's window");
    }
}

/// The full path of `program`, found the way a terminal would find it.
pub fn find_program(program: &str, folder: &Path) -> Option<PathBuf> {
    let endings = ["", ".exe", ".cmd", ".bat", ".com"];
    let tried = |dir: &Path| {
        endings.iter().map(|end| dir.join(format!("{program}{end}"))).find(|p| {
            // A name without an ending is only a program if it says so itself.
            p.is_file() && p.extension().is_some()
        })
    };
    tried(folder).or_else(|| {
        std::env::split_paths(&std::env::var_os("PATH")?)
            // Store shortcuts open the shop instead of running anything.
            .filter(|dir| !dir.to_string_lossy().to_lowercase().ends_with(r"microsoft\windowsapps"))
            .find_map(|dir| tried(&dir))
    })
}

/// Tools that act on something outside their files: a remote service, an
/// installer database, another machine. Running one elsewhere is not the same
/// work, and stopping one half way can leave a mess.
const STAYS: &[&str] = &[
    "git", "ssh", "scp", "sftp", "docker", "podman", "kubectl", "helm", "terraform", "winget", "choco",
    "scoop", "msiexec", "npm", "pnpm", "yarn", "pip", "conda", "psql", "mysql", "mongosh", "redis-cli",
    "sqlcmd", "aws", "az", "gcloud", "gh", "vercel", "rclone", "robocopy", "xcopy", "curl", "wget", "adb",
    "nmap", "ping", "tracert", "ollama", "llama-server", "ggml-rpc-server", "cloudflared", "ngrok",
];

/// Whether this program acts on this laptop itself, and so is never moved.
pub fn stays(exe: &Path) -> bool {
    let name = exe.file_stem().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    // Cargo gives a finished program its name by a hard link, which 2.12 and
    // older do not send back.
    let half_sent = name == "cargo" && OLD.load(std::sync::atomic::Ordering::Relaxed);
    half_sent || STAYS.contains(&name.as_str()) || mesh_exec_system(exe)
}

/// Whether an unlisted program may be moved because earlier runs showed it is
/// heavy, finishes by itself and has no window.
pub fn learned_candidate(exe: &Path, args: &[String], runs: u32, avg_duration_s: f64) -> bool {
    let name = exe.file_stem().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    runs > 0
        && avg_duration_s >= 5.0
        && !args.is_empty()
        && !stays(exe)
        && !crate::auto_offload::talks_to_a_partner(args)
        // Interpreters run anything; their own rules decide by the script.
        && !["python", "pythonw", "node", "java", "ruby", "deno", "bun", "go"].contains(&name.as_str())
        && crate::app_rules::is_console_program(exe)
}

fn mesh_exec_system(exe: &Path) -> bool {
    exe.to_string_lossy().to_lowercase().starts_with(r"c:\windows\")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargo_settings_name_the_linker() {
        let work = std::env::temp_dir().join(format!("mesh-cargo-{}", std::process::id()));
        std::fs::create_dir_all(work.join("app/.cargo")).unwrap();
        std::fs::create_dir_all(work.join(".cargo")).unwrap();
        std::fs::write(work.join(".cargo/config.toml"), "[target.x86_64-pc-windows-msvc]\nlinker = \"C:/far/link.exe\"\n[target.other]\nlinker = \"lld\"\n").unwrap();
        let find = || linkers(&work.join("app")).into_iter().find(|(k, _)| k == "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER").unwrap().1;
        assert_eq!(find(), r"C:\far\link.exe");
        std::fs::write(work.join("app/.cargo/config.toml"), "[target.x86_64-pc-windows-msvc]\nlinker = \"C:/near/link.exe\"\n").unwrap();
        assert_eq!(find(), r"C:\near\link.exe");
        assert!(!linkers(&work).iter().any(|(k, _)| k.contains("OTHER")));
        std::fs::remove_dir_all(&work).ok();
    }

    #[test]
    fn this_laptop_alone_is_not_a_room() {
        let node = |id: &str, status: &str, runtimes: &[&str]| {
            serde_json::json!({ "node_id": id, "status": status, "runtimes": runtimes })
        };
        let me = node("me", "online", &["native", "tool:guest", "tool:guest-many"]);
        let see = |list: &[Value]| others(&Value::from(list.to_vec()), "me");
        assert_eq!(see(&[me.clone()]), Room::default());
        assert_eq!(see(&[me.clone(), node("b", "offline", &["native", "tool:guest", "tool:guest-many"])]), Room::default());
        assert_eq!(see(&[me.clone(), node("b", "online", &["native", "resting"])]), Room::default());
        assert_eq!(see(&[me.clone(), node("b", "online", &["native"])]), Room { any: true, ..Room::default() });
        assert_eq!(see(&[me.clone(), node("b", "online", &["native", "tool:guest", "tool:guest-many"])]), Room { any: true, guest: true, ..Room::default() });
        let mut card = node("b", "online", &["native", "tool:guest", "tool:guest-many"]);
        card["gpu_model"] = "NVIDIA GeForce RTX 4050".into();
        card["cpu_utilization"] = 12.0.into();
        let room = see(&[me, card]);
        assert!(room.gpu && room.free);
    }

    #[test]
    fn programs_are_found_like_in_a_terminal() {
        let found = find_program("cargo", Path::new(r"C:\")).expect("cargo is on PATH in tests");
        assert!(found.is_absolute() && found.extension().is_some());
        assert_eq!(find_program("no-such-program-here", Path::new(r"C:\")), None);
    }

    #[test]
    fn a_learned_program_moves_but_tools_with_outside_effects_stay() {
        let cargo = find_program("cargo", Path::new(r"C:\")).unwrap();
        let args = vec!["build".to_string()];
        assert!(learned_candidate(&cargo, &args, 2, 60.0));
        assert!(!learned_candidate(&cargo, &args, 0, 60.0), "never seen finishing");
        assert!(!learned_candidate(&cargo, &args, 2, 1.0), "too short");
        assert!(!learned_candidate(&cargo.with_file_name("git.exe"), &args, 2, 60.0));
        assert!(!learned_candidate(Path::new(r"C:\Windows\System32\where.exe"), &args, 2, 60.0));
    }
}
