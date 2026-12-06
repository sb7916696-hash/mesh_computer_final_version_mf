//! Gang Scheduling and A2 Chunk / Straggler Mitigation (Section 10.9).
//!
//! - Gang scheduling: all-or-nothing reservation across multiple nodes with a
//!   10 s timeout; partial failure releases all reservations made so far.
//! - Chunk scheduling (A2): LPT (Longest-Processing-Time-First) ordering,
//!   speed-scaled chunk sizing, and speculative duplicate launch when idle
//!   workers exist and a chunk's predicted remaining time > 2x median.

use mesh_types::{NodeId, TaskId, V2Lease};
use serde::{Deserialize, Serialize};

use crate::ledger::{LedgerResources, Reservation, ResourceLedger, DEFAULT_LEASE_TTL_MS, DEFAULT_RESERVATION_TTL_MS};

/// A single member requirement inside a multi-node gang request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GangMemberRequest {
    pub member_task_id: TaskId,
    pub candidate_nodes: Vec<NodeId>,
    pub resources: LedgerResources,
    pub predicted_duration_ms: u64,
}

/// Outcome of an all-or-nothing gang reservation + confirm pass.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum GangPlacement {
    Granted {
        leases: Vec<V2Lease>,
    },
    FailedAndRolledBack {
        failed_member: TaskId,
        reason: String,
    },
}

/// Attempt all-or-nothing gang scheduling across `members` (Section 10.9).
///
/// Each member reserves on its first feasible candidate node with `10 s` TTL
/// and calls `confirm_fn`. If any member cannot reserve or confirm, every
/// reservation acquired earlier in this gang call is immediately released!
pub fn schedule_gang<F>(
    ledger: &mut ResourceLedger,
    members: &[GangMemberRequest],
    now_ms: u64,
    mut confirm_fn: F,
) -> GangPlacement
where
    F: FnMut(&NodeId, &TaskId, u64) -> bool,
{
    if members.is_empty() {
        return GangPlacement::Granted { leases: Vec::new() };
    }

    let mut reserved: Vec<(Reservation, u64)> = Vec::with_capacity(members.len());

    for member in members {
        let mut placed = false;
        for nid in &member.candidate_nodes {
            if let Ok(res) = ledger.reserve(
                nid,
                &member.member_task_id,
                member.resources,
                now_ms,
                DEFAULT_RESERVATION_TTL_MS,
            ) {
                if confirm_fn(nid, &member.member_task_id, res.reservation_id) {
                    reserved.push((res, member.predicted_duration_ms));
                    placed = true;
                    break;
                }
                ledger.release_reservation(res.reservation_id);
            }
        }

        if !placed {
            // Rollback all reservations acquired so far in this gang.
            for (res, _) in reserved {
                ledger.release_reservation(res.reservation_id);
            }
            return GangPlacement::FailedAndRolledBack {
                failed_member: member.member_task_id.clone(),
                reason: "unable to reserve and confirm all gang members atomically".to_string(),
            };
        }
    }

    // All members reserved and confirmed: promote all to active leases.
    let mut leases = Vec::with_capacity(reserved.len());
    for (idx, (res, dur_ms)) in reserved.iter().enumerate() {
        let lease_id = format!("gang-{}-{}-{}", res.task_id.0, now_ms, idx);
        match ledger.confirm(
            res.reservation_id,
            lease_id,
            now_ms,
            DEFAULT_LEASE_TTL_MS,
            now_ms.saturating_add(*dur_ms),
        ) {
            Ok(lease) => leases.push(lease),
            Err(e) => {
                // Rollback already-promoted leases + remaining reservations.
                for l in &leases {
                    ledger.release_task(&l.task_id);
                }
                for (rem_res, _) in &reserved[idx..] {
                    ledger.release_reservation(rem_res.reservation_id);
                }
                return GangPlacement::FailedAndRolledBack {
                    failed_member: res.task_id.clone(),
                    reason: format!("confirm failed during gang commit: {e}"),
                };
            }
        }
    }

    GangPlacement::Granted { leases }
}

/// Pending chunk descriptor for A2 LPT ordering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingChunk {
    pub chunk_id: String,
    pub estimated_work_ms: u64,
}

/// Active in-flight chunk state used for straggler detection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InFlightChunk {
    pub chunk_id: String,
    pub worker_node_id: NodeId,
    pub started_at_ms: u64,
    pub estimated_remaining_ms: u64,
    pub speculative_duplicates: u32,
}

/// Speculative duplicate launch recommendation for a straggling chunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeculativeDuplicate {
    pub chunk_id: String,
    pub target_node_id: NodeId,
    pub estimated_remaining_ms: u64,
    pub median_ms: u64,
}

/// Order pending chunks Longest-Processing-Time-First (LPT) (Section 10.9).
pub fn order_chunks_lpt(chunks: &mut [PendingChunk]) {
    chunks.sort_by(|a, b| {
        b.estimated_work_ms
            .cmp(&a.estimated_work_ms)
            .then_with(|| a.chunk_id.cmp(&b.chunk_id))
    });
}

/// Compute speed-scaled chunk work units (clamped to `[min_ms, target_max_ms]`,
/// default target 30–120 s, min 10 s per Appendix A).
pub fn size_chunk_for_worker(
    base_unit_ms: u64,
    worker_speed_factor: f64,
    min_chunk_ms: u64,
    target_chunk_ms: u64,
) -> u64 {
    let speed = if worker_speed_factor.is_finite() && worker_speed_factor > 0.05 {
        worker_speed_factor
    } else {
        1.0
    };
    let scaled = ((target_chunk_ms as f64) * speed).round() as u64;
    scaled.max(min_chunk_ms).max(base_unit_ms.min(min_chunk_ms))
}

/// Compute median of completed chunk durations (`None` if empty).
pub fn median_duration_ms(completed_ms: &[u64]) -> Option<u64> {
    if completed_ms.is_empty() {
        return None;
    }
    let mut sorted = completed_ms.to_vec();
    sorted.sort_unstable();
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        Some(sorted[mid])
    } else {
        Some((sorted[mid - 1].saturating_add(sorted[mid])) / 2)
    }
}

/// Detect stragglers: when idle workers exist and an active chunk's expected
/// remaining time exceeds `2x` the median completed chunk duration (and has
/// `speculative_duplicates == 0`), recommend one speculative duplicate.
pub fn find_straggler_duplicates(
    in_flight: &[InFlightChunk],
    completed_durations_ms: &[u64],
    idle_workers: &[NodeId],
) -> Vec<SpeculativeDuplicate> {
    let Some(median_ms) = median_duration_ms(completed_durations_ms) else {
        return Vec::new();
    };
    if idle_workers.is_empty() || median_ms == 0 {
        return Vec::new();
    }

    let threshold = median_ms.saturating_mul(2);
    let mut candidates: Vec<&InFlightChunk> = in_flight
        .iter()
        .filter(|c| c.speculative_duplicates == 0 && c.estimated_remaining_ms > threshold)
        .collect();
    candidates.sort_by(|a, b| {
        b.estimated_remaining_ms
            .cmp(&a.estimated_remaining_ms)
            .then_with(|| a.chunk_id.cmp(&b.chunk_id))
    });

    let mut out = Vec::new();
    let mut idle_idx = 0usize;
    for chunk in candidates {
        // Pick an idle worker different from the original worker if possible.
        while idle_idx < idle_workers.len() && idle_workers[idle_idx] == chunk.worker_node_id {
            idle_idx += 1;
        }
        if idle_idx >= idle_workers.len() {
            break;
        }
        out.push(SpeculativeDuplicate {
            chunk_id: chunk.chunk_id.clone(),
            target_node_id: idle_workers[idle_idx].clone(),
            estimated_remaining_ms: chunk.estimated_remaining_ms,
            median_ms,
        });
        idle_idx += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1024 * 1024 * 1024;

    fn res(cpu: u64, vram_gb: u64) -> LedgerResources {
        LedgerResources {
            cpu_millis: cpu,
            mem_bytes: 2 * GIB,
            commit_bytes: 2 * GIB,
            vram_bytes: vram_gb * GIB,
            disk_bytes: 2 * GIB,
        }
    }

    #[test]
    fn gang_rollback_leaves_zero_partial_reservations() {
        let mut ledger = ResourceLedger::new();
        let n1 = NodeId("n1".into());
        let n2 = NodeId("n2".into());
        ledger.upsert_node(&n1, res(4000, 8));
        ledger.upsert_node(&n2, res(4000, 4)); // n2 only has 4 GiB VRAM

        let members = vec![
            GangMemberRequest {
                member_task_id: TaskId("shard-0".into()),
                candidate_nodes: vec![n1.clone()],
                resources: res(2000, 6),
                predicted_duration_ms: 10_000,
            },
            GangMemberRequest {
                member_task_id: TaskId("shard-1".into()),
                candidate_nodes: vec![n2.clone()],
                resources: res(2000, 6), // Fails on n2!
                predicted_duration_ms: 10_000,
            },
        ];

        let outcome = schedule_gang(&mut ledger, &members, 1000, |_, _, _| true);
        assert!(matches!(outcome, GangPlacement::FailedAndRolledBack { .. }));
        // n1 must be completely free again!
        assert_eq!(ledger.available_headroom(&n1, 1000).unwrap().vram_bytes, 8 * GIB);
        assert!(ledger.all_active_leases().is_empty());
    }

    #[test]
    fn straggler_duplicate_triggers_above_2x_median() {
        let completed = vec![10_000, 12_000, 11_000]; // median = 11_000
        let in_flight = vec![
            InFlightChunk {
                chunk_id: "c1".into(),
                worker_node_id: NodeId("w1".into()),
                started_at_ms: 0,
                estimated_remaining_ms: 15_000, // <= 22_000
                speculative_duplicates: 0,
            },
            InFlightChunk {
                chunk_id: "c2".into(),
                worker_node_id: NodeId("w2".into()),
                started_at_ms: 0,
                estimated_remaining_ms: 30_000, // > 22_000
                speculative_duplicates: 0,
            },
        ];
        let dups = find_straggler_duplicates(&in_flight, &completed, &[NodeId("w3".into())]);
        assert_eq!(dups.len(), 1);
        assert_eq!(dups[0].chunk_id, "c2");
        assert_eq!(dups[0].target_node_id, NodeId("w3".into()));
    }
}
