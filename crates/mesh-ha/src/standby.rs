//! 2-Node Primary + Warm Standby Failover & Worker Lease Reconciliation (Section 15.2).
//!
//! When a cluster has only 2 nodes, Raft provides no fault tolerance; Mesh-Compute
//! uses a primary + warm standby lease with automatic or manual promotion and
//! rebuilds the coordinator ledger from active workers' lease reports without
//! double-committing any task.

use std::collections::{BTreeMap, BTreeSet};

use mesh_algorithms::ledger::{LedgerResources, ResourceLedger, WorkerTaskReport};
use mesh_types::{NodeId, TaskId};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Role of a node in 2-node HA mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StandbyRole {
    Primary,
    WarmStandby,
}

/// Active coordinator authority lease with monotonic epoch & fencing token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoordinatorAuthorityLease {
    pub holder: NodeId,
    pub epoch: u64,
    pub fencing_token_floor: u64,
    pub renewed_at_ms: u64,
    pub expires_at_ms: u64,
}

/// Errors returned by 2-node standby failover management.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum StandbyError {
    #[error("primary lease is still valid until {expires_at_ms} ms (now {now_ms} ms)")]
    PrimaryLeaseStillActive { now_ms: u64, expires_at_ms: u64 },
    #[error("caller {0} is not the current primary holder")]
    NotPrimary(String),
    #[error("stale epoch {got} < current {current}")]
    StaleEpoch { got: u64, current: u64 },
}

/// Manages 2-node primary + warm standby lease lifecycle and promotion.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StandbyFailoverManager {
    pub primary_id: NodeId,
    pub standby_id: NodeId,
    pub lease_ttl_ms: u64,
    pub lease: CoordinatorAuthorityLease,
    pub role_history: Vec<(u64, NodeId, String)>,
}

impl StandbyFailoverManager {
    pub fn new(
        primary_id: NodeId,
        standby_id: NodeId,
        lease_ttl_ms: u64,
        now_ms: u64,
    ) -> Self {
        let ttl = lease_ttl_ms.max(1_000);
        let lease = CoordinatorAuthorityLease {
            holder: primary_id.clone(),
            epoch: 1,
            fencing_token_floor: 1,
            renewed_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add(ttl),
        };
        Self {
            primary_id: primary_id.clone(),
            standby_id,
            lease_ttl_ms: ttl,
            lease,
            role_history: vec![(now_ms, primary_id, "initial primary".into())],
        }
    }

    pub fn role_of(&self, node_id: &NodeId) -> StandbyRole {
        if node_id == &self.lease.holder {
            StandbyRole::Primary
        } else {
            StandbyRole::WarmStandby
        }
    }

    /// Renew the primary coordinator's authority lease.
    pub fn renew_primary(
        &mut self,
        caller: &NodeId,
        epoch: u64,
        now_ms: u64,
    ) -> Result<CoordinatorAuthorityLease, StandbyError> {
        if caller != &self.lease.holder {
            return Err(StandbyError::NotPrimary(caller.0.clone()));
        }
        if epoch < self.lease.epoch {
            return Err(StandbyError::StaleEpoch {
                got: epoch,
                current: self.lease.epoch,
            });
        }
        self.lease.renewed_at_ms = now_ms;
        self.lease.expires_at_ms = now_ms.saturating_add(self.lease_ttl_ms);
        Ok(self.lease.clone())
    }

    /// Automatic failover: promote warm standby if the primary lease has expired.
    pub fn try_auto_promote(
        &mut self,
        now_ms: u64,
        current_max_fencing_token: u64,
    ) -> Result<CoordinatorAuthorityLease, StandbyError> {
        if now_ms < self.lease.expires_at_ms {
            return Err(StandbyError::PrimaryLeaseStillActive {
                now_ms,
                expires_at_ms: self.lease.expires_at_ms,
            });
        }
        Ok(self.promote_to_standby(now_ms, current_max_fencing_token, "primary lease expired"))
    }

    /// Manual promotion (e.g., user-initiated graceful handoff or planned maintenance).
    pub fn manual_promote(
        &mut self,
        now_ms: u64,
        current_max_fencing_token: u64,
        reason: impl Into<String>,
    ) -> CoordinatorAuthorityLease {
        self.promote_to_standby(now_ms, current_max_fencing_token, reason)
    }

    fn promote_to_standby(
        &mut self,
        now_ms: u64,
        current_max_fencing_token: u64,
        reason: impl Into<String>,
    ) -> CoordinatorAuthorityLease {
        let old_primary = self.primary_id.clone();
        let new_primary = self.standby_id.clone();
        self.primary_id = new_primary.clone();
        self.standby_id = old_primary;

        let next_epoch = self.lease.epoch.saturating_add(1);
        let next_floor = self
            .lease
            .fencing_token_floor
            .max(current_max_fencing_token)
            .saturating_add(1);

        self.lease = CoordinatorAuthorityLease {
            holder: new_primary.clone(),
            epoch: next_epoch,
            fencing_token_floor: next_floor,
            renewed_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add(self.lease_ttl_ms),
        };
        self.role_history.push((now_ms, new_primary, reason.into()));
        self.lease.clone()
    }
}

/// Snapshot reported by an active worker during coordinator restart / failover.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerLeaseSnapshot {
    pub node_id: NodeId,
    pub usable_capacity: LedgerResources,
    pub active_tasks: Vec<WorkerTaskReport>,
}

/// Directive to terminate an orphan/duplicate task with a stale fencing token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrphanKillDirective {
    pub node_id: NodeId,
    pub task_id: TaskId,
    pub stale_fencing_token: u64,
    pub winning_fencing_token: u64,
}

/// Result of rebuilding coordinator state from active workers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReconciliationReport {
    pub ledger: ResourceLedger,
    pub recovered_tasks: BTreeSet<String>,
    pub missing_tasks_to_requeue: Vec<TaskId>,
    pub orphan_kill_directives: Vec<OrphanKillDirective>,
    pub next_fencing_token_floor: u64,
}

/// Rebuild the coordinator [`ResourceLedger`] from active workers' running-task
/// reports after failover or restart (Section 15.2).
///
/// Guarantees:
/// - No task is double-committed across two workers: if two workers report the
///   same `task_id` (e.g. after a network partition), the highest `fencing_token`
///   wins and the lower-token replica receives an [`OrphanKillDirective`].
/// - Tasks that were previously known to be running (`previously_running_tasks`)
///   but are absent from all worker reports are listed in
///   `missing_tasks_to_requeue`.
/// - The ledger's monotonic fencing token floor is raised above every observed
///   token (`min_token_floor.max(max_observed_token + 1)`).
pub fn reconcile_from_workers(
    worker_snapshots: &[WorkerLeaseSnapshot],
    previously_running_tasks: &[TaskId],
    min_token_floor: u64,
    now_ms: u64,
) -> ReconciliationReport {
    let mut ledger = ResourceLedger::new();
    ledger.advance_fencing_token_floor(min_token_floor);

    // First pass: find the winning (highest fencing_token, deterministic node_id tie-break)
    // worker for each reported task_id so no task can ever be double-committed.
    let mut best_owner: BTreeMap<String, (u64, String)> = BTreeMap::new();
    let mut max_seen_token = min_token_floor;

    for ws in worker_snapshots {
        ledger.upsert_node(&ws.node_id, ws.usable_capacity);
        for t in &ws.active_tasks {
            if t.lease_expires_ms <= now_ms {
                continue;
            }
            max_seen_token = max_seen_token.max(t.fencing_token);
            let entry = best_owner
                .entry(t.task_id.0.clone())
                .or_insert_with(|| (t.fencing_token, ws.node_id.0.clone()));
            if t.fencing_token > entry.0
                || (t.fencing_token == entry.0 && ws.node_id.0 < entry.1)
            {
                *entry = (t.fencing_token, ws.node_id.0.clone());
            }
        }
    }

    // Second pass: reconcile each worker keeping only winning active tasks; emit
    // orphan kill directives for duplicate/stale tokens.
    let mut orphan_kill_directives = Vec::new();
    let mut recovered_tasks = BTreeSet::new();

    for ws in worker_snapshots {
        let mut accepted = Vec::new();
        for t in &ws.active_tasks {
            if t.lease_expires_ms <= now_ms {
                continue;
            }
            if let Some((win_tok, win_node)) = best_owner.get(&t.task_id.0) {
                if &ws.node_id.0 == win_node && t.fencing_token == *win_tok {
                    // Deduplicate if the same worker accidentally reported the same task twice
                    if !accepted.iter().any(|x: &WorkerTaskReport| x.task_id == t.task_id) {
                        accepted.push(t.clone());
                        recovered_tasks.insert(t.task_id.0.clone());
                    }
                } else {
                    orphan_kill_directives.push(OrphanKillDirective {
                        node_id: ws.node_id.clone(),
                        task_id: t.task_id.clone(),
                        stale_fencing_token: t.fencing_token,
                        winning_fencing_token: *win_tok,
                    });
                }
            }
        }
        ledger.reconcile_worker(&ws.node_id, &accepted, now_ms);
    }

    let next_floor = max_seen_token.saturating_add(1);
    ledger.advance_fencing_token_floor(next_floor);

    let missing_tasks_to_requeue: Vec<TaskId> = previously_running_tasks
        .iter()
        .filter(|tid| !recovered_tasks.contains(&tid.0))
        .cloned()
        .collect();

    ReconciliationReport {
        ledger,
        recovered_tasks,
        missing_tasks_to_requeue,
        orphan_kill_directives,
        next_fencing_token_floor: next_floor,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1024 * 1024 * 1024;

    fn cap() -> LedgerResources {
        LedgerResources {
            cpu_millis: 8_000,
            mem_bytes: 16 * GIB,
            commit_bytes: 16 * GIB,
            vram_bytes: 0,
            disk_bytes: 100 * GIB,
        }
    }

    fn req() -> LedgerResources {
        LedgerResources {
            cpu_millis: 2_000,
            mem_bytes: 4 * GIB,
            commit_bytes: 4 * GIB,
            vram_bytes: 0,
            disk_bytes: 5 * GIB,
        }
    }

    #[test]
    fn standby_auto_promotes_only_after_lease_expiry() {
        let mut mgr = StandbyFailoverManager::new(
            NodeId("node-a".into()),
            NodeId("node-b".into()),
            15_000,
            1_000,
        );
        assert_eq!(mgr.role_of(&NodeId("node-a".into())), StandbyRole::Primary);
        assert_eq!(mgr.role_of(&NodeId("node-b".into())), StandbyRole::WarmStandby);

        // Cannot auto-promote while primary lease is still active
        assert!(matches!(
            mgr.try_auto_promote(10_000, 5),
            Err(StandbyError::PrimaryLeaseStillActive { .. })
        ));

        // After expiry (16_000 ms), standby promotes with bumped epoch & fencing floor
        let new_lease = mgr.try_auto_promote(16_000, 5).expect("promote");
        assert_eq!(new_lease.holder, NodeId("node-b".into()));
        assert_eq!(new_lease.epoch, 2);
        assert!(new_lease.fencing_token_floor >= 6);
        assert_eq!(mgr.role_of(&NodeId("node-b".into())), StandbyRole::Primary);
    }

    #[test]
    fn reconcile_from_workers_deduplicates_split_brain_and_rebuilds_ledger() {
        let w1 = NodeId("w1".into());
        let w2 = NodeId("w2".into());

        let snapshots = vec![
            WorkerLeaseSnapshot {
                node_id: w1.clone(),
                usable_capacity: cap(),
                active_tasks: vec![
                    WorkerTaskReport {
                        task_id: TaskId("t1".into()),
                        lease_id: "l1-old".into(),
                        fencing_token: 3, // stale zombie from before partition
                        resources: req(),
                        started_at_ms: 1_000,
                        predicted_finish_ms: 20_000,
                        lease_expires_ms: 30_000,
                    },
                    WorkerTaskReport {
                        task_id: TaskId("t2".into()),
                        lease_id: "l2".into(),
                        fencing_token: 4,
                        resources: req(),
                        started_at_ms: 2_000,
                        predicted_finish_ms: 25_000,
                        lease_expires_ms: 30_000,
                    },
                ],
            },
            WorkerLeaseSnapshot {
                node_id: w2.clone(),
                usable_capacity: cap(),
                active_tasks: vec![WorkerTaskReport {
                    task_id: TaskId("t1".into()),
                    lease_id: "l1-new".into(),
                    fencing_token: 7, // newer fencing token wins!
                    resources: req(),
                    started_at_ms: 5_000,
                    predicted_finish_ms: 25_000,
                    lease_expires_ms: 30_000,
                }],
            },
        ];

        let prev = vec![
            TaskId("t1".into()),
            TaskId("t2".into()),
            TaskId("t3-lost".into()),
        ];

        let report = reconcile_from_workers(&snapshots, &prev, 1, 10_000);
        // Only t1 (on w2) and t2 (on w1) -> exactly 2 active leases, zero double-commit
        assert_eq!(report.ledger.all_active_leases().len(), 2);
        assert_eq!(report.orphan_kill_directives.len(), 1);
        assert_eq!(report.orphan_kill_directives[0].node_id, w1);
        assert_eq!(report.orphan_kill_directives[0].task_id, TaskId("t1".into()));
        assert_eq!(report.orphan_kill_directives[0].stale_fencing_token, 3);
        assert_eq!(report.missing_tasks_to_requeue, vec![TaskId("t3-lost".into())]);
        assert!(report.next_fencing_token_floor >= 8);
    }
}
