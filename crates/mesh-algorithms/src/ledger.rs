//! Coordinator Resource Ledger (Section 10.2 & 10.5).
//!
//! Tracks per-node usable capacity, active leases, and tentative 10 s
//! reservations across CPU, RAM, commit, VRAM, and disk. Enforces:
//! - Zero over-commit in any resource dimension.
//! - A task is never granted/reserved on two nodes simultaneously.
//! - Worker reconciliation (worker is source of truth; no double-commit).

use std::collections::BTreeMap;

use mesh_types::{LeaseId, NodeAd, NodeId, ResourceRequest, TaskId, V2Lease};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Default tentative reservation TTL (10 s, Section 10.5 & Appendix A).
pub const DEFAULT_RESERVATION_TTL_MS: u64 = 10_000;

/// Default lease TTL (15 s, Section 10.10 & Appendix A).
pub const DEFAULT_LEASE_TTL_MS: u64 = 15_000;

/// Multi-dimensional resource capacity/request tracked by the ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LedgerResources {
    pub cpu_millis: u64,
    pub mem_bytes: u64,
    pub commit_bytes: u64,
    pub vram_bytes: u64,
    pub disk_bytes: u64,
}

impl LedgerResources {
    pub fn from_request(req: &ResourceRequest) -> Self {
        Self {
            cpu_millis: (req.cpu_cores.max(0.0) * 1000.0).round() as u64,
            mem_bytes: req.mem_bytes,
            commit_bytes: req.commit_bytes,
            vram_bytes: req.vram_bytes,
            disk_bytes: req.disk_bytes,
        }
    }

    pub fn from_node_ad_usable(ad: &NodeAd) -> Self {
        let busy_cap = ad.reserves.cpu_busy_threshold_percent.clamp(0.0, 100.0);
        let free_pct = (busy_cap - ad.cpu.utility_percent.clamp(0.0, 100.0)).max(0.0);
        let cpu_millis = ((ad.cpu.logical_cores as f64) * (free_pct as f64 / 100.0) * 1000.0)
            .round()
            .max(0.0) as u64;

        let mem_bytes = ad
            .mem
            .available_bytes
            .saturating_sub(ad.reserves.reserve_memory_bytes);

        let commit_bytes = if ad.mem.commit_limit_bytes > 0 {
            ad.mem
                .commit_limit_bytes
                .saturating_sub(ad.mem.commit_used_bytes)
        } else {
            mem_bytes
        };

        let vram_bytes = ad
            .gpus
            .iter()
            .map(|g| {
                g.vram_total_bytes
                    .saturating_sub(g.vram_used_bytes)
                    .saturating_sub(ad.reserves.reserve_vram_bytes)
            })
            .max()
            .unwrap_or(0);

        Self {
            cpu_millis,
            mem_bytes,
            commit_bytes,
            vram_bytes,
            disk_bytes: ad.disk.cas_free_bytes,
        }
    }

    pub fn fits_in(&self, capacity: &Self) -> bool {
        self.cpu_millis <= capacity.cpu_millis
            && self.mem_bytes <= capacity.mem_bytes
            && self.commit_bytes <= capacity.commit_bytes
            && self.vram_bytes <= capacity.vram_bytes
            && self.disk_bytes <= capacity.disk_bytes
    }

    pub fn saturating_add(&self, other: &Self) -> Self {
        Self {
            cpu_millis: self.cpu_millis.saturating_add(other.cpu_millis),
            mem_bytes: self.mem_bytes.saturating_add(other.mem_bytes),
            commit_bytes: self.commit_bytes.saturating_add(other.commit_bytes),
            vram_bytes: self.vram_bytes.saturating_add(other.vram_bytes),
            disk_bytes: self.disk_bytes.saturating_add(other.disk_bytes),
        }
    }

    pub fn saturating_sub(&self, other: &Self) -> Self {
        Self {
            cpu_millis: self.cpu_millis.saturating_sub(other.cpu_millis),
            mem_bytes: self.mem_bytes.saturating_sub(other.mem_bytes),
            commit_bytes: self.commit_bytes.saturating_sub(other.commit_bytes),
            vram_bytes: self.vram_bytes.saturating_sub(other.vram_bytes),
            disk_bytes: self.disk_bytes.saturating_sub(other.disk_bytes),
        }
    }
}

/// Tentative reservation before worker confirmation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reservation {
    pub reservation_id: u64,
    pub task_id: TaskId,
    pub node_id: NodeId,
    pub resources: LedgerResources,
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
}

/// Confirmed lease entry held inside the coordinator ledger.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveLeaseEntry {
    pub lease: V2Lease,
    pub resources: LedgerResources,
    pub started_at_ms: u64,
    pub predicted_finish_ms: u64,
}

/// Worker heartbeat report used to reconcile the coordinator ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerTaskReport {
    pub task_id: TaskId,
    pub lease_id: LeaseId,
    pub fencing_token: u64,
    pub resources: LedgerResources,
    pub started_at_ms: u64,
    pub predicted_finish_ms: u64,
    pub lease_expires_ms: u64,
}

/// Summary of differences detected during worker reconciliation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconcileSummary {
    pub adopted_from_worker: Vec<TaskId>,
    pub dropped_stale_coordinator_leases: Vec<TaskId>,
    pub dropped_duplicate_lower_token: Vec<TaskId>,
}

#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum LedgerError {
    #[error("unknown node: {0}")]
    UnknownNode(String),
    #[error("insufficient capacity on node {0}")]
    InsufficientCapacity(String),
    #[error("task {0} already holds an active reservation or lease")]
    TaskAlreadyAllocated(String),
    #[error("reservation {0} not found or expired")]
    InvalidReservation(u64),
    #[error("lease {0} not found or fencing token mismatch")]
    InvalidLease(String),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct NodeLedgerEntry {
    usable_capacity: LedgerResources,
    reservations: BTreeMap<u64, Reservation>,
    active_leases: BTreeMap<String, ActiveLeaseEntry>,
}

impl NodeLedgerEntry {
    fn committed(&self) -> LedgerResources {
        let mut total = LedgerResources::default();
        for r in self.reservations.values() {
            total = total.saturating_add(&r.resources);
        }
        for l in self.active_leases.values() {
            total = total.saturating_add(&l.resources);
        }
        total
    }
}

/// Coordinator resource ledger tracking all nodes' tentative reservations and
/// confirmed task leases.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ResourceLedger {
    nodes: BTreeMap<String, NodeLedgerEntry>,
    next_reservation_id: u64,
    next_fencing_token: u64,
}

impl ResourceLedger {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a node or refresh its usable capacity snapshot.
    pub fn upsert_node(&mut self, node_id: &NodeId, usable_capacity: LedgerResources) {
        let entry = self.nodes.entry(node_id.0.clone()).or_default();
        entry.usable_capacity = usable_capacity;
    }

    /// Update usable capacity directly from a `NodeAd`.
    pub fn upsert_from_ad(&mut self, ad: &NodeAd) {
        self.upsert_node(&ad.node_id, LedgerResources::from_node_ad_usable(ad));
    }

    /// Remove a node from the ledger.
    pub fn remove_node(&mut self, node_id: &NodeId) {
        self.nodes.remove(&node_id.0);
    }

    /// Purge expired tentative reservations and expired leases at `now_ms`.
    /// Returns the `TaskId`s whose allocations expired.
    pub fn expire_stale(&mut self, now_ms: u64) -> Vec<TaskId> {
        let mut expired_tasks = Vec::new();
        for node in self.nodes.values_mut() {
            let expired_res_ids: Vec<u64> = node
                .reservations
                .iter()
                .filter(|(_, r)| r.expires_at_ms <= now_ms)
                .map(|(id, _)| *id)
                .collect();
            for id in expired_res_ids {
                if let Some(r) = node.reservations.remove(&id) {
                    expired_tasks.push(r.task_id);
                }
            }

            let expired_lease_ids: Vec<String> = node
                .active_leases
                .iter()
                .filter(|(_, l)| l.lease.expires_ms <= now_ms)
                .map(|(id, _)| id.clone())
                .collect();
            for id in expired_lease_ids {
                if let Some(l) = node.active_leases.remove(&id) {
                    expired_tasks.push(l.lease.task_id);
                }
            }
        }
        expired_tasks
    }

    /// Check whether `task_id` currently has an unexpired reservation or active lease on any node.
    pub fn task_allocation_node(&self, task_id: &TaskId, now_ms: u64) -> Option<NodeId> {
        for (nid, node) in &self.nodes {
            if node
                .reservations
                .values()
                .any(|r| &r.task_id == task_id && r.expires_at_ms > now_ms)
            {
                return Some(NodeId(nid.clone()));
            }
            if node
                .active_leases
                .values()
                .any(|l| &l.lease.task_id == task_id && l.lease.expires_ms > now_ms)
            {
                return Some(NodeId(nid.clone()));
            }
        }
        None
    }

    /// Compute currently available headroom on `node_id` (`usable_capacity - committed`).
    pub fn available_headroom(&self, node_id: &NodeId, now_ms: u64) -> Option<LedgerResources> {
        let node = self.nodes.get(&node_id.0)?;
        let mut committed = LedgerResources::default();
        for r in node.reservations.values() {
            if r.expires_at_ms > now_ms {
                committed = committed.saturating_add(&r.resources);
            }
        }
        for l in node.active_leases.values() {
            if l.lease.expires_ms > now_ms {
                committed = committed.saturating_add(&l.resources);
            }
        }
        Some(node.usable_capacity.saturating_sub(&committed))
    }

    /// Compute currently committed resources on `node_id` (active leases + unexpired reservations).
    pub fn committed_resources(&self, node_id: &NodeId, now_ms: u64) -> Option<LedgerResources> {
        let node = self.nodes.get(&node_id.0)?;
        let mut committed = LedgerResources::default();
        for r in node.reservations.values() {
            if r.expires_at_ms > now_ms {
                committed = committed.saturating_add(&r.resources);
            }
        }
        for l in node.active_leases.values() {
            if l.lease.expires_ms > now_ms {
                committed = committed.saturating_add(&l.resources);
            }
        }
        Some(committed)
    }

    /// Usable capacity recorded for `node_id`.
    pub fn usable_capacity(&self, node_id: &NodeId) -> Option<LedgerResources> {
        self.nodes.get(&node_id.0).map(|n| n.usable_capacity)
    }

    /// Create a tentative reservation on `node_id` with TTL `ttl_ms`.
    pub fn reserve(
        &mut self,
        node_id: &NodeId,
        task_id: &TaskId,
        resources: LedgerResources,
        now_ms: u64,
        ttl_ms: u64,
    ) -> Result<Reservation, LedgerError> {
        self.expire_stale(now_ms);

        if self.task_allocation_node(task_id, now_ms).is_some() {
            return Err(LedgerError::TaskAlreadyAllocated(task_id.0.clone()));
        }

        let node = self
            .nodes
            .get(&node_id.0)
            .ok_or_else(|| LedgerError::UnknownNode(node_id.0.clone()))?;

        let committed = node.committed();
        let after = committed.saturating_add(&resources);
        if !after.fits_in(&node.usable_capacity) {
            return Err(LedgerError::InsufficientCapacity(node_id.0.clone()));
        }

        self.next_reservation_id = self.next_reservation_id.saturating_add(1);
        let res_id = self.next_reservation_id;
        let reservation = Reservation {
            reservation_id: res_id,
            task_id: task_id.clone(),
            node_id: node_id.clone(),
            resources,
            created_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add(ttl_ms.max(1)),
        };

        if let Some(node_mut) = self.nodes.get_mut(&node_id.0) {
            node_mut.reservations.insert(res_id, reservation.clone());
        }
        Ok(reservation)
    }

    /// Confirm a tentative reservation and promote it to an active lease with a
    /// monotonic fencing token.
    pub fn confirm(
        &mut self,
        reservation_id: u64,
        lease_id: impl Into<String>,
        now_ms: u64,
        lease_ttl_ms: u64,
        predicted_finish_ms: u64,
    ) -> Result<V2Lease, LedgerError> {
        let mut target_node_key: Option<String> = None;
        for (nid, node) in &self.nodes {
            if node.reservations.contains_key(&reservation_id) {
                target_node_key = Some(nid.clone());
                break;
            }
        }
        let Some(node_key) = target_node_key else {
            return Err(LedgerError::InvalidReservation(reservation_id));
        };

        let Some(node) = self.nodes.get_mut(&node_key) else {
            return Err(LedgerError::InvalidReservation(reservation_id));
        };
        let Some(res) = node.reservations.remove(&reservation_id) else {
            return Err(LedgerError::InvalidReservation(reservation_id));
        };
        if res.expires_at_ms <= now_ms {
            return Err(LedgerError::InvalidReservation(reservation_id));
        }

        // Check committed + res still fits capacity (in case node capacity shrank).
        let committed = node.committed();
        if !committed
            .saturating_add(&res.resources)
            .fits_in(&node.usable_capacity)
        {
            return Err(LedgerError::InsufficientCapacity(node_key));
        }

        self.next_fencing_token = self.next_fencing_token.saturating_add(1);
        let token = self.next_fencing_token;
        let lease_id_str = lease_id.into();
        let lease = V2Lease {
            task_id: res.task_id.clone(),
            node: res.node_id.clone(),
            lease_id: lease_id_str.clone(),
            fencing_token: token,
            expires_ms: now_ms.saturating_add(lease_ttl_ms.max(1)),
        };
        let entry = ActiveLeaseEntry {
            lease: lease.clone(),
            resources: res.resources,
            started_at_ms: now_ms,
            predicted_finish_ms: predicted_finish_ms.max(now_ms),
        };
        node.active_leases.insert(lease_id_str, entry);
        Ok(lease)
    }

    /// Release a tentative reservation without starting a task.
    pub fn release_reservation(&mut self, reservation_id: u64) -> bool {
        for node in self.nodes.values_mut() {
            if node.reservations.remove(&reservation_id).is_some() {
                return true;
            }
        }
        false
    }

    /// Release all reservations and active leases associated with `task_id`.
    pub fn release_task(&mut self, task_id: &TaskId) -> bool {
        let mut removed = false;
        for node in self.nodes.values_mut() {
            let res_ids: Vec<u64> = node
                .reservations
                .iter()
                .filter(|(_, r)| &r.task_id == task_id)
                .map(|(id, _)| *id)
                .collect();
            for id in res_ids {
                node.reservations.remove(&id);
                removed = true;
            }

            let lease_ids: Vec<String> = node
                .active_leases
                .iter()
                .filter(|(_, l)| &l.lease.task_id == task_id)
                .map(|(id, _)| id.clone())
                .collect();
            for id in lease_ids {
                node.active_leases.remove(&id);
                removed = true;
            }
        }
        removed
    }

    /// Renew an active lease if the fencing token matches.
    pub fn renew_lease(
        &mut self,
        lease_id: &str,
        fencing_token: u64,
        now_ms: u64,
        lease_ttl_ms: u64,
    ) -> Result<u64, LedgerError> {
        for node in self.nodes.values_mut() {
            if let Some(entry) = node.active_leases.get_mut(lease_id) {
                if entry.lease.fencing_token != fencing_token || entry.lease.expires_ms <= now_ms {
                    return Err(LedgerError::InvalidLease(lease_id.to_string()));
                }
                let new_exp = now_ms.saturating_add(lease_ttl_ms.max(1));
                entry.lease.expires_ms = new_exp;
                return Ok(new_exp);
            }
        }
        Err(LedgerError::InvalidLease(lease_id.to_string()))
    }

    /// Reconcile coordinator ledger for `node_id` from a worker's heartbeat
    /// task report (worker is the source of truth, Section 10.2 & 15.2).
    ///
    /// - Replaces active leases on `node_id` with `reports`, keeping unexpired
    ///   tentative reservations.
    /// - Prevents double-committing a task that already holds a higher fencing
    ///   token elsewhere.
    pub fn reconcile_worker(
        &mut self,
        node_id: &NodeId,
        reports: &[WorkerTaskReport],
        now_ms: u64,
    ) -> ReconcileSummary {
        let mut summary = ReconcileSummary::default();
        self.expire_stale(now_ms);

        // Track highest fencing token known globally per task across other nodes.
        let mut max_token_elsewhere: BTreeMap<String, u64> = BTreeMap::new();
        for (nid, node) in &self.nodes {
            if nid == &node_id.0 {
                continue;
            }
            for l in node.active_leases.values() {
                let cur = max_token_elsewhere
                    .entry(l.lease.task_id.0.clone())
                    .or_insert(0);
                *cur = (*cur).max(l.lease.fencing_token);
            }
        }

        let Some(node) = self.nodes.get_mut(&node_id.0) else {
            return summary;
        };

        let old_task_ids: Vec<TaskId> = node
            .active_leases
            .values()
            .map(|l| l.lease.task_id.clone())
            .collect();
        let reported_ids: Vec<&TaskId> = reports.iter().map(|r| &r.task_id).collect();
        for old_tid in old_task_ids {
            if !reported_ids.contains(&&old_tid) {
                summary.dropped_stale_coordinator_leases.push(old_tid);
            }
        }

        let mut new_leases = BTreeMap::new();
        let mut max_seen_token = self.next_fencing_token;

        for r in reports {
            if let Some(&other_tok) = max_token_elsewhere.get(&r.task_id.0) {
                if r.fencing_token <= other_tok {
                    summary
                        .dropped_duplicate_lower_token
                        .push(r.task_id.clone());
                    continue;
                }
            }
            // Deduplicate within the same report batch by task_id (highest token wins).
            if let Some(existing) = new_leases
                .values()
                .find(|l: &&ActiveLeaseEntry| l.lease.task_id == r.task_id)
            {
                if r.fencing_token <= existing.lease.fencing_token {
                    summary
                        .dropped_duplicate_lower_token
                        .push(r.task_id.clone());
                    continue;
                }
            }

            if !node
                .active_leases
                .values()
                .any(|l| l.lease.task_id == r.task_id)
            {
                summary.adopted_from_worker.push(r.task_id.clone());
            }

            max_seen_token = max_seen_token.max(r.fencing_token);
            let entry = ActiveLeaseEntry {
                lease: V2Lease {
                    task_id: r.task_id.clone(),
                    node: node_id.clone(),
                    lease_id: r.lease_id.clone(),
                    fencing_token: r.fencing_token,
                    expires_ms: r.lease_expires_ms,
                },
                resources: r.resources,
                started_at_ms: r.started_at_ms,
                predicted_finish_ms: r.predicted_finish_ms,
            };
            new_leases.insert(r.lease_id.clone(), entry);
        }

        node.active_leases = new_leases;
        self.next_fencing_token = max_seen_token;
        summary
    }

    /// Predict how long (in ms from `now_ms`) until `node_id` can fit `req`
    /// given currently active leases' `predicted_finish_ms`.
    /// Returns `None` if `req` exceeds total `usable_capacity`.
    pub fn predicted_wait_ms(
        &self,
        node_id: &NodeId,
        req: &LedgerResources,
        now_ms: u64,
    ) -> Option<u64> {
        let node = self.nodes.get(&node_id.0)?;
        if !req.fits_in(&node.usable_capacity) {
            return None;
        }
        let avail = self.available_headroom(node_id, now_ms)?;
        if req.fits_in(&avail) {
            return Some(0);
        }

        // Simulate finishing active leases & expiring reservations in ascending finish order.
        let mut events: Vec<(u64, LedgerResources)> = Vec::new();
        for r in node.reservations.values() {
            if r.expires_at_ms > now_ms {
                events.push((r.expires_at_ms, r.resources));
            }
        }
        for l in node.active_leases.values() {
            if l.lease.expires_ms > now_ms {
                events.push((l.predicted_finish_ms.max(now_ms + 1), l.resources));
            }
        }
        events.sort_by_key(|(t, _)| *t);

        let mut freed = avail;
        for (finish_t, res) in events {
            freed = freed.saturating_add(&res);
            if req.fits_in(&freed) {
                return Some(finish_t.saturating_sub(now_ms));
            }
        }
        None
    }

    /// List all active leases across the cluster.
    pub fn all_active_leases(&self) -> Vec<ActiveLeaseEntry> {
        let mut out = Vec::new();
        for node in self.nodes.values() {
            out.extend(node.active_leases.values().cloned());
        }
        out
    }

    /// Return the next fencing token counter (useful after HA failover).
    pub fn current_fencing_token(&self) -> u64 {
        self.next_fencing_token
    }

    /// Advance the internal fencing token floor (e.g. after Raft/standby promotion).
    pub fn advance_fencing_token_floor(&mut self, floor: u64) {
        if floor > self.next_fencing_token {
            self.next_fencing_token = floor;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1024 * 1024 * 1024;

    fn cap(cpu_millis: u64, mem_gb: u64) -> LedgerResources {
        LedgerResources {
            cpu_millis,
            mem_bytes: mem_gb * GIB,
            commit_bytes: mem_gb * GIB,
            vram_bytes: 0,
            disk_bytes: 100 * GIB,
        }
    }

    fn req(cpu_millis: u64, mem_gb: u64) -> LedgerResources {
        LedgerResources {
            cpu_millis,
            mem_bytes: mem_gb * GIB,
            commit_bytes: mem_gb * GIB,
            vram_bytes: 0,
            disk_bytes: 10 * GIB,
        }
    }

    #[test]
    fn reserve_confirm_and_ttl_expiry() {
        let mut ledger = ResourceLedger::new();
        let n1 = NodeId("n1".into());
        ledger.upsert_node(&n1, cap(4000, 8));

        let r1 = ledger
            .reserve(&n1, &TaskId("t1".into()), req(2000, 4), 1000, 10_000)
            .expect("reserve 1");
        let r2 = ledger
            .reserve(&n1, &TaskId("t2".into()), req(2000, 4), 1000, 10_000)
            .expect("reserve 2");

        // Third task exceeds capacity
        assert!(matches!(
            ledger.reserve(&n1, &TaskId("t3".into()), req(1000, 1), 1500, 10_000),
            Err(LedgerError::InsufficientCapacity(_))
        ));

        // Confirm r1; let r2 expire at t=11_000
        let lease = ledger
            .confirm(r1.reservation_id, "l1", 2000, 15_000, 12_000)
            .expect("confirm r1");
        assert_eq!(lease.fencing_token, 1);

        let expired = ledger.expire_stale(11_000);
        assert_eq!(expired, vec![TaskId("t2".into())]);
        assert_eq!(r2.task_id, TaskId("t2".into()));

        // Headroom returned for t3
        assert!(ledger
            .reserve(&n1, &TaskId("t3".into()), req(2000, 4), 11_001, 10_000)
            .is_ok());
    }

    #[test]
    fn task_cannot_be_reserved_on_two_nodes() {
        let mut ledger = ResourceLedger::new();
        let n1 = NodeId("n1".into());
        let n2 = NodeId("n2".into());
        ledger.upsert_node(&n1, cap(4000, 8));
        ledger.upsert_node(&n2, cap(4000, 8));

        let t1 = TaskId("t1".into());
        ledger.reserve(&n1, &t1, cap(1000, 1), 1000, 10_000).unwrap();
        let err = ledger
            .reserve(&n2, &t1, cap(1000, 1), 1000, 10_000)
            .unwrap_err();
        assert_eq!(err, LedgerError::TaskAlreadyAllocated("t1".into()));
    }

    #[test]
    fn reconcile_worker_replaces_stale_leases_without_double_commit() {
        let mut ledger = ResourceLedger::new();
        let n1 = NodeId("n1".into());
        ledger.upsert_node(&n1, cap(8000, 16));

        let r1 = ledger
            .reserve(&n1, &TaskId("t1".into()), cap(2000, 4), 0, 10_000)
            .unwrap();
        let l1 = ledger.confirm(r1.reservation_id, "l1", 0, 15_000, 20_000).unwrap();

        let summary = ledger.reconcile_worker(
            &n1,
            &[WorkerTaskReport {
                task_id: TaskId("t1".into()),
                lease_id: l1.lease_id.clone(),
                fencing_token: l1.fencing_token,
                resources: cap(2000, 4),
                started_at_ms: 0,
                predicted_finish_ms: 20_000,
                lease_expires_ms: 30_000,
            }],
            5_000,
        );
        assert!(summary.adopted_from_worker.is_empty());
        assert!(summary.dropped_stale_coordinator_leases.is_empty());
        assert_eq!(ledger.all_active_leases().len(), 1);
    }
}
