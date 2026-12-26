//! Mesh-Compute algorithm engine.
//!
//! Pure, deterministic, I/O-free algorithm implementations. This crate must not
//! depend on networking, storage, GUI or runtime crates. All inputs are passed
//! in as structured data; all outputs are deterministic decisions.

pub mod admission;
pub mod completion;
pub mod eligibility;
pub mod ewma;
pub mod failure;
pub mod mechanism;
pub mod placement;
pub mod priority;

// v2 Scheduler modules (Phase 3)
pub mod backfill;
pub mod cost_model;
pub mod drf;
pub mod gang;
pub mod ledger;
pub mod phi_accrual;
pub mod preemption;
pub mod v2_scheduler;

pub use admission::{donation_check, AdmissionContext, AdmissionEngine, DonationDecision};
pub use completion::CompletionEstimator;
pub use eligibility::EligibilityFilter;
pub use ewma::{EwmaEstimator, RuntimeHistory};
pub use failure::HeartbeatFailureDetector;
pub use mechanism::{device_fits, device_score, route, MechanismDecision, RouteError, SplitShape, TaskShape};
pub use placement::PlacementEngine;
pub use priority::PriorityAgingQueue;

use mesh_types::{
    ExecutionMode, ExecutionPlan, NodeCandidate, SchedulingContext, SchedulingError, TaskProfile,
};

/// Top-level scheduler facade combining the algorithm pipeline.
pub struct Scheduler {
    pub eligibility: EligibilityFilter,
    pub estimator: CompletionEstimator,
    pub placement: PlacementEngine,
    pub priority_queue: PriorityAgingQueue,
    pub failure_detector: HeartbeatFailureDetector,
}

impl Scheduler {
    pub fn new() -> Self {
        Self {
            eligibility: EligibilityFilter::default(),
            estimator: CompletionEstimator::default(),
            placement: PlacementEngine::default(),
            priority_queue: PriorityAgingQueue::default(),
            failure_detector: HeartbeatFailureDetector::default(),
        }
    }

    /// Run the full FILTER -> PREDICT -> RANK -> RESERVE pipeline for one task.
    pub fn schedule(
        &self,
        task: &TaskProfile,
        candidates: &[NodeCandidate],
        context: &SchedulingContext,
    ) -> Result<ExecutionPlan, SchedulingError> {
        // 1. Feasibility filtering
        let eligible: Vec<NodeCandidate> = candidates
            .iter()
            .filter(|c| {
                self.eligibility
                    .is_eligible(task, c)
                    .eligible
            })
            .cloned()
            .collect();

        if eligible.is_empty() && task.requirements.memory_bytes > 0 {
            // Allow local fallback consideration handled by caller; here just error
        }

        // Local execution consideration: if admin capable, treat as candidate 0
        // (handled by caller adding a synthetic local node when applicable).

        if eligible.is_empty() {
            return Err(SchedulingError::NoEligibleWorkers(
                "no worker satisfies hard requirements".into(),
            ));
        }

        // 2. Predicted completion for each candidate
        let mut scored: Vec<(mesh_types::NodeId, u64, f32)> = Vec::new();
        for c in &eligible {
            let est = self.estimator.estimate(task, c, context);
            scored.push((c.node_id.clone(), est.total_ms, est.confidence));
        }

        // 3. Rank by predicted completion time, then node id for determinism
        scored.sort_by(|a, b| {
            a.1.cmp(&b.1).then_with(|| a.0 .0.cmp(&b.0 .0))
        });

        let best = scored
            .first()
            .ok_or_else(|| SchedulingError::NoEligibleWorkers("empty after filter".into()))?;

        let selected_node = best.0.clone();
        let predicted = best.1;

        // Single-worker-first: only consider distributed if no single worker fits
        // memory. Here we already filtered; if best fits, use single.
        let strategy = ExecutionMode::RemoteSingle;

        let candidate_scores: Vec<(mesh_types::NodeId, u64)> =
            scored.iter().map(|(n, t, _)| (n.clone(), *t)).collect();

        Ok(ExecutionPlan {
            strategy,
            selected_node: Some(selected_node),
            estimated_completion_ms: predicted,
            confidence: best.2,
            reason: format!(
                "selected lowest predicted completion time ({} ms) among {} eligible workers",
                predicted,
                eligible.len()
            ),
            candidate_scores,
        })
    }
}

impl Default for Scheduler {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mesh_types::{
        ClusterId, CpuResources, MemoryResources, NodeId, NodeStatus, PriorityClass,
        ResourceVector, StorageResources, TaskId, TaskRequirements,
    };

    const GB: u64 = 1024 * 1024 * 1024;

    fn task() -> TaskProfile {
        TaskProfile {
            task_id: TaskId("t1".into()),
            cluster_id: ClusterId("c1".into()),
            submitter_node_id: NodeId("origin".into()),
            workload_type: mesh_types::WorkloadType::Native,
            priority: PriorityClass::Normal,
            requirements: TaskRequirements {
                cpu_millis: 1_000,
                memory_bytes: GB,
                ..Default::default()
            },
            estimated_local_ms: Some(3_000),
            estimated_remote_ms: None,
            deadline_ms: None,
            max_retries: 2,
            idempotency_key: None,
            created_at_ms: 0,
        }
    }

    fn candidate(id: &str, queue_depth: u32, rtt_ms: f32) -> NodeCandidate {
        NodeCandidate {
            node_id: NodeId(id.into()),
            capabilities: mesh_types::NodeCapabilities {
                cpu: CpuResources {
                    logical_cores: 8,
                    ..Default::default()
                },
                memory: MemoryResources {
                    total_bytes: 16 * GB,
                    available_bytes: 12 * GB,
                    ..Default::default()
                },
                storage: StorageResources {
                    available_bytes: 50 * GB,
                    ..Default::default()
                },
                runtimes: vec!["native".into()],
                ..Default::default()
            },
            available: ResourceVector {
                cpu_millis: 8_000,
                memory_bytes: 12 * GB,
                vram_bytes: 0,
                storage_bytes: 50 * GB,
            },
            queue_depth,
            rtt_ms,
            throughput_mbps: 1_000.0,
            trust_state: mesh_types::TrustState::Trusted,
            status: NodeStatus::Online,
        }
    }

    #[test]
    fn scheduler_picks_the_lowest_predicted_completion() {
        let scheduler = Scheduler::new();
        let slow = candidate("slow", 3, 40.0);
        let fast = candidate("fast", 0, 2.0);

        let plan = scheduler
            .schedule(&task(), &[slow, fast], &SchedulingContext::default())
            .expect("a candidate is eligible");

        assert_eq!(plan.selected_node, Some(NodeId("fast".into())));
        assert_eq!(plan.strategy, ExecutionMode::RemoteSingle);
        assert_eq!(plan.candidate_scores.len(), 2);
        let fast_ms = plan.candidate_scores[0].1;
        let slow_ms = plan.candidate_scores[1].1;
        assert!(fast_ms < slow_ms, "{fast_ms} vs {slow_ms}");
        assert_eq!(plan.estimated_completion_ms, fast_ms);
        assert!(plan.reason.contains("eligible workers"), "{}", plan.reason);
        // Local estimate (3000) dominates; queue and RTT only break the tie.
        assert!(fast_ms >= 3_000);
    }

    #[test]
    fn scheduler_still_rejects_ineligible_clusters() {
        let scheduler = Scheduler::new();
        let mut offline = candidate("offline", 0, 1.0);
        offline.status = NodeStatus::Offline;
        assert!(scheduler
            .schedule(&task(), &[offline], &SchedulingContext::default())
            .is_err());
    }
}

pub mod offload_plan;
