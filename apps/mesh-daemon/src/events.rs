//! Network-wide event feed.
//!
//! Every offload produces exactly one event per transition. The feed is derived
//! from the real task and node registries: a background tracker diffs them, so
//! an event cannot be emitted for something that did not happen, and repeated
//! polls of the same state cannot duplicate it.
//!
//! Browser workers and the desktop UI poll `GET /api/v1/events?since=<seq>`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::state::AppState;

const CAPACITY: usize = 500;
const TRACK_INTERVAL_MS: u64 = 700;

/// One user-visible notification.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventRecord {
    pub seq: u64,
    pub ts_ms: i64,
    pub kind: String,
    pub title: String,
    pub detail: String,
    pub task_id: Option<String>,
    pub task_name: Option<String>,
    pub node_id: Option<String>,
    pub node_name: Option<String>,
    pub progress: Option<f32>,
}

pub struct EventBus {
    next: AtomicU64,
    ring: Mutex<VecDeque<EventRecord>>,
}

impl EventBus {
    fn new() -> Self {
        Self {
            next: AtomicU64::new(1),
            ring: Mutex::new(VecDeque::with_capacity(CAPACITY)),
        }
    }

    pub fn emit(&self, event: impl Into<EventRecord>) {
        let mut record = event.into();
        record.seq = self.next.fetch_add(1, Ordering::SeqCst);
        if record.ts_ms == 0 {
            record.ts_ms = now_ms();
        }
        let mut ring = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        if ring.len() == CAPACITY {
            ring.pop_front();
        }
        ring.push_back(record);
    }

    /// Records with `seq > since`, oldest first. `since == 0` returns the
    /// current tail (at most 50) so a fresh page does not replay history.
    pub fn since(&self, since: u64) -> Vec<EventRecord> {
        let ring = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        if since == 0 {
            let skip = ring.len().saturating_sub(50);
            return ring.iter().skip(skip).cloned().collect();
        }
        ring.iter().filter(|e| e.seq > since).cloned().collect()
    }

    pub fn latest(&self) -> u64 {
        self.next.load(Ordering::SeqCst).saturating_sub(1)
    }
}

pub fn bus() -> &'static Arc<EventBus> {
    static BUS: OnceLock<Arc<EventBus>> = OnceLock::new();
    BUS.get_or_init(|| Arc::new(EventBus::new()))
}

/// Convenience constructor for an event without a task context.
pub fn notice(kind: &str, title: &str, detail: &str) {
    bus().emit(EventRecord {
        seq: 0,
        ts_ms: 0,
        kind: kind.to_string(),
        title: title.to_string(),
        detail: detail.to_string(),
        task_id: None,
        task_name: None,
        node_id: None,
        node_name: None,
        progress: None,
    });
}

fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Clone, PartialEq)]
struct TaskFingerprint {
    state: String,
    node_name: Option<String>,
    progress_bucket: i32,
    error: Option<String>,
}

fn bucket(progress: f32) -> i32 {
    ((progress.clamp(0.0, 1.0) * 20.0).round() as i32) * 5
}

/// Diff the registries forever and emit transitions as events.
pub fn spawn_tracker(state: Arc<AppState>, mut shutdown: watch::Receiver<bool>) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_millis(
            TRACK_INTERVAL_MS,
        ));
        let mut tasks: HashMap<String, TaskFingerprint> = HashMap::new();
        let mut nodes: HashSet<String> = HashSet::new();
        let mut baseline = true;

        loop {
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
                _ = interval.tick() => {
                    let snapshot = state.list_tasks();
                    let node_list = state.list_nodes();

                    // Nodes first so task events can name the executor.
                    for node in &node_list {
                        if !nodes.contains(&node.node_id) {
                            if !baseline {
                                notice(
                                    "node.joined",
                                    &format!("{} joined the network", node.display_name),
                                    &format!(
                                        "{} - {} cores, {} runtimes",
                                        node.os_name,
                                        node.cpu_cores,
                                        if node.runtimes.is_empty() {
                                            "unknown".to_string()
                                        } else {
                                            node.runtimes.join("/")
                                        }
                                    ),
                                );
                            }
                            nodes.insert(node.node_id.clone());
                        }
                    }
                    let live: HashSet<String> =
                        node_list.iter().map(|n| n.node_id.clone()).collect();
                    let gone: Vec<String> = nodes
                        .iter()
                        .filter(|id| !live.contains(*id))
                        .cloned()
                        .collect();
                    for id in &gone {
                        nodes.remove(id);
                    }

                    for task in &snapshot {
                        let fp = TaskFingerprint {
                            state: task.state.clone(),
                            node_name: task.assigned_node_name.clone(),
                            progress_bucket: bucket(task.progress),
                            error: task.error.clone(),
                        };
                        match tasks.get(&task.task_id) {
                            None => {
                                if !baseline {
                                    let (kind, title, detail) = match task.state.as_str() {
                                        "COMPLETED" => (
                                            "task.completed",
                                            format!("{} finished", task.name),
                                            "result already returned".to_string(),
                                        ),
                                        "FAILED" => (
                                            "task.failed",
                                            format!("{} failed", task.name),
                                            task.error.clone().unwrap_or_else(|| "no error reported".into()),
                                        ),
                                        "RUNNING" | "ASSIGNED" => (
                                            "task.assigned",
                                            format!("{} sent to {}", task.name, name_of(task)),
                                            format!("workload {} running remotely", task.workload_type),
                                        ),
                                        _ => (
                                            "task.queued",
                                            format!("{} queued", task.name),
                                            task.plan_reason.clone().unwrap_or_else(|| "looking for a device".into()),
                                        ),
                                    };
                                    emit_task(kind, &title, &detail, task, None);
                                }
                            }
                            Some(prev) => {
                                if prev.state != fp.state {
                                    let (kind, title, detail) = match fp.state.as_str() {
                                        "ASSIGNED" => (
                                            "task.assigned",
                                            format!("{} offloaded to {}", task.name, name_of(task)),
                                            task.plan_reason.clone().unwrap_or_else(|| "device selected".into()),
                                        ),
                                        "RUNNING" => (
                                            "task.running",
                                            format!("{} started on {}", task.name, name_of(task)),
                                            format!("workload {} is executing", task.workload_type),
                                        ),
                                        "COMPLETED" => (
                                            "task.completed",
                                            format!("{} completed on {}", task.name, name_of(task)),
                                            format_duration(task.result.as_ref()),
                                        ),
                                        "FAILED" => (
                                            "task.failed",
                                            format!("{} failed on {}", task.name, name_of(task)),
                                            fp.error.clone().unwrap_or_else(|| "no error reported".into()),
                                        ),
                                        "CANCELLED" => (
                                            "task.failed",
                                            format!("{} cancelled", task.name),
                                            "cancelled by the administrator".into(),
                                        ),
                                        _ => ("task.queued", format!("{} queued", task.name), fp.state.clone()),
                                    };
                                    emit_task(kind, &title, &detail, task, Some(task.progress));
                                } else if prev.progress_bucket != fp.progress_bucket
                                    && fp.state == "RUNNING"
                                {
                                    emit_task(
                                        "task.progress",
                                        &format!("{} on {}", task.name, name_of(task)),
                                        &format!("{}% complete", fp.progress_bucket),
                                        task,
                                        Some(task.progress),
                                    );
                                }
                            }
                        }
                        tasks.insert(task.task_id.clone(), fp);
                    }

                    // Forget terminal tasks so a purge does not resurrect them.
                    let ids: HashSet<String> =
                        snapshot.iter().map(|t| t.task_id.clone()).collect();
                    tasks.retain(|id, _| ids.contains(id));
                    baseline = false;
                }
            }
        }
    });
}

fn name_of(task: &crate::state::TaskView) -> String {
    task.assigned_node_name
        .clone()
        .or_else(|| task.assigned_node_id.clone())
        .unwrap_or_else(|| "the network".to_string())
}

fn format_duration(result: Option<&serde_json::Value>) -> String {
    let Some(result) = result else {
        return "output returned to the originating device".into();
    };
    let ms = result
        .get("duration_ms")
        .and_then(|v| v.as_u64())
        .or_else(|| {
            result
                .get("output")
                .and_then(|o| o.get("duration_ms"))
                .and_then(|v| v.as_u64())
        });
    match ms {
        Some(ms) if ms >= 1000 => format!("output returned in {:.1}s", ms as f64 / 1000.0),
        Some(ms) => format!("output returned in {ms} ms"),
        None => "output returned to the originating device".into(),
    }
}

fn emit_task(
    kind: &str,
    title: &str,
    detail: &str,
    task: &crate::state::TaskView,
    progress: Option<f32>,
) {
    bus().emit(EventRecord {
        seq: 0,
        ts_ms: 0,
        kind: kind.to_string(),
        title: title.to_string(),
        detail: detail.to_string(),
        task_id: Some(task.task_id.clone()),
        task_name: Some(task.name.clone()),
        node_id: task.assigned_node_id.clone(),
        node_name: task.assigned_node_name.clone(),
        progress,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seq_increases_and_since_filters() {
        let bus = EventBus::new();
        notice_into(&bus, "a");
        notice_into(&bus, "b");
        assert_eq!(bus.latest(), 2);
        let all = bus.since(0);
        assert!(!all.is_empty());
        let after_first = bus.since(1);
        assert_eq!(after_first.len(), 1);
        assert_eq!(after_first[0].title, "b");
    }

    #[test]
    fn ring_is_bounded() {
        let bus = EventBus::new();
        for i in 0..(CAPACITY + 20) {
            notice_into(&bus, &format!("e{i}"));
        }
        assert_eq!(bus.since(1).len(), CAPACITY);
    }

    #[test]
    fn progress_buckets_round_to_five_percent() {
        assert_eq!(bucket(0.0), 0);
        assert_eq!(bucket(0.07), 5);
        assert_eq!(bucket(0.51), 50);
        assert_eq!(bucket(1.0), 100);
    }

    fn notice_into(bus: &EventBus, title: &str) {
        bus.emit(EventRecord {
            seq: 0,
            ts_ms: 1,
            kind: "test".into(),
            title: title.into(),
            detail: String::new(),
            task_id: None,
            task_name: None,
            node_id: None,
            node_name: None,
            progress: None,
        });
    }
}
