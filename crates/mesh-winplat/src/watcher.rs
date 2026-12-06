//! Real-time ETW `MeshProcWatch` process watcher using `ferrisetw` (§6.4).
//!
//! Safely fails open if the current process lacks elevation to start a kernel ETW session.

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::Sender;
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use ferrisetw::parser::Parser;
use ferrisetw::provider::kernel_providers::PROCESS_PROVIDER;
use ferrisetw::provider::Provider;
use ferrisetw::schema_locator::SchemaLocator;
use ferrisetw::trace::{KernelTrace, TraceTrait};
use ferrisetw::EventRecord;
use thiserror::Error;
use tracing::{debug, info, warn};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::JobObjects::IsProcessInJob;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

#[derive(Debug, Error)]
pub enum WatcherError {
    #[error("ETW trace error: {0}")]
    Etw(String),
}

/// Metadata tracked for an observed Windows process.
#[derive(Debug, Clone)]
pub struct WatchedProcess {
    pub pid: u32,
    pub ppid: u32,
    pub image_path: String,
    pub command_line: String,
    pub session_id: u32,
    pub in_job: bool,
    pub start_time_unix_ms: u64,
}

/// Events emitted by `MeshProcWatch`.
#[derive(Debug, Clone)]
pub enum ProcWatchEvent {
    Started(WatchedProcess),
    Stopped { pid: u32, exit_code: Option<u32> },
}

/// Thread-safe live process tree maintained by the watcher.
#[derive(Debug, Default, Clone)]
pub struct ProcessTree {
    inner: Arc<RwLock<HashMap<u32, WatchedProcess>>>,
}

impl ProcessTree {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn upsert_start(&self, proc_info: WatchedProcess) {
        if let Ok(mut guard) = self.inner.write() {
            guard.insert(proc_info.pid, proc_info);
        }
    }

    pub fn mark_stop(&self, pid: u32) -> Option<WatchedProcess> {
        self.inner.write().ok().and_then(|mut g| g.remove(&pid))
    }

    pub fn get(&self, pid: u32) -> Option<WatchedProcess> {
        self.inner.read().ok().and_then(|g| g.get(&pid).cloned())
    }

    pub fn len(&self) -> usize {
        self.inner.read().map(|g| g.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn children_of(&self, ppid: u32) -> Vec<WatchedProcess> {
        let Ok(guard) = self.inner.read() else {
            return Vec::new();
        };
        guard
            .values()
            .filter(|p| p.ppid == ppid)
            .cloned()
            .collect()
    }

    /// Returns all descendant PIDs of `root_pid` (breadth-first), excluding `root_pid`.
    pub fn descendants_of(&self, root_pid: u32) -> Vec<u32> {
        let Ok(guard) = self.inner.read() else {
            return Vec::new();
        };
        let mut by_parent: HashMap<u32, Vec<u32>> = HashMap::new();
        for p in guard.values() {
            by_parent.entry(p.ppid).or_default().push(p.pid);
        }

        let mut out = Vec::new();
        let mut queue = VecDeque::new();
        queue.push_back(root_pid);
        while let Some(cur) = queue.pop_front() {
            if let Some(children) = by_parent.get(&cur) {
                for &c in children {
                    if !out.contains(&c) && c != root_pid {
                        out.push(c);
                        queue.push_back(c);
                    }
                }
            }
        }
        out
    }
}

/// Active mode of the process watcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatcherMode {
    EtwRealtime,
    DegradedUnelevated,
}

/// Handle to a running (or gracefully degraded) `MeshProcWatch` ETW session.
pub struct MeshProcWatch {
    mode: WatcherMode,
    session_name: String,
    tree: ProcessTree,
    trace: Option<KernelTrace>,
}

impl Drop for MeshProcWatch {
    fn drop(&mut self) {
        if let Some(trace) = self.trace.take() {
            if let Err(err) = trace.stop() {
                debug!(session = %self.session_name, ?err, "failed to stop ETW session cleanly");
            }
        }
    }
}

impl MeshProcWatch {
    /// Starts the real-time ETW kernel process trace session `session_name` (e.g. `"MeshProcWatch"`).
    /// Returns `Err` if the caller lacks ETW kernel trace privileges.
    pub fn start(
        session_name: &str,
        event_tx: Option<Sender<ProcWatchEvent>>,
    ) -> Result<Self, WatcherError> {
        let tree = ProcessTree::new();
        let tree_cb = tree.clone();
        let tx_cb = event_tx;

        let provider = Provider::kernel(&PROCESS_PROVIDER)
            .add_callback(move |record: &EventRecord, locator: &SchemaLocator| {
                handle_kernel_process_event(record, locator, &tree_cb, tx_cb.as_ref());
            })
            .build();

        let (trace, _handle) = KernelTrace::new()
            .named(session_name.to_string())
            .enable(provider)
            .start()
            .map_err(|e| WatcherError::Etw(format!("{e:?}")))?;

        info!(session = session_name, "ETW MeshProcWatch started");
        Ok(Self {
            mode: WatcherMode::EtwRealtime,
            session_name: session_name.to_string(),
            tree,
            trace: Some(trace),
        })
    }

    /// Starts ETW `MeshProcWatch` or safely fails open to [`WatcherMode::DegradedUnelevated`]
    /// if the process lacks elevation (`ERROR_ACCESS_DENIED`).
    pub fn start_or_degrade(
        session_name: &str,
        event_tx: Option<Sender<ProcWatchEvent>>,
    ) -> Self {
        match Self::start(session_name, event_tx) {
            Ok(w) => w,
            Err(err) => {
                warn!(
                    session = session_name,
                    error = %err,
                    "ETW kernel process session unavailable (unelevated); failing open in degraded mode"
                );
                Self {
                    mode: WatcherMode::DegradedUnelevated,
                    session_name: session_name.to_string(),
                    tree: ProcessTree::new(),
                    trace: None,
                }
            }
        }
    }

    pub fn mode(&self) -> WatcherMode {
        self.mode
    }

    pub fn tree(&self) -> &ProcessTree {
        &self.tree
    }

    pub fn events_handled(&self) -> usize {
        self.trace.as_ref().map(|t| t.events_handled()).unwrap_or(0)
    }

    pub fn stop(mut self) -> Result<(), WatcherError> {
        if let Some(trace) = self.trace.take() {
            trace
                .stop()
                .map_err(|e| WatcherError::Etw(format!("{e:?}")))?;
        }
        Ok(())
    }
}

fn handle_kernel_process_event(
    record: &EventRecord,
    locator: &SchemaLocator,
    tree: &ProcessTree,
    tx: Option<&Sender<ProcWatchEvent>>,
) {
    // Kernel process provider opcodes: 1 = Start, 2 = End, 3 = DCStart, 4 = DCEnd.
    let opcode = record.opcode();
    if opcode != 1 && opcode != 2 && opcode != 3 && opcode != 4 {
        return;
    }

    let Ok(schema) = locator.event_schema(record) else {
        return;
    };
    let parser = Parser::create(record, &schema);
    let pid: u32 = parser.try_parse("ProcessId").unwrap_or(0);
    if pid == 0 {
        return;
    }

    if opcode == 1 || opcode == 3 {
        let ppid: u32 = parser.try_parse("ParentId").unwrap_or(0);
        let session_id: u32 = parser.try_parse("SessionId").unwrap_or(0);
        let image_path: String = parser.try_parse("ImageFileName").unwrap_or_default();
        let command_line: String = parser.try_parse("CommandLine").unwrap_or_default();
        let in_job = query_is_process_in_job(pid);
        let start_time_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);

        let info = WatchedProcess {
            pid,
            ppid,
            image_path,
            command_line,
            session_id,
            in_job,
            start_time_unix_ms,
        };
        tree.upsert_start(info.clone());
        if let Some(sender) = tx {
            let _ = sender.send(ProcWatchEvent::Started(info));
        }
    } else {
        let exit_code: Option<u32> = parser.try_parse("ExitStatus").ok();
        tree.mark_stop(pid);
        if let Some(sender) = tx {
            let _ = sender.send(ProcWatchEvent::Stopped { pid, exit_code });
        }
    }
}

/// Checks via Win32 `IsProcessInJob` whether `pid` is currently inside any Job Object.
pub fn query_is_process_in_job(pid: u32) -> bool {
    // SAFETY: `OpenProcess` with `PROCESS_QUERY_LIMITED_INFORMATION` is read-only.
    let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return false;
    };
    let mut in_job = windows::Win32::Foundation::BOOL(0);
    // SAFETY: `handle` is valid and `in_job` is valid stack storage.
    let res = unsafe { IsProcessInJob(handle, None, &mut in_job) };
    // SAFETY: `handle` is owned and closed immediately.
    unsafe {
        let _ = CloseHandle(handle);
    }
    res.is_ok() && in_job.as_bool()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_tree_tracks_hierarchy_and_stops() {
        let tree = ProcessTree::new();
        tree.upsert_start(WatchedProcess {
            pid: 100,
            ppid: 10,
            image_path: "cargo.exe".to_string(),
            command_line: "cargo build".to_string(),
            session_id: 1,
            in_job: false,
            start_time_unix_ms: 1,
        });
        tree.upsert_start(WatchedProcess {
            pid: 101,
            ppid: 100,
            image_path: "rustc.exe".to_string(),
            command_line: "rustc ...".to_string(),
            session_id: 1,
            in_job: true,
            start_time_unix_ms: 2,
        });
        tree.upsert_start(WatchedProcess {
            pid: 102,
            ppid: 101,
            image_path: "link.exe".to_string(),
            command_line: "link ...".to_string(),
            session_id: 1,
            in_job: true,
            start_time_unix_ms: 3,
        });

        assert_eq!(tree.len(), 3);
        assert_eq!(tree.children_of(100).len(), 1);
        let desc = tree.descendants_of(100);
        assert!(desc.contains(&101));
        assert!(desc.contains(&102));

        assert!(tree.mark_stop(102).is_some());
        assert_eq!(tree.len(), 2);
        assert!(!tree.descendants_of(100).contains(&102));
    }

    #[test]
    fn start_or_degrade_never_panics_when_unelevated() {
        let unique = format!("MeshProcWatchTest_{}", std::process::id());
        let watch = MeshProcWatch::start_or_degrade(&unique, None);
        assert!(matches!(
            watch.mode(),
            WatcherMode::EtwRealtime | WatcherMode::DegradedUnelevated
        ));
        watch.stop().expect("clean stop");
    }

    #[test]
    fn query_self_in_job_does_not_panic() {
        let _ = query_is_process_in_job(std::process::id());
    }
}
