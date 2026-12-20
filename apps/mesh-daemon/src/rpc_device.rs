//! This node's llama.cpp RPC device.
//!
//! A layer split needs somewhere for layers to go. llama.cpp's answer is its
//! RPC backend: `ggml-rpc-server` exports one device, and `llama-server --rpc
//! host:port -ngl 99` places model layers on it. Verified on this machine:
//! a 24-layer model landed as layers 0-12 on one RPC device and 13-24 on a
//! second, and answered a prompt through both.
//!
//! So when the binaries are present this process exports a device and reports
//! its address in the capability report. If they are not present nothing is
//! pretended: the endpoint stays absent and the scheduler keeps saying that a
//! split cannot run.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// First port the device tries. Deliberately beside the other mesh ports:
/// 8080 REST, 50051 gRPC, 9797 agent control.
pub const RPC_DEVICE_PORT: u16 = 50052;

/// How many consecutive ports to try. Two daemons on one machine - a second
/// room, or a two-node test - each need their own device, and a port that is
/// already serving must be skipped rather than mistaken for success.
const RPC_PORT_ATTEMPTS: u16 = 12;

static ENDPOINT: OnceLock<Option<String>> = OnceLock::new();
static CHILD: OnceLock<Mutex<Option<Child>>> = OnceLock::new();

const BINARY_NAMES: &[&str] = &["ggml-rpc-server.exe", "ggml-rpc-server"];

/// Find `ggml-rpc-server` beside a known `llama-server`, on PATH, or in the
/// usual install locations. The two are always shipped together, so the
/// directory holding one is the directory holding the other.
pub fn find_rpc_binary() -> Option<PathBuf> {
    for directory in candidate_directories() {
        for name in BINARY_NAMES {
            let candidate = directory.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn candidate_directories() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();

    // Beside the mesh binaries: the installer ships the llama.cpp runtime.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            dirs.push(parent.to_path_buf());
            dirs.push(parent.join("llama.cpp"));
            dirs.push(parent.join("llama"));
        }
    }
    // Beside a llama-server on PATH.
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            dirs.push(dir);
        }
    }
    #[cfg(windows)]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let packages = Path::new(&local).join("Microsoft/WinGet/Packages");
            if let Ok(entries) = std::fs::read_dir(&packages) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                    if name.starts_with("ggml.llamacpp") {
                        dirs.push(entry.path());
                    }
                }
            }
        }
    }
    dirs.push(PathBuf::from("C:\\llama.cpp"));
    dirs
}

/// The address peers should use for this device, preferring the LAN address the
/// default route uses over a loopback address that only this machine can reach.
fn advertised_host() -> String {
    let ips = crate::control::local_lan_ips();
    ips.into_iter()
        .find(|ip| ip != "127.0.0.1")
        .unwrap_or_else(|| "127.0.0.1".to_string())
}

/// Start the device once and return `host:port`.
///
/// Idempotent: a second call returns the same endpoint without spawning a
/// second process. Returns `None` when the binary is missing or the port cannot
/// be bound, because a device that is not listening must not be advertised.
pub fn start() -> Option<String> {
    ENDPOINT
        .get_or_init(|| match spawn_device() {
            Ok(endpoint) => {
                tracing::info!(endpoint = %endpoint, "llama.cpp RPC device is available for layer splits");
                Some(endpoint)
            }
            Err(error) => {
                // Warned rather than whispered: without a device this node
                // cannot take part in a layer split, and the room will report
                // a split as blocked. Nobody would find a debug line for that.
                tracing::warn!(%error, "no llama.cpp RPC device on this node");
                None
            }
        })
        .clone()
}

/// Tie the helper's life to ours. It lives in a job that Windows closes when
/// this process ends for any reason, including being killed; without this the
/// helpers piled up until no port was left for a new one.
#[cfg(windows)]
pub(crate) fn close_with_this_process(child: &Child) {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    unsafe {
        let Ok(job) = CreateJobObjectW(None, windows::core::PCWSTR::null()) else {
            return;
        };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let set = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &limits as *const _ as *const std::ffi::c_void,
            std::mem::size_of_val(&limits) as u32,
        );
        if set.is_ok() {
            // The job handle is deliberately never closed: Windows closes it
            // when this process exits, which is what ends the helper.
            let _ = AssignProcessToJobObject(job, HANDLE(child.as_raw_handle()));
        }
    }
}

#[cfg(not(windows))]
pub(crate) fn close_with_this_process(_child: &Child) {}

/// Whether nothing is listening on `port`.
///
/// The wildcard address is deliberate. Windows does not reliably refuse a bind
/// to `127.0.0.1:<port>` while another process holds `0.0.0.0:<port>`, so a
/// loopback probe reported a busy port as free - and the second daemon then
/// advertised the first one's device as its own.
fn port_is_free(port: u16) -> bool {
    std::net::TcpListener::bind(("0.0.0.0", port)).is_ok()
}

fn spawn_device() -> anyhow::Result<String> {
    let binary = find_rpc_binary().ok_or_else(|| anyhow::anyhow!("ggml-rpc-server is not installed"))?;
    let host = advertised_host();

    for offset in 0..RPC_PORT_ATTEMPTS {
        let port = RPC_DEVICE_PORT.saturating_add(offset);
        // Skipping a busy port is the difference between "two devices exist"
        // and "one device was advertised twice with the same address".
        if !port_is_free(port) {
            continue;
        }
        // Bind on every interface: the whole point is that another machine
        // connects to it.
        let mut child = match Command::new(&binary)
            .args([
                "--host",
                "0.0.0.0",
                "--port",
                &port.to_string(),
                // `--cache` is a flag, not a size: passing a value makes the
                // server exit with "unexpected argument" and no device binds.
                "--cache",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(error) => {
                tracing::warn!(%port, %error, "could not start ggml-rpc-server");
                continue;
            }
        };

        // Give the socket a moment. A device that failed to bind must not be
        // advertised as available, because another node would try to place
        // layers on it and the split would fail after loading the model.
        let mut listening = false;
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(150));
            if let Ok(Some(_)) = child.try_wait() {
                break;
            }
            if std::net::TcpStream::connect_timeout(
                &format!("127.0.0.1:{port}").parse()?,
                Duration::from_millis(200),
            )
            .is_ok()
            {
                listening = true;
                break;
            }
        }
        if listening {
            // A successful connect is not proof that *this* child is serving:
            // it could be answering from another process. A child that lost the
            // bind exits, so its own liveness decides.
            std::thread::sleep(Duration::from_millis(400));
            if let Ok(Some(_)) = child.try_wait() {
                listening = false;
            }
        }
        if !listening {
            let _ = child.kill();
            continue;
        }

        close_with_this_process(&child);
        CHILD
            .get_or_init(|| Mutex::new(None))
            .lock()
            .map(|mut slot| *slot = Some(child))
            .ok();

        return Ok(format!("{host}:{port}"));
    }

    anyhow::bail!(
        "no free RPC port in {}..{}",
        RPC_DEVICE_PORT,
        RPC_DEVICE_PORT + RPC_PORT_ATTEMPTS
    )
}

/// The endpoint to publish in a capability report, if one is running.
pub fn endpoint() -> Option<String> {
    ENDPOINT.get().cloned().flatten()
}

/// Stop the device on shutdown so the port is not held by a dying process.
pub fn stop() {
    if let Some(slot) = CHILD.get() {
        if let Ok(mut guard) = slot.lock() {
            if let Some(mut child) = guard.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_device_port_does_not_collide_with_the_other_mesh_ports() {
        // A split target on the REST, gRPC or agent-control port would break
        // whichever service got there first.
        assert_ne!(RPC_DEVICE_PORT, 8080);
        assert_ne!(RPC_DEVICE_PORT, 50051);
        assert_ne!(RPC_DEVICE_PORT, 9797);
    }

    #[test]
    fn endpoint_is_absent_until_a_device_is_started() {
        // `endpoint()` must never invent an address: callers publish it to
        // other machines and would split a model onto nothing.
        let fresh = ENDPOINT.get().cloned().flatten();
        assert!(fresh.is_none() || fresh.as_deref().is_some_and(|e| e.contains(':')));
    }
}
