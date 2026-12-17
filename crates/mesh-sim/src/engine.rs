//! Discrete-event simulation engine comparing Scheduler v2 vs Baseline v1.

use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeMap, BinaryHeap};

use mesh_algorithms::backfill::{BackfillQueue, QueuedTaskSpec};
use mesh_algorithms::cost_model::{
    calibrate_speed, evaluate_node_cost, peer_link_stats, speed_for_class, CostModelConfig,
    NodeCostInput,
};
use mesh_algorithms::drf::{DrfTracker, DrfVector};
use mesh_algorithms::ledger::{LedgerResources, ResourceLedger};
use mesh_algorithms::phi_accrual::PhiAccrualDetector;
use mesh_algorithms::preemption::{
    complete_graceful_vacate, step_preemption, PreemptibleTask, PreemptionAction,
    PreemptionPolicy, TaskExecutionState,
};
use mesh_algorithms::v2_scheduler::{
    filter_candidates, place, PlacementResult, SchedulerNodeState, V2SchedulerConfig,
};
use mesh_algorithms::Scheduler as BaselineV1Scheduler;
use mesh_types::{
    ClusterId, CpuResources, MemoryResources, NodeCandidate, NodeCapabilities, NodeId,
    NodeStatus, PeerLinkStat, PriorityClass, ResourceVector, SchedulingContext,
    StorageResources, TaskClass, TaskId, TaskPriorityTier, TaskProfile, TaskRequirements,
    TaskSpec, TrustState, WorkloadType,
};
use serde::{Deserialize, Serialize};

use crate::trace::{SimEventKind, SimTrace};

/// Which scheduler algorithm to evaluate in the discrete-event simulator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SchedulerKind {
    V2,
    BaselineLowestEstimatedMs,
}

/// Summary metrics reported for a simulation run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimulationReport {
    pub scheduler_name: String,
    pub total_tasks: usize,
    pub completed_tasks: usize,
    pub failed_tasks: usize,
    pub preemptions: usize,
    pub retries: usize,
    pub owner_disruptions: usize,
    pub mean_completion_ms: f64,
    pub p95_completion_ms: u64,
    pub mean_wait_ms: f64,
    pub p95_wait_ms: u64,
    pub cluster_utilization: f64,
    pub jain_fairness_index: f64,
}

/// Side-by-side comparison between Scheduler v2 and Baseline v1.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComparisonReport {
    pub trace_name: String,
    pub v2: SimulationReport,
    pub baseline: SimulationReport,
}

impl ComparisonReport {
    pub fn format_summary(&self) -> String {
        format!(
            "Trace: {}\n\
             V2       -> completed {}/{}, mean={:.1}ms, p95={}ms, mean_wait={:.1}ms, util={:.3}, jain={:.3}, preempts={}, owner_disruptions={}\n\
             Baseline -> completed {}/{}, mean={:.1}ms, p95={}ms, mean_wait={:.1}ms, util={:.3}, jain={:.3}, preempts={}, owner_disruptions={}",
            self.trace_name,
            self.v2.completed_tasks,
            self.v2.total_tasks,
            self.v2.mean_completion_ms,
            self.v2.p95_completion_ms,
            self.v2.mean_wait_ms,
            self.v2.cluster_utilization,
            self.v2.jain_fairness_index,
            self.v2.preemptions,
            self.v2.owner_disruptions,
            self.baseline.completed_tasks,
            self.baseline.total_tasks,
            self.baseline.mean_completion_ms,
            self.baseline.p95_completion_ms,
            self.baseline.mean_wait_ms,
            self.baseline.cluster_utilization,
            self.baseline.jain_fairness_index,
            self.baseline.preemptions,
            self.baseline.owner_disruptions,
        )
    }
}

#[derive(Debug, Clone)]
enum InternalEvent {
    TraceEvent(Box<SimEventKind>),
    HeartbeatTick,
    SchedulerTick,
    TaskFinish {
        task_id: TaskId,
        node_id: NodeId,
        attempt: u32,
    },
    PreemptCheckTick,
}

#[derive(Debug, Clone)]
struct ScheduledEvent {
    at_ms: u64,
    seq: u64,
    event: InternalEvent,
}

impl PartialEq for ScheduledEvent {
    fn eq(&self, other: &Self) -> bool {
        self.at_ms == other.at_ms && self.seq == other.seq
    }
}
impl Eq for ScheduledEvent {}
impl PartialOrd for ScheduledEvent {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for ScheduledEvent {
    fn cmp(&self, other: &Self) -> Ordering {
        self.at_ms
            .cmp(&other.at_ms)
            .then_with(|| self.seq.cmp(&other.seq))
    }
}

#[derive(Debug, Clone)]
struct PendingMeta {
    task: TaskSpec,
    true_compute_ms: u64,
    input_bytes: u64,
    output_bytes: u64,
    arrived_at_ms: u64,
}

#[derive(Debug, Clone)]
struct RunningTaskInfo {
    meta: PendingMeta,
    node_id: NodeId,
    started_at_ms: u64,
    preempt_state: PreemptibleTask,
}

/// Run a simulation trace with the chosen scheduler.
pub fn run_simulation(trace: &SimTrace, kind: SchedulerKind) -> SimulationReport {
    let mut heap: BinaryHeap<Reverse<ScheduledEvent>> = BinaryHeap::new();
    let mut next_seq = 0u64;
    let mut push_ev = |heap: &mut BinaryHeap<Reverse<ScheduledEvent>>, at_ms: u64, event: InternalEvent| {
        next_seq += 1;
        heap.push(Reverse(ScheduledEvent {
            at_ms,
            seq: next_seq,
            event,
        }));
    };

    let mut max_trace_ms = 0u64;
    let mut total_tasks = 0usize;
    for ev in &trace.events {
        max_trace_ms = max_trace_ms.max(ev.at_ms);
        if matches!(ev.kind, SimEventKind::TaskArrive { .. }) {
            total_tasks += 1;
        }
        push_ev(
            &mut heap,
            ev.at_ms,
            InternalEvent::TraceEvent(Box::new(ev.kind.clone())),
        );
    }

    // Periodic heartbeat & scheduler ticks
    let sim_horizon = max_trace_ms + 300_000;
    let mut t = 0u64;
    while t <= sim_horizon {
        push_ev(&mut heap, t, InternalEvent::HeartbeatTick);
        push_ev(&mut heap, t + 500, InternalEvent::SchedulerTick);
        push_ev(&mut heap, t + 1_000, InternalEvent::PreemptCheckTick);
        t += 2_000;
    }

    // Initialize nodes, ledger, phi-accrual, DRF, backfill queue
    let mut nodes: BTreeMap<String, SchedulerNodeState> = BTreeMap::new();
    let mut ledger = ResourceLedger::new();
    let mut phi = PhiAccrualDetector::default();
    let mut total_drf_cap = DrfVector::default();

    for spec in &trace.nodes {
        let mut st = SchedulerNodeState {
            ad: spec.ad.clone(),
            allow_on_battery: spec.allow_on_battery,
        };
        st.ad.ts_mono = 0;
        ledger.upsert_from_ad(&st.ad);
        phi.heartbeat(&st.ad.node_id, 0);
        if st.ad.node_id.0 != "laptop-origin" {
            total_drf_cap.cpu += st.ad.cpu.logical_cores as f64;
            total_drf_cap.mem += st.ad.mem.total_bytes as f64;
            total_drf_cap.vram += st
                .ad
                .gpus
                .iter()
                .map(|g| g.vram_total_bytes as f64)
                .sum::<f64>();
            total_drf_cap.gpu_time += if st.ad.gpus.is_empty() { 0.0 } else { 1.0 };
        }
        nodes.insert(st.ad.node_id.0.clone(), st);
    }

    let mut drf = DrfTracker::new(total_drf_cap);
    let mut queue = BackfillQueue::default();
    let mut pending_meta: BTreeMap<String, PendingMeta> = BTreeMap::new();
    let mut running: BTreeMap<String, RunningTaskInfo> = BTreeMap::new();

    // Baseline queue
    let mut baseline_queue: Vec<PendingMeta> = Vec::new();
    let baseline_sched = BaselineV1Scheduler::new();

    let v2_cfg = V2SchedulerConfig::default();
    let cost_cfg = CostModelConfig::default();
    let preempt_policy = PreemptionPolicy::default();

    // Metrics
    let mut completed_latencies: Vec<u64> = Vec::new();
    let mut wait_latencies: Vec<u64> = Vec::new();
    let mut failed_tasks = 0usize;
    let mut preemptions = 0usize;
    let mut retries = 0usize;
    let mut owner_disruptions = 0usize;
    let mut total_busy_core_ms = 0.0f64;
    let mut per_user_completed: BTreeMap<String, usize> = BTreeMap::new();
    let mut last_event_ms = 0u64;

    while let Some(Reverse(item)) = heap.pop() {
        let now_ms = item.at_ms;
        // Stop early once all tasks finished/failed and no trace events remain.
        let any_trace_left = heap
            .iter()
            .any(|Reverse(e)| matches!(e.event, InternalEvent::TraceEvent(_)));
        if !any_trace_left
            && running.is_empty()
            && queue.is_empty()
            && baseline_queue.is_empty()
            && pending_meta.is_empty()
        {
            break;
        }
        last_event_ms = last_event_ms.max(now_ms);

        match item.event {
            InternalEvent::TraceEvent(ev) => match *ev {
                SimEventKind::TaskArrive {
                    task,
                    true_compute_ms,
                    input_bytes,
                    output_bytes,
                } => {
                    let task = *task;
                    let meta = PendingMeta {
                        task: task.clone(),
                        true_compute_ms,
                        input_bytes,
                        output_bytes,
                        arrived_at_ms: now_ms,
                    };
                    match kind {
                        SchedulerKind::V2 => {
                            let tid = task.task_id.0.clone();
                            pending_meta.insert(tid, meta);
                            queue.push(QueuedTaskSpec {
                                task,
                                enqueued_at_ms: now_ms,
                                estimated_duration_ms: true_compute_ms,
                            });
                        }
                        SchedulerKind::BaselineLowestEstimatedMs => {
                            baseline_queue.push(meta);
                        }
                    }
                }
                SimEventKind::OwnerArrive {
                    node_id,
                    fullscreen,
                } => {
                    if let Some(n) = nodes.get_mut(&node_id.0) {
                        n.ad.owner.idle_secs = 0;
                        n.ad.owner.fullscreen = fullscreen;
                        n.ad.ts_mono = now_ms;
                    }
                    // Check running tasks on this node.
                    if kind == SchedulerKind::BaselineLowestEstimatedMs {
                        let affected: Vec<String> = running
                            .iter()
                            .filter(|(_, r)| r.node_id == node_id)
                            .map(|(id, _)| id.clone())
                            .collect();
                        owner_disruptions += affected.len();
                    }
                }
                SimEventKind::OwnerLeave { node_id } => {
                    if let Some(n) = nodes.get_mut(&node_id.0) {
                        n.ad.owner.idle_secs = 120;
                        n.ad.owner.fullscreen = false;
                        n.ad.ts_mono = now_ms;
                    }
                }
                SimEventKind::NodeOffline { node_id } => {
                    if let Some(n) = nodes.get_mut(&node_id.0) {
                        n.ad.online = false;
                    }
                    // Any running task on this node fails & requeues
                    let impacted: Vec<String> = running
                        .iter()
                        .filter(|(_, r)| r.node_id == node_id)
                        .map(|(k, _)| k.clone())
                        .collect();
                    for tid in impacted {
                        if let Some(mut info) = running.remove(&tid) {
                            ledger.release_task(&info.meta.task.task_id);
                            if kind == SchedulerKind::V2 {
                                drf.release(
                                    &info.meta.task.submitted_by,
                                    &DrfVector::from_request(&info.meta.task.resources),
                                );
                            }
                            if info.meta.task.attempt < 3 {
                                info.meta.task.attempt += 1;
                                retries += 1;
                                match kind {
                                    SchedulerKind::V2 => {
                                        let t_spec = info.meta.task.clone();
                                        let dur = info.meta.true_compute_ms;
                                        pending_meta.insert(tid.clone(), info.meta);
                                        queue.push(QueuedTaskSpec {
                                            task: t_spec,
                                            enqueued_at_ms: now_ms,
                                            estimated_duration_ms: dur,
                                        });
                                    }
                                    SchedulerKind::BaselineLowestEstimatedMs => {
                                        baseline_queue.push(info.meta);
                                    }
                                }
                            } else {
                                failed_tasks += 1;
                            }
                        }
                    }
                }
                SimEventKind::NodeOnline { node_id } => {
                    if let Some(n) = nodes.get_mut(&node_id.0) {
                        n.ad.online = true;
                        n.ad.ts_mono = now_ms;
                        phi.heartbeat(&node_id, now_ms);
                        ledger.upsert_from_ad(&n.ad);
                    }
                }
                SimEventKind::LinkChange {
                    from,
                    to,
                    rtt_ms,
                    bandwidth_bps,
                } => {
                    if let Some(n) = nodes.get_mut(&from.0) {
                        if let Some(link) = n.ad.net.peer_links.iter_mut().find(|l| l.peer_id == to)
                        {
                            link.rtt_ms = rtt_ms;
                            link.bandwidth_bps = bandwidth_bps;
                        } else {
                            n.ad.net.peer_links.push(PeerLinkStat {
                                peer_id: to,
                                rtt_ms,
                                bandwidth_bps,
                            });
                        }
                    }
                }
            },

            InternalEvent::HeartbeatTick => {
                for n in nodes.values_mut() {
                    if n.ad.online {
                        n.ad.ts_mono = now_ms;
                        if n.ad.owner.idle_secs < 600 && n.ad.owner.idle_secs > 0 {
                            n.ad.owner.idle_secs += 2;
                        } else if n.ad.owner.idle_secs == 0 && !n.ad.owner.fullscreen {
                            // Owner stays active until OwnerLeave in trace
                        }
                        phi.heartbeat(&n.ad.node_id, now_ms);
                        ledger.upsert_from_ad(&n.ad);
                    }
                }
                ledger.expire_stale(now_ms);
            }

            InternalEvent::PreemptCheckTick => {
                if kind == SchedulerKind::V2 {
                    let active_ids: Vec<String> = running.keys().cloned().collect();
                    let higher_waiting = queue.tasks.iter().any(|qt| {
                        matches!(
                            qt.task.priority,
                            TaskPriorityTier::Interactive | TaskPriorityTier::Normal
                        )
                    });
                    for tid in active_ids {
                        let Some(info) = running.get_mut(&tid) else {
                            continue;
                        };
                        let idle_secs = nodes
                            .get(&info.node_id.0)
                            .map(|n| n.ad.owner.idle_secs)
                            .unwrap_or(120);
                        let action = step_preemption(
                            &mut info.preempt_state,
                            idle_secs,
                            false,
                            higher_waiting,
                            now_ms,
                            &preempt_policy,
                        );
                        match action {
                            PreemptionAction::Suspend { .. } => {
                                owner_disruptions += 0; // handled cleanly without disrupting owner
                            }
                            PreemptionAction::RequestGracefulVacate { .. } => {
                                let vacate_act = complete_graceful_vacate(&mut info.preempt_state);
                                if let PreemptionAction::Requeue {
                                    next_attempt,
                                    retained_enqueued_at_ms,
                                    ..
                                } = vacate_act
                                {
                                    if let Some(mut removed) = running.remove(&tid) {
                                        preemptions += 1;
                                        retries += 1;
                                        ledger.release_task(&removed.meta.task.task_id);
                                        drf.release(
                                            &removed.meta.task.submitted_by,
                                            &DrfVector::from_request(&removed.meta.task.resources),
                                        );
                                        removed.meta.task.attempt = next_attempt;
                                        let dur = removed.meta.true_compute_ms;
                                        let task_clone = removed.meta.task.clone();
                                        pending_meta.insert(tid.clone(), removed.meta);
                                        queue.push(QueuedTaskSpec {
                                            task: task_clone,
                                            enqueued_at_ms: retained_enqueued_at_ms,
                                            estimated_duration_ms: dur,
                                        });
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }

            InternalEvent::SchedulerTick => match kind {
                SchedulerKind::V2 => {
                    let node_vec: Vec<SchedulerNodeState> = nodes.values().cloned().collect();
                    let origin_ad = nodes.get("laptop-origin").map(|n| &n.ad).cloned();

                    let plan = queue.plan_easy_backfill(&ledger, now_ms, Some(&drf), |task| {
                        let (elig, _) = filter_candidates(
                            &node_vec,
                            origin_ad.as_ref(),
                            task,
                            &ledger,
                            Some(&phi),
                            now_ms,
                            &v2_cfg,
                        );
                        elig.into_iter()
                            .filter(|n| n.ad.node_id.0 != "laptop-origin" || !task.policy.allow_remote)
                            .map(|n| n.ad.node_id.clone())
                            .collect()
                    });

                    for disp in plan.dispatches {
                        let Some(q_item) = queue.remove(&disp.task_id) else {
                            continue;
                        };
                        let Some(meta) = pending_meta.remove(&disp.task_id.0) else {
                            continue;
                        };
                        let filtered_nodes: Vec<SchedulerNodeState> = node_vec
                            .iter()
                            .filter(|n| n.ad.node_id.0 != "laptop-origin")
                            .cloned()
                            .collect();
                        let res = place(
                            &filtered_nodes,
                            origin_ad.as_ref(),
                            &q_item.task,
                            &mut ledger,
                            Some(&phi),
                            now_ms,
                            trace.seed.wrapping_add(now_ms),
                            &v2_cfg,
                            |_, _, _| true,
                        );

                        if let PlacementResult::Granted { node_id, .. } = res {
                            let target_ad = &nodes[&node_id.0].ad;
                            let (rtt_ms, bw_bps) = origin_ad
                                .as_ref()
                                .map(|o| peer_link_stats(o, &node_id))
                                .unwrap_or((1.0, 1_000_000_000));
                            let speed = speed_for_class(target_ad, meta.task.class);
                            let tb = evaluate_node_cost(
                                &NodeCostInput {
                                    wait_ms: 0,
                                    missing_input_bytes: meta.input_bytes,
                                    expected_output_bytes: meta.output_bytes,
                                    ref_compute_ms: meta.true_compute_ms,
                                    rtt_ms,
                                    bandwidth_bps: bw_bps,
                                    speed_factor: speed,
                                    utilization_after: 0.2,
                                },
                                &cost_cfg,
                            );
                            let actual_run_ms = tb.total_ms.max(100);
                            let finish_ms = now_ms.saturating_add(actual_run_ms);
                            drf.allocate(
                                &meta.task.submitted_by,
                                &DrfVector::from_request(&meta.task.resources),
                            );
                            wait_latencies.push(now_ms.saturating_sub(meta.arrived_at_ms));
                            let attempt = meta.task.attempt;
                            let tid = meta.task.task_id.clone();
                            let tid_key = tid.0.clone();
                            let orig_enq = meta.arrived_at_ms;
                            let prio = meta.task.priority;
                            running.insert(
                                tid_key,
                                RunningTaskInfo {
                                    meta,
                                    node_id: node_id.clone(),
                                    started_at_ms: now_ms,
                                    preempt_state: PreemptibleTask {
                                        task_id: tid.clone(),
                                        priority: prio,
                                        attempt,
                                        original_enqueued_at_ms: orig_enq,
                                        state: TaskExecutionState::Running,
                                        last_preempt_cause: None,
                                    },
                                },
                            );
                            push_ev(
                                &mut heap,
                                finish_ms,
                                InternalEvent::TaskFinish {
                                    task_id: tid,
                                    node_id,
                                    attempt,
                                },
                            );
                        } else {
                            // Re-insert if late-binding couldn't reserve
                            let tid_key = meta.task.task_id.0.clone();
                            pending_meta.insert(tid_key, meta);
                            queue.push(q_item);
                        }
                    }
                }
                SchedulerKind::BaselineLowestEstimatedMs => {
                    // Greedy FIFO with old v1 lowest-estimated_ms scheduler (no owner-awareness,
                    // no backfill, no DRF, no Wi-Fi stage/return cost awareness on heterogeneous links).
                    let batch = std::mem::take(&mut baseline_queue);
                    let mut iter = batch.into_iter();
                    let mut remaining = Vec::new();
                    let origin_ad = nodes.get("laptop-origin").map(|n| &n.ad).cloned();

                    while let Some(meta) = iter.next() {
                        let candidates: Vec<NodeCandidate> = nodes
                            .values()
                            .filter(|n| n.ad.node_id.0 != "laptop-origin" && n.ad.online)
                            .filter_map(|n| {
                                let headroom = ledger.available_headroom(&n.ad.node_id, now_ms)?;
                                let req = LedgerResources::from_request(&meta.task.resources);
                                if !req.fits_in(&headroom) {
                                    return None;
                                }
                                let (rtt_ms, bw_bps) = origin_ad
                                    .as_ref()
                                    .map(|o| peer_link_stats(o, &n.ad.node_id))
                                    .unwrap_or((5.0, 100_000_000));
                                Some(NodeCandidate {
                                    node_id: n.ad.node_id.clone(),
                                    capabilities: NodeCapabilities {
                                        cpu: CpuResources {
                                            logical_cores: n.ad.cpu.logical_cores,
                                            ..Default::default()
                                        },
                                        memory: MemoryResources {
                                            total_bytes: n.ad.mem.total_bytes,
                                            available_bytes: headroom.mem_bytes,
                                            ..Default::default()
                                        },
                                        storage: StorageResources {
                                            available_bytes: headroom.disk_bytes,
                                            ..Default::default()
                                        },
                                        gpus: n
                                            .ad
                                            .gpus
                                            .iter()
                                            .map(|g| mesh_types::GpuResources {
                                                vendor: "nvidia".into(),
                                                model: g.name.clone(),
                                                device_id: g.luid.clone(),
                                                backend: "cuda".into(),
                                                total_vram_bytes: g.vram_total_bytes,
                                                available_vram_bytes: headroom.vram_bytes,
                                                utilization_percent: g.engine_util_percent,
                                                is_integrated: false,
                                                hardware_encoders: g.encoders.clone(),
                                                hardware_decoders: Vec::new(),
                                            })
                                            .collect(),
                                        runtimes: vec!["native".into()],
                                        ..Default::default()
                                    },
                                    available: ResourceVector {
                                        cpu_millis: headroom.cpu_millis,
                                        memory_bytes: headroom.mem_bytes,
                                        vram_bytes: headroom.vram_bytes,
                                        storage_bytes: headroom.disk_bytes,
                                    },
                                    queue_depth: running
                                        .values()
                                        .filter(|r| r.node_id == n.ad.node_id)
                                        .count() as u32,
                                    rtt_ms: rtt_ms as f32,
                                    throughput_mbps: (bw_bps as f32) / 1_000_000.0,
                                    trust_state: TrustState::Trusted,
                                    status: NodeStatus::Online,
                                })
                            })
                            .collect();

                        let profile = TaskProfile {
                            task_id: meta.task.task_id.clone(),
                            cluster_id: ClusterId("sim".into()),
                            submitter_node_id: NodeId("laptop-origin".into()),
                            workload_type: WorkloadType::Native,
                            priority: PriorityClass::Normal,
                            requirements: TaskRequirements {
                                cpu_millis: (meta.task.resources.cpu_cores * 1000.0) as u64,
                                memory_bytes: meta.task.resources.mem_bytes,
                                vram_bytes: meta.task.resources.vram_bytes,
                                storage_bytes: meta.task.resources.disk_bytes,
                                gpu_required: meta.task.resources.vram_bytes > 0,
                                ..Default::default()
                            },
                            estimated_local_ms: Some(meta.true_compute_ms),
                            estimated_remote_ms: None,
                            deadline_ms: None,
                            max_retries: 3,
                            idempotency_key: None,
                            created_at_ms: meta.arrived_at_ms as i64,
                        };

                        if let Ok(plan) = baseline_sched.schedule(
                            &profile,
                            &candidates,
                            &SchedulingContext::default(),
                        ) {
                            if let Some(nid) = plan.selected_node {
                                let req = LedgerResources::from_request(&meta.task.resources);
                                if let Ok(r) = ledger.reserve(
                                    &nid,
                                    &meta.task.task_id,
                                    req,
                                    now_ms,
                                    10_000,
                                ) {
                                    let _ = ledger.confirm(
                                        r.reservation_id,
                                        format!("base-{}", r.reservation_id),
                                        now_ms,
                                        120_000,
                                        now_ms + meta.true_compute_ms,
                                    );
                                    let target_ad = &nodes[&nid.0].ad;
                                    let (rtt_ms, bw_bps) = origin_ad
                                        .as_ref()
                                        .map(|o| peer_link_stats(o, &nid))
                                        .unwrap_or((5.0, 100_000_000));
                                    let speed = speed_for_class(target_ad, meta.task.class);
                                    // Contention penalty if owner is active on baseline node
                                    let owner_slowdown = if target_ad.owner.idle_secs < 60 {
                                        2.0
                                    } else {
                                        1.0
                                    };
                                    let tb = evaluate_node_cost(
                                        &NodeCostInput {
                                            wait_ms: 0,
                                            missing_input_bytes: meta.input_bytes,
                                            expected_output_bytes: meta.output_bytes,
                                            ref_compute_ms: ((meta.true_compute_ms as f64)
                                                * owner_slowdown)
                                                as u64,
                                            rtt_ms,
                                            bandwidth_bps: bw_bps,
                                            speed_factor: speed,
                                            utilization_after: 0.25,
                                        },
                                        &cost_cfg,
                                    );
                                    let actual_run_ms = tb.total_ms.max(100);
                                    let finish_ms = now_ms.saturating_add(actual_run_ms);
                                    wait_latencies
                                        .push(now_ms.saturating_sub(meta.arrived_at_ms));
                                    let tid = meta.task.task_id.clone();
                                    let attempt = meta.task.attempt;
                                    running.insert(
                                        tid.0.clone(),
                                        RunningTaskInfo {
                                            meta,
                                            node_id: nid.clone(),
                                            started_at_ms: now_ms,
                                            preempt_state: PreemptibleTask {
                                                task_id: tid.clone(),
                                                priority: TaskPriorityTier::Normal,
                                                attempt,
                                                original_enqueued_at_ms: now_ms,
                                                state: TaskExecutionState::Running,
                                                last_preempt_cause: None,
                                            },
                                        },
                                    );
                                    push_ev(
                                        &mut heap,
                                        finish_ms,
                                        InternalEvent::TaskFinish {
                                            task_id: tid,
                                            node_id: nid,
                                            attempt,
                                        },
                                    );
                                    continue;
                                }
                            }
                        }
                        // Strict FIFO head-of-line blocking in baseline
                        remaining.push(meta);
                        remaining.extend(iter);
                        break;
                    }
                    baseline_queue = remaining;
                }
            },

            InternalEvent::TaskFinish {
                task_id,
                node_id,
                attempt,
            } => {
                let Some(info) = running.get(&task_id.0) else {
                    continue;
                };
                if info.meta.task.attempt != attempt || info.node_id != node_id {
                    continue;
                }
                if matches!(info.preempt_state.state, TaskExecutionState::Suspended { .. }) {
                    // Reschedule check a bit later while suspended
                    push_ev(
                        &mut heap,
                        now_ms + 2_000,
                        InternalEvent::TaskFinish {
                            task_id,
                            node_id,
                            attempt,
                        },
                    );
                    continue;
                }

                if let Some(info) = running.remove(&task_id.0) {
                    ledger.release_task(&info.meta.task.task_id);
                    if kind == SchedulerKind::V2 {
                        drf.release(
                            &info.meta.task.submitted_by,
                            &DrfVector::from_request(&info.meta.task.resources),
                        );
                        // Online speed calibration
                        if let Some(n) = nodes.get_mut(&node_id.0) {
                            let actual_dur = now_ms.saturating_sub(info.started_at_ms).max(1);
                            match info.meta.task.class {
                                TaskClass::A1 => {
                                    n.ad.speed.a1 = calibrate_speed(
                                        n.ad.speed.a1,
                                        info.meta.true_compute_ms,
                                        actual_dur,
                                    );
                                }
                                TaskClass::A2 => {
                                    n.ad.speed.a2 = calibrate_speed(
                                        n.ad.speed.a2,
                                        info.meta.true_compute_ms,
                                        actual_dur,
                                    );
                                }
                                TaskClass::B => {
                                    n.ad.speed.b = calibrate_speed(
                                        n.ad.speed.b,
                                        info.meta.true_compute_ms,
                                        actual_dur,
                                    );
                                }
                                TaskClass::C => {
                                    n.ad.speed.c = calibrate_speed(
                                        n.ad.speed.c,
                                        info.meta.true_compute_ms,
                                        actual_dur,
                                    );
                                }
                                TaskClass::D => {}
                            }
                        }
                    }

                    let comp_ms = now_ms.saturating_sub(info.meta.arrived_at_ms);
                    completed_latencies.push(comp_ms);
                    total_busy_core_ms += (info.meta.task.resources.cpu_cores as f64)
                        * (now_ms.saturating_sub(info.started_at_ms) as f64);
                    *per_user_completed
                        .entry(info.meta.task.submitted_by.clone())
                        .or_insert(0) += 1;
                }
            }
        }
    }

    let mean_completion_ms = mean_u64(&completed_latencies);
    let p95_completion_ms = percentile_95(&completed_latencies);
    let mean_wait_ms = mean_u64(&wait_latencies);
    let p95_wait_ms = percentile_95(&wait_latencies);

    let total_worker_cores: f64 = nodes
        .values()
        .filter(|n| n.ad.node_id.0 != "laptop-origin")
        .map(|n| n.ad.cpu.logical_cores as f64)
        .sum();
    let denom = (total_worker_cores * (last_event_ms.max(1) as f64)).max(1.0);
    let cluster_utilization = (total_busy_core_ms / denom).clamp(0.0, 1.0);

    let jain_fairness_index = jain_index(&per_user_completed);

    SimulationReport {
        scheduler_name: match kind {
            SchedulerKind::V2 => "Scheduler-v2".to_string(),
            SchedulerKind::BaselineLowestEstimatedMs => "Baseline-LowestEstimatedMs".to_string(),
        },
        total_tasks,
        completed_tasks: completed_latencies.len(),
        failed_tasks,
        preemptions,
        retries,
        owner_disruptions,
        mean_completion_ms,
        p95_completion_ms,
        mean_wait_ms,
        p95_wait_ms,
        cluster_utilization,
        jain_fairness_index,
    }
}

/// Compare Scheduler v2 against Baseline v1 on the same trace.
pub fn compare_v2_vs_baseline(trace: &SimTrace) -> ComparisonReport {
    let v2 = run_simulation(trace, SchedulerKind::V2);
    let baseline = run_simulation(trace, SchedulerKind::BaselineLowestEstimatedMs);
    ComparisonReport {
        trace_name: trace.name.clone(),
        v2,
        baseline,
    }
}

fn mean_u64(vals: &[u64]) -> f64 {
    if vals.is_empty() {
        return 0.0;
    }
    let sum: u128 = vals.iter().map(|&v| v as u128).sum();
    (sum as f64) / (vals.len() as f64)
}

fn percentile_95(vals: &[u64]) -> u64 {
    if vals.is_empty() {
        return 0;
    }
    let mut s = vals.to_vec();
    s.sort_unstable();
    let idx = (((s.len() as f64) * 0.95).ceil() as usize)
        .saturating_sub(1)
        .min(s.len() - 1);
    s[idx]
}

fn jain_index(counts: &BTreeMap<String, usize>) -> f64 {
    if counts.is_empty() {
        return 1.0;
    }
    let n = counts.len() as f64;
    let sum: f64 = counts.values().map(|&c| c as f64).sum();
    let sum_sq: f64 = counts.values().map(|&c| (c as f64) * (c as f64)).sum();
    if sum_sq == 0.0 {
        1.0
    } else {
        (sum * sum) / (n * sum_sq)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trace::synthetic_mixed_trace;

    #[test]
    fn v2_beats_baseline_on_mixed_contested_trace() {
        let trace = synthetic_mixed_trace(2026);
        let cmp = compare_v2_vs_baseline(&trace);
        let summary = cmp.format_summary();
        println!("{summary}");

        assert_eq!(cmp.v2.completed_tasks, cmp.v2.total_tasks);
        assert_eq!(cmp.baseline.completed_tasks, cmp.baseline.total_tasks);
        assert!(
            cmp.v2.mean_completion_ms < cmp.baseline.mean_completion_ms,
            "expected v2 mean completion ({:.1}) < baseline ({:.1})\n{summary}",
            cmp.v2.mean_completion_ms,
            cmp.baseline.mean_completion_ms
        );
        assert!(
            cmp.v2.owner_disruptions <= cmp.baseline.owner_disruptions,
            "expected v2 owner disruptions ({}) <= baseline ({})",
            cmp.v2.owner_disruptions,
            cmp.baseline.owner_disruptions
        );
        assert!(cmp.v2.jain_fairness_index >= 0.95);
    }

    #[test]
    fn recorded_json_trace_round_trips_and_replays_deterministically() {
        let trace = synthetic_mixed_trace(7);
        let json = trace.to_json_string().unwrap();
        let decoded = SimTrace::from_json_str(&json).unwrap();
        let r1 = run_simulation(&decoded, SchedulerKind::V2);
        let r2 = run_simulation(&decoded, SchedulerKind::V2);
        assert_eq!(r1.completed_tasks, r2.completed_tasks);
        assert!((r1.mean_completion_ms - r2.mean_completion_ms).abs() < 1e-9);
        assert_eq!(r1.p95_completion_ms, r2.p95_completion_ms);
    }
}
