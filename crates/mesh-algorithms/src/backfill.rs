//! Priority Queues, Aging, and EASY Backfill (Section 10.6).
//!
//! - Tiers: `Interactive (3) > Normal (2) > Batch (1) > Scavenger (0)`.
//! - Within a tier: order by `(deadline, age)`.
//! - Aging: `+1` tier boost per 60 s waiting, capped at `Normal` for `Batch`
//!   (and `Scavenger`), so nothing starves without preempting `Interactive`.
//! - EASY backfill: head-of-queue task gets a shadow reservation at its earliest
//!   feasible start; a later task may start immediately only if its predicted
//!   finish is before the head's reserved start, or it does not consume
//!   resources on the head's reserved node needed by the head.

use std::collections::BTreeMap;

use mesh_types::{NodeId, TaskId, TaskPriorityTier, TaskSpec};
use serde::{Deserialize, Serialize};

use crate::drf::DrfTracker;
use crate::ledger::{LedgerResources, ResourceLedger};

/// Aging step interval: +1 tier per 60 s waiting (Section 10.6 & Appendix A).
pub const AGING_STEP_MS: u64 = 60_000;

/// Numeric rank of a priority tier (`Interactive = 3 > Normal = 2 > Batch = 1 > Scavenger = 0`).
pub fn tier_rank(tier: TaskPriorityTier) -> u8 {
    match tier {
        TaskPriorityTier::Scavenger => 0,
        TaskPriorityTier::Batch => 1,
        TaskPriorityTier::Normal => 2,
        TaskPriorityTier::Interactive => 3,
    }
}

/// Convert a numeric rank back to [`TaskPriorityTier`].
pub fn rank_to_tier(rank: u8) -> TaskPriorityTier {
    match rank {
        0 => TaskPriorityTier::Scavenger,
        1 => TaskPriorityTier::Batch,
        2 => TaskPriorityTier::Normal,
        _ => TaskPriorityTier::Interactive,
    }
}

/// Compute effective priority tier after aging (`+1` tier per 60 s waiting,
/// Batch/Scavenger capped at `Normal`).
pub fn effective_tier(
    base: TaskPriorityTier,
    enqueued_at_ms: u64,
    now_ms: u64,
    aging_step_ms: u64,
) -> TaskPriorityTier {
    let waited = now_ms.saturating_sub(enqueued_at_ms);
    let step = aging_step_ms.max(1);
    let boost = (waited / step).min(3) as u8;
    let base_rank = tier_rank(base);
    let new_rank = match base {
        TaskPriorityTier::Scavenger | TaskPriorityTier::Batch => {
            base_rank.saturating_add(boost).min(tier_rank(TaskPriorityTier::Normal))
        }
        TaskPriorityTier::Normal => tier_rank(TaskPriorityTier::Normal),
        TaskPriorityTier::Interactive => tier_rank(TaskPriorityTier::Interactive),
    };
    rank_to_tier(new_rank)
}

/// Entry stored inside the priority + backfill queue.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueuedTaskSpec {
    pub task: TaskSpec,
    pub enqueued_at_ms: u64,
    pub estimated_duration_ms: u64,
}

/// Shadow reservation computed for the blocked head-of-queue task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeadReservation {
    pub task_id: TaskId,
    pub node_id: NodeId,
    pub reserved_start_ms: u64,
    pub resources: LedgerResources,
}

/// Decision returned by [`BackfillPlanner::plan_dispatch`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackfillDispatch {
    pub task_id: TaskId,
    pub node_id: NodeId,
    pub is_backfill: bool,
}

/// Result of a backfill planning pass over the current queue.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackfillPlan {
    pub dispatches: Vec<BackfillDispatch>,
    pub head_shadow_reservation: Option<HeadReservation>,
}

/// Priority + Aging + EASY Backfill planner.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackfillQueue {
    pub aging_step_ms: u64,
    pub tasks: Vec<QueuedTaskSpec>,
}

impl Default for BackfillQueue {
    fn default() -> Self {
        Self {
            aging_step_ms: AGING_STEP_MS,
            tasks: Vec::new(),
        }
    }
}

impl BackfillQueue {
    pub fn new(aging_step_ms: u64) -> Self {
        Self {
            aging_step_ms: aging_step_ms.max(1),
            tasks: Vec::new(),
        }
    }

    pub fn push(&mut self, item: QueuedTaskSpec) {
        self.tasks.push(item);
    }

    pub fn remove(&mut self, task_id: &TaskId) -> Option<QueuedTaskSpec> {
        let pos = self.tasks.iter().position(|t| &t.task.task_id == task_id)?;
        Some(self.tasks.remove(pos))
    }

    pub fn len(&self) -> usize {
        self.tasks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    /// Return tasks sorted by:
    /// 1. Effective priority tier (descending)
    /// 2. Optional DRF weighted share (ascending, when `drf` is `Some` for MULTIPLE mode)
    /// 3. Deadline (`Some(d)` before `None`, ascending)
    /// 4. Enqueue age (oldest first: `enqueued_at_ms` ascending)
    /// 5. Task ID (ascending, deterministic tie-break)
    pub fn ordered_indices(&self, now_ms: u64, drf: Option<&DrfTracker>) -> Vec<usize> {
        let mut indices: Vec<usize> = (0..self.tasks.len()).collect();
        indices.sort_by(|&ia, &ib| {
            let a = &self.tasks[ia];
            let b = &self.tasks[ib];
            let ta = tier_rank(effective_tier(
                a.task.priority,
                a.enqueued_at_ms,
                now_ms,
                self.aging_step_ms,
            ));
            let tb = tier_rank(effective_tier(
                b.task.priority,
                b.enqueued_at_ms,
                now_ms,
                self.aging_step_ms,
            ));

            tb.cmp(&ta)
                .then_with(|| {
                    if let Some(tracker) = drf {
                        let wa = tracker.weighted_share(&a.task.submitted_by);
                        let wb = tracker.weighted_share(&b.task.submitted_by);
                        wa.partial_cmp(&wb).unwrap_or(std::cmp::Ordering::Equal)
                    } else {
                        std::cmp::Ordering::Equal
                    }
                })
                .then_with(|| {
                    let da = a.task.policy.deadline_ms.unwrap_or(u64::MAX);
                    let db = b.task.policy.deadline_ms.unwrap_or(u64::MAX);
                    da.cmp(&db)
                })
                .then_with(|| a.enqueued_at_ms.cmp(&b.enqueued_at_ms))
                .then_with(|| a.task.task_id.0.cmp(&b.task.task_id.0))
        });
        indices
    }

    /// Plan immediate dispatches using EASY Backfill over a snapshot of
    /// `ledger` and candidate `node_ids` per task.
    ///
    /// `eligible_nodes_fn(task)` returns the ordered list of feasible `NodeId`s
    /// for `task`.
    pub fn plan_easy_backfill<F>(
        &self,
        ledger: &ResourceLedger,
        now_ms: u64,
        drf: Option<&DrfTracker>,
        mut eligible_nodes_fn: F,
    ) -> BackfillPlan
    where
        F: FnMut(&TaskSpec) -> Vec<NodeId>,
    {
        let mut plan = BackfillPlan::default();
        if self.tasks.is_empty() {
            return plan;
        }

        let order = self.ordered_indices(now_ms, drf);
        // Track shadow headroom consumption from dispatches chosen in this pass.
        let mut temp_ledger = ledger.clone();
        let mut head_reservation: Option<HeadReservation> = None;

        for (pos, &idx) in order.iter().enumerate() {
            let entry = &self.tasks[idx];
            let req = LedgerResources::from_request(&entry.task.resources);
            let candidates = eligible_nodes_fn(&entry.task);

            if candidates.is_empty() {
                continue;
            }

            // Can we start this task right now on any eligible node?
            let mut immediate_node: Option<NodeId> = None;
            for nid in &candidates {
                if let Some(avail) = temp_ledger.available_headroom(nid, now_ms) {
                    if req.fits_in(&avail) {
                        // If this is NOT the head-of-queue and head has a shadow reservation
                        // on `nid`, enforce EASY backfill condition:
                        // either finishes before head's reserved_start_ms, OR leaves
                        // enough capacity for head's reservation on `nid`.
                        if let Some(ref shadow) = head_reservation {
                            if nid == &shadow.node_id {
                                let finishes_before_head = now_ms
                                    .saturating_add(entry.estimated_duration_ms)
                                    <= shadow.reserved_start_ms;
                                let remaining_after = avail.saturating_sub(&req);
                                let usable_cap =
                                    temp_ledger.usable_capacity(nid).unwrap_or_default();
                                // Conservative check: remaining headroom still fits head's reservation
                                // (or if head is waiting on current tasks that will finish by
                                // reserved_start_ms, check that adding `req` doesn't exceed what
                                // will be free at reserved_start_ms).
                                let fits_alongside_head =
                                    shadow.resources.fits_in(&remaining_after)
                                        || (shadow.resources.saturating_add(&req).fits_in(&usable_cap)
                                            && finishes_before_head);
                                if !finishes_before_head && !fits_alongside_head {
                                    continue;
                                }
                            }
                        }

                        immediate_node = Some(nid.clone());
                        break;
                    }
                }
            }

            if let Some(nid) = immediate_node {
                if temp_ledger
                    .reserve(&nid, &entry.task.task_id, req, now_ms, 10_000)
                    .is_ok()
                {
                    plan.dispatches.push(BackfillDispatch {
                        task_id: entry.task.task_id.clone(),
                        node_id: nid,
                        is_backfill: pos > 0 && head_reservation.is_some(),
                    });
                }
            } else if head_reservation.is_none() {
                // Head of queue (or earliest unblocked task) cannot start now:
                // create its shadow reservation at its earliest feasible start.
                let mut best_shadow: Option<(u64, NodeId)> = None;
                for nid in &candidates {
                    if let Some(wait_ms) = temp_ledger.predicted_wait_ms(nid, &req, now_ms) {
                        let start_ms = now_ms.saturating_add(wait_ms);
                        let replace = match &best_shadow {
                            None => true,
                            Some((best_s, best_nid)) => {
                                start_ms < *best_s || (start_ms == *best_s && nid.0 < best_nid.0)
                            }
                        };
                        if replace {
                            best_shadow = Some((start_ms, nid.clone()));
                        }
                    }
                }
                if let Some((reserved_start_ms, node_id)) = best_shadow {
                    head_reservation = Some(HeadReservation {
                        task_id: entry.task.task_id.clone(),
                        node_id,
                        reserved_start_ms,
                        resources: req,
                    });
                }
            }
        }

        // Record per-node shadow count sanity (already enforced above)
        let _ = BTreeMap::<String, u64>::new();
        plan.head_shadow_reservation = head_reservation;
        plan
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1024 * 1024 * 1024;

    fn make_task(id: &str, tier: TaskPriorityTier, cpu: f32, enqueued_ms: u64, dur_ms: u64) -> QueuedTaskSpec {
        let mut t = TaskSpec {
            task_id: TaskId(id.into()),
            priority: tier,
            ..Default::default()
        };
        t.resources.cpu_cores = cpu;
        t.resources.mem_bytes = GIB;
        t.resources.wall_hint_ms = dur_ms;
        QueuedTaskSpec {
            task: t,
            enqueued_at_ms: enqueued_ms,
            estimated_duration_ms: dur_ms,
        }
    }

    #[test]
    fn aging_boosts_batch_and_scavenger_up_to_normal() {
        assert_eq!(
            effective_tier(TaskPriorityTier::Scavenger, 0, 0, AGING_STEP_MS),
            TaskPriorityTier::Scavenger
        );
        assert_eq!(
            effective_tier(TaskPriorityTier::Scavenger, 0, 60_000, AGING_STEP_MS),
            TaskPriorityTier::Batch
        );
        assert_eq!(
            effective_tier(TaskPriorityTier::Scavenger, 0, 120_000, AGING_STEP_MS),
            TaskPriorityTier::Normal
        );
        // Capped at Normal
        assert_eq!(
            effective_tier(TaskPriorityTier::Batch, 0, 600_000, AGING_STEP_MS),
            TaskPriorityTier::Normal
        );
    }

    #[test]
    fn easy_backfill_allows_short_task_without_delaying_wide_head() {
        let mut ledger = ResourceLedger::new();
        let n1 = NodeId("n1".into());
        ledger.upsert_node(
            &n1,
            LedgerResources {
                cpu_millis: 8_000,
                mem_bytes: 16 * GIB,
                commit_bytes: 16 * GIB,
                vram_bytes: 0,
                disk_bytes: 100 * GIB,
            },
        );
        // Occupy 4 cores until t = 20_000 ms
        let r_run = ledger
            .reserve(
                &n1,
                &TaskId("running".into()),
                LedgerResources {
                    cpu_millis: 4_000,
                    mem_bytes: 4 * GIB,
                    commit_bytes: 4 * GIB,
                    vram_bytes: 0,
                    disk_bytes: 0,
                },
                0,
                10_000,
            )
            .unwrap();
        ledger.confirm(r_run.reservation_id, "l_run", 0, 60_000, 20_000).unwrap();

        let mut q = BackfillQueue::default();
        // Head needs 6 cores (blocked until t=20_000)
        q.push(make_task("head-wide", TaskPriorityTier::Normal, 6.0, 100, 10_000));
        // Short backfill needs 2 cores, finishes in 5_000 ms (before t=20_000)
        q.push(make_task("short-bf", TaskPriorityTier::Batch, 2.0, 200, 5_000));
        // Long task needs 2 cores, finishes at t=30_000 (past head start 20_000)
        q.push(make_task("long-no-bf", TaskPriorityTier::Batch, 2.0, 300, 30_000));

        let plan = q.plan_easy_backfill(&ledger, 1_000, None, |_| vec![n1.clone()]);
        assert!(plan.head_shadow_reservation.is_some());
        assert_eq!(plan.dispatches.len(), 1);
        assert_eq!(plan.dispatches[0].task_id, TaskId("short-bf".into()));
        assert!(plan.dispatches[0].is_backfill);
    }
}
