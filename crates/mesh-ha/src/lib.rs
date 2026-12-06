//! High Availability & Coordinator Failover (`mesh-ha`, Section 15.2).
//!
//! Provides:
//! - [`election`]: Deterministic coordinator placement & election scoring.
//! - [`standby`]: 2-node Primary + Warm Standby lease failover and worker
//!   reconciliation without double-committing tasks.
//! - [`raft_store`]: `openraft` (0.9.26) Raft state machine & SQLite log/state
//!   persistence for 3+ voter coordinator clusters.
//! - [`CoordinatorHaMode`]: Unified HA abstraction switching cleanly between
//!   2-node standby and 3+ node Raft consensus.

pub mod election;
pub mod raft_store;
pub mod standby;

use std::collections::BTreeMap;
use std::sync::Arc;

use mesh_types::{NodeAd, NodeId, TaskId};
use openraft::{BasicNode, Config};
use thiserror::Error;

use crate::election::{elect_coordinator, ElectionPolicy, ElectionResult};
use crate::raft_store::{
    CoordinatorCommand, CoordinatorResponse, HaRaft, HaRaftError, HaRaftNodeId, HaTypeConfig,
    SqliteRaftStore,
};
use crate::standby::{
    reconcile_from_workers, CoordinatorAuthorityLease, ReconciliationReport, StandbyError,
    StandbyFailoverManager, WorkerLeaseSnapshot,
};

/// Unified errors for [`CoordinatorHaMode`].
#[derive(Debug, Error)]
pub enum HaError {
    #[error("at least 2 eligible coordinator candidates are required (got {count})")]
    NeedAtLeastTwoNodes { count: usize },
    #[error("standby failover error: {0}")]
    Standby(#[from] StandbyError),
    #[error("raft storage error: {0}")]
    RaftStore(#[from] HaRaftError),
    #[error("raft fatal error: {0}")]
    RaftFatal(String),
    #[error("raft api error: {0}")]
    RaftApi(String),
    #[error("invalid HA mode: expected {expected}, got {actual}")]
    ModeMismatch {
        expected: &'static str,
        actual: &'static str,
    },
}

/// Pure topology selection plan derived from current cluster node advertisements.
#[derive(Debug, Clone)]
pub enum HaTopologyPlan {
    /// 2-node cluster: Primary + Warm Standby lease with worker reconciliation.
    TwoNodeStandby {
        primary: NodeId,
        standby: NodeId,
        election: ElectionResult,
    },
    /// 3+ node cluster: `openraft` quorum across `voters`.
    RaftCluster {
        voters: BTreeMap<HaRaftNodeId, (NodeId, BasicNode)>,
        initial_leader_hint: NodeId,
        election: ElectionResult,
    },
}

impl HaTopologyPlan {
    /// Select 2-node standby vs 3+ node Raft topology from cluster advertisements.
    pub fn from_candidates(
        candidates: &[NodeAd],
        initiator_id: Option<&NodeId>,
        policy: &ElectionPolicy,
        addr_fn: impl Fn(&NodeId) -> String,
    ) -> Result<Self, HaError> {
        let Some(election) = elect_coordinator(candidates, initiator_id, policy) else {
            return Err(HaError::NeedAtLeastTwoNodes { count: 0 });
        };

        if election.ranked.len() < 2 {
            return Err(HaError::NeedAtLeastTwoNodes {
                count: election.ranked.len(),
            });
        }

        if election.ranked.len() == 2 {
            let primary = election.ranked[0].node_id.clone();
            let standby = election.ranked[1].node_id.clone();
            tracing::info!(
                primary = %primary,
                standby = %standby,
                "selected 2-node standby HA topology"
            );
            return Ok(Self::TwoNodeStandby {
                primary,
                standby,
                election,
            });
        }

        let mut voters = BTreeMap::new();
        for (idx, score) in election.ranked.iter().enumerate() {
            let raft_id = (idx as u64) + 1;
            let addr = addr_fn(&score.node_id);
            voters.insert(raft_id, (score.node_id.clone(), BasicNode { addr }));
        }
        let initial_leader_hint = election.elected.clone();
        tracing::info!(
            voters = voters.len(),
            leader_hint = %initial_leader_hint,
            "selected 3+ node Raft HA topology"
        );
        Ok(Self::RaftCluster {
            voters,
            initial_leader_hint,
            election,
        })
    }
}

/// Active coordinator handle for a 3+ voter `openraft` cluster node.
#[derive(Clone)]
pub struct RaftCoordinator {
    pub raft_id: HaRaftNodeId,
    pub node_id: NodeId,
    pub raft: HaRaft,
    pub store: SqliteRaftStore,
    pub voters: BTreeMap<HaRaftNodeId, (NodeId, BasicNode)>,
}

impl RaftCoordinator {
    /// Spawn an `openraft` node backed by [`SqliteRaftStore`].
    pub async fn start<N>(
        raft_id: HaRaftNodeId,
        node_id: NodeId,
        config: Arc<Config>,
        network: N,
        store: SqliteRaftStore,
        voters: BTreeMap<HaRaftNodeId, (NodeId, BasicNode)>,
    ) -> Result<Self, HaError>
    where
        N: openraft::network::RaftNetworkFactory<HaTypeConfig>,
    {
        let (log_store, state_machine) = store.clone().into_raft_storage_pair();
        let raft = HaRaft::new(raft_id, config, network, log_store, state_machine)
            .await
            .map_err(|e| HaError::RaftFatal(e.to_string()))?;
        tracing::info!(raft_id, node_id = %node_id, voters = voters.len(), "started Raft coordinator");
        Ok(Self {
            raft_id,
            node_id,
            raft,
            store,
            voters,
        })
    }

    /// Bootstrap initial Raft cluster membership across all configured voters.
    pub async fn initialize_cluster(&self) -> Result<(), HaError> {
        let members: BTreeMap<HaRaftNodeId, BasicNode> = self
            .voters
            .iter()
            .map(|(&id, (_, node))| (id, node.clone()))
            .collect();
        self.raft
            .initialize(members)
            .await
            .map_err(|e| HaError::RaftApi(e.to_string()))?;
        Ok(())
    }

    /// Propose and commit a deterministic [`CoordinatorCommand`] through Raft.
    pub async fn write(&self, cmd: CoordinatorCommand) -> Result<CoordinatorResponse, HaError> {
        let resp = self
            .raft
            .client_write(cmd)
            .await
            .map_err(|e| HaError::RaftApi(e.to_string()))?;
        Ok(resp.data)
    }

    /// Trigger snapshot creation on this Raft node's state machine.
    pub async fn trigger_snapshot(&self) -> Result<(), HaError> {
        self.raft
            .trigger()
            .snapshot()
            .await
            .map_err(|e| HaError::RaftFatal(e.to_string()))
    }

    /// Current Raft leader numeric ID, if known.
    pub async fn current_leader_id(&self) -> Option<HaRaftNodeId> {
        self.raft.current_leader().await
    }

    /// Current Raft leader [`NodeId`], if known.
    pub async fn current_leader_node(&self) -> Option<NodeId> {
        let lid = self.current_leader_id().await?;
        self.voters.get(&lid).map(|(nid, _)| nid.clone())
    }

    /// Gracefully shut down the underlying `openraft` task.
    pub async fn shutdown(&self) -> Result<(), HaError> {
        self.raft
            .shutdown()
            .await
            .map_err(|e| HaError::RaftFatal(e.to_string()))
    }
}

/// Unified High-Availability coordinator mode:
/// - 2 nodes: Primary + Warm Standby authority lease (`TwoNodeStandby`)
/// - 3+ nodes: `openraft` quorum with SQLite log & state machine (`RaftCluster`)
pub enum CoordinatorHaMode {
    TwoNodeStandby(StandbyFailoverManager),
    RaftCluster(RaftCoordinator),
}

impl CoordinatorHaMode {
    /// Construct a 2-node Primary + Warm Standby HA manager.
    pub fn new_two_node_standby(
        primary_id: NodeId,
        standby_id: NodeId,
        lease_ttl_ms: u64,
        now_ms: u64,
    ) -> Self {
        Self::TwoNodeStandby(StandbyFailoverManager::new(
            primary_id,
            standby_id,
            lease_ttl_ms,
            now_ms,
        ))
    }

    /// Wrap an active 3+ voter [`RaftCoordinator`].
    pub fn new_raft_cluster(coordinator: RaftCoordinator) -> Self {
        Self::RaftCluster(coordinator)
    }

    /// Human-readable mode identifier (`"two_node_standby"` or `"raft_cluster"`).
    pub fn mode_name(&self) -> &'static str {
        match self {
            Self::TwoNodeStandby(_) => "two_node_standby",
            Self::RaftCluster(_) => "raft_cluster",
        }
    }

    pub fn is_standby(&self) -> bool {
        matches!(self, Self::TwoNodeStandby(_))
    }

    pub fn is_raft(&self) -> bool {
        matches!(self, Self::RaftCluster(_))
    }

    /// Number of coordinator participants in this HA group.
    pub fn participant_count(&self) -> usize {
        match self {
            Self::TwoNodeStandby(_) => 2,
            Self::RaftCluster(c) => c.voters.len(),
        }
    }

    /// Return the currently authoritative coordinator [`NodeId`], if elected.
    pub async fn active_coordinator(&self) -> Option<NodeId> {
        match self {
            Self::TwoNodeStandby(mgr) => Some(mgr.lease.holder.clone()),
            Self::RaftCluster(c) => c.current_leader_node().await,
        }
    }

    pub fn standby_manager(&self) -> Option<&StandbyFailoverManager> {
        match self {
            Self::TwoNodeStandby(mgr) => Some(mgr),
            Self::RaftCluster(_) => None,
        }
    }

    pub fn standby_manager_mut(&mut self) -> Option<&mut StandbyFailoverManager> {
        match self {
            Self::TwoNodeStandby(mgr) => Some(mgr),
            Self::RaftCluster(_) => None,
        }
    }

    pub fn raft_coordinator(&self) -> Option<&RaftCoordinator> {
        match self {
            Self::TwoNodeStandby(_) => None,
            Self::RaftCluster(c) => Some(c),
        }
    }

    /// Try automatic standby promotion when operating in 2-node standby mode.
    pub fn try_standby_auto_promote(
        &mut self,
        now_ms: u64,
        current_max_fencing_token: u64,
    ) -> Result<CoordinatorAuthorityLease, HaError> {
        match self {
            Self::TwoNodeStandby(mgr) => Ok(mgr.try_auto_promote(now_ms, current_max_fencing_token)?),
            Self::RaftCluster(_) => Err(HaError::ModeMismatch {
                expected: "two_node_standby",
                actual: "raft_cluster",
            }),
        }
    }

    /// Rebuild coordinator resource ledger from active workers' lease snapshots,
    /// enforcing a fencing token floor at least as high as the HA mode's persisted floor.
    pub fn reconcile_workers(
        &self,
        worker_snapshots: &[WorkerLeaseSnapshot],
        previously_running_tasks: &[TaskId],
        min_token_floor: u64,
        now_ms: u64,
    ) -> ReconciliationReport {
        let mode_floor = match self {
            Self::TwoNodeStandby(mgr) => mgr.lease.fencing_token_floor,
            Self::RaftCluster(c) => c.store.fencing_token_floor().unwrap_or(0),
        };
        let effective_floor = min_token_floor.max(mode_floor);
        reconcile_from_workers(
            worker_snapshots,
            previously_running_tasks,
            effective_floor,
            now_ms,
        )
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use mesh_algorithms::ledger::{LedgerResources, WorkerTaskReport};
    use mesh_types::{
        AdmissionPolicy, CpuAd, LinkType, NetAd, OwnerAd, PowerAd, TaskPriorityTier, TaskSpec,
        TaskState, V2Lease,
    };
    use openraft::storage::RaftStorage;
    use openraft::RaftSnapshotBuilder;
    use tempfile::TempDir;

    use super::*;
    use crate::raft_store::{ClusterPolicyValue, InMemoryRaftRouter};

    const GIB: u64 = 1024 * 1024 * 1024;

    fn make_ad(id: &str, link: LinkType, on_battery: bool, idle_secs: u64, cpu_util: f32) -> NodeAd {
        NodeAd {
            node_id: NodeId(id.into()),
            cpu: CpuAd {
                logical_cores: 8,
                utility_percent: cpu_util,
                perf_percent_of_max: 100.0,
            },
            net: NetAd {
                link_type: link,
                ..Default::default()
            },
            power: PowerAd {
                on_battery,
                plan: "balanced".into(),
            },
            owner: OwnerAd {
                idle_secs,
                ..Default::default()
            },
            online: true,
            trusted: true,
            quarantined: false,
            reliability: 0.99,
            ..Default::default()
        }
    }

    fn fast_raft_config() -> Arc<Config> {
        Arc::new(
            Config {
                heartbeat_interval: 50,
                election_timeout_min: 150,
                election_timeout_max: 300,
                snapshot_policy: openraft::SnapshotPolicy::LogsSinceLast(20),
                ..Default::default()
            }
            .validate()
            .expect("valid raft config"),
        )
    }

    async fn wait_for_leader(nodes: &[&RaftCoordinator]) -> HaRaftNodeId {
        for _ in 0..80 {
            for n in nodes {
                let metrics = n.raft.metrics().borrow().clone();
                if let Some(lid) = metrics.current_leader {
                    if metrics.state == openraft::ServerState::Leader && metrics.id == lid {
                        return lid;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("timed out waiting for Raft leader election");
    }

    async fn wait_for_applied_index(node: &RaftCoordinator, min_index: u64) {
        for _ in 0..80 {
            let m = node.raft.metrics().borrow().clone();
            if m.last_applied.map(|l| l.index).unwrap_or(0) >= min_index {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("timed out waiting for node {} to apply index {min_index}", node.raft_id);
    }

    #[test]
    fn topology_plan_switches_between_two_node_standby_and_three_plus_raft() {
        let laptop = make_ad("laptop-init", LinkType::Wifi5Ghz, true, 0, 80.0);
        let desktop = make_ad("desktop-wired", LinkType::Wired, false, 600, 10.0);
        let nas = make_ad("nas-wired", LinkType::Wired, false, 900, 5.0);

        let two_node = HaTopologyPlan::from_candidates(
            &[laptop.clone(), desktop.clone()],
            Some(&NodeId("laptop-init".into())),
            &ElectionPolicy::default(),
            |id| format!("127.0.0.1:{}", id.0),
        )
        .expect("2-node plan");

        match two_node {
            HaTopologyPlan::TwoNodeStandby {
                primary, standby, ..
            } => {
                assert_eq!(primary, NodeId("desktop-wired".into()));
                assert_eq!(standby, NodeId("laptop-init".into()));
            }
            HaTopologyPlan::RaftCluster { .. } => panic!("expected TwoNodeStandby for 2 nodes"),
        }

        let three_node = HaTopologyPlan::from_candidates(
            &[laptop, desktop, nas],
            Some(&NodeId("laptop-init".into())),
            &ElectionPolicy::default(),
            |id| format!("127.0.0.1:{}", id.0),
        )
        .expect("3-node plan");

        match three_node {
            HaTopologyPlan::RaftCluster {
                voters,
                initial_leader_hint,
                ..
            } => {
                assert_eq!(voters.len(), 3);
                assert_ne!(initial_leader_hint, NodeId("laptop-init".into()));
            }
            HaTopologyPlan::TwoNodeStandby { .. } => panic!("expected RaftCluster for 3 nodes"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn three_node_raft_cluster_apply_snapshot_and_leader_failover() {
        let dir = TempDir::new().expect("tempdir");
        let router = InMemoryRaftRouter::new();
        let cfg = fast_raft_config();

        let mut voters = BTreeMap::new();
        voters.insert(1, (NodeId("coord-1".into()), BasicNode { addr: "127.0.0.1:9001".into() }));
        voters.insert(2, (NodeId("coord-2".into()), BasicNode { addr: "127.0.0.1:9002".into() }));
        voters.insert(3, (NodeId("coord-3".into()), BasicNode { addr: "127.0.0.1:9003".into() }));

        let mut coords = Vec::new();
        for (&raft_id, (mesh_id, _)) in &voters {
            let db_path = dir.path().join(format!("raft-{raft_id}.db"));
            let store = SqliteRaftStore::open(&db_path).expect("open sqlite raft store");
            let coord = RaftCoordinator::start(
                raft_id,
                mesh_id.clone(),
                Arc::clone(&cfg),
                router.clone(),
                store,
                voters.clone(),
            )
            .await
            .expect("start raft coordinator");
            router.register(raft_id, coord.raft.clone()).expect("register peer");
            coords.push(coord);
        }

        coords[0].initialize_cluster().await.expect("initialize 3-node cluster");
        let refs: Vec<&RaftCoordinator> = coords.iter().collect();
        let leader_id = wait_for_leader(&refs).await;
        let leader_idx = (leader_id - 1) as usize;

        let mode = CoordinatorHaMode::new_raft_cluster(coords[leader_idx].clone());
        assert!(mode.is_raft());
        assert_eq!(mode.mode_name(), "raft_cluster");
        assert_eq!(mode.participant_count(), 3);
        assert_eq!(
            mode.active_coordinator().await,
            Some(voters.get(&leader_id).expect("voter").0.clone())
        );

        // 1. Replicate node registry update
        let worker_ad = make_ad("worker-alpha", LinkType::Wired, false, 600, 12.0);
        let resp = coords[leader_idx]
            .write(CoordinatorCommand::UpsertNode {
                ad: Box::new(worker_ad),
                updated_at_ms: 1_000,
            })
            .await
            .expect("upsert node");
        assert!(matches!(resp, CoordinatorResponse::Ok));

        // 2. Replicate task creation & transition
        let mut spec = TaskSpec {
            task_id: TaskId("task-raft-1".into()),
            origin_node_id: NodeId("laptop-1".into()),
            priority: TaskPriorityTier::Interactive,
            ..Default::default()
        };
        spec.resources.cpu_cores = 4.0;
        spec.resources.mem_bytes = 4 * GIB;
        let resp = coords[leader_idx]
            .write(CoordinatorCommand::UpsertTask {
                spec: Box::new(spec),
                state: TaskState::Pending,
                assigned_node: None,
                updated_at_ms: 1_100,
            })
            .await
            .expect("upsert task");
        assert!(matches!(
            resp,
            CoordinatorResponse::TaskUpdated {
                state: TaskState::Pending,
                ..
            }
        ));

        // 3. Replicate lease grant + verify stale fencing token rejection
        let lease = V2Lease {
            task_id: TaskId("task-raft-1".into()),
            node: NodeId("worker-alpha".into()),
            lease_id: "lease-1".into(),
            fencing_token: 10,
            expires_ms: 50_000,
        };
        let res_req = LedgerResources {
            cpu_millis: 4_000,
            mem_bytes: 4 * GIB,
            commit_bytes: 4 * GIB,
            vram_bytes: 0,
            disk_bytes: GIB,
        };
        let grant_resp = coords[leader_idx]
            .write(CoordinatorCommand::GrantLease {
                lease,
                resources: res_req,
                issued_at_ms: 1_200,
            })
            .await
            .expect("grant lease");
        assert!(matches!(grant_resp, CoordinatorResponse::LeaseGranted { .. }));

        let stale_resp = coords[leader_idx]
            .write(CoordinatorCommand::GrantLease {
                lease: V2Lease {
                    task_id: TaskId("task-raft-2".into()),
                    node: NodeId("worker-alpha".into()),
                    lease_id: "lease-stale".into(),
                    fencing_token: 9,
                    expires_ms: 50_000,
                },
                resources: res_req,
                issued_at_ms: 1_250,
            })
            .await
            .expect("stale lease cmd");
        assert!(matches!(stale_resp, CoordinatorResponse::LeaseRejected { .. }));

        // 4. Replicate cluster policy
        let policy_resp = coords[leader_idx]
            .write(CoordinatorCommand::SetPolicy {
                key: "admission.default".into(),
                value: ClusterPolicyValue::Admission(AdmissionPolicy::default()),
                updated_at_ms: 1_300,
            })
            .await
            .expect("set policy");
        assert!(matches!(
            policy_resp,
            CoordinatorResponse::PolicySet { version: 1, .. }
        ));

        let last_idx = coords[leader_idx]
            .raft
            .metrics()
            .borrow()
            .last_applied
            .map(|l| l.index)
            .expect("last_applied");

        for c in &coords {
            wait_for_applied_index(c, last_idx).await;
            assert!(c.store.get_node(&NodeId("worker-alpha".into())).expect("get node").is_some());
            assert!(c.store.get_task(&TaskId("task-raft-1".into())).expect("get task").is_some());
            assert_eq!(c.store.fencing_token_floor().expect("floor"), 10);
            assert!(c.store.get_policy("admission.default").expect("get policy").is_some());
        }

        // 5. Trigger snapshot on leader and verify snapshot persisted in SQLite
        coords[leader_idx]
            .trigger_snapshot()
            .await
            .expect("trigger snapshot");
        let mut snap = None;
        for _ in 0..40 {
            let mut store_clone = coords[leader_idx].store.clone();
            if let Some(s) = store_clone.get_current_snapshot().await.expect("get snapshot") {
                snap = Some(s);
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let snap = snap.expect("snapshot created");
        assert!(snap.meta.last_log_id.is_some());

        // 6. Simulate leader failure & verify remaining 2-of-3 quorum elects a new leader and commits writes
        router.remove(leader_id).expect("disconnect old leader");
        coords[leader_idx].shutdown().await.expect("shutdown old leader");

        let survivors: Vec<&RaftCoordinator> = coords
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != leader_idx)
            .map(|(_, c)| c)
            .collect();
        let new_leader_id = wait_for_leader(&survivors).await;
        assert_ne!(new_leader_id, leader_id);
        let new_leader = survivors
            .iter()
            .find(|c| c.raft_id == new_leader_id)
            .expect("new leader");

        let post_failover = new_leader
            .write(CoordinatorCommand::TransitionTask {
                task_id: TaskId("task-raft-1".into()),
                state: TaskState::Completed,
                assigned_node: Some(NodeId("worker-alpha".into())),
                result_summary: Some("ok".into()),
                updated_at_ms: 5_000,
            })
            .await
            .expect("write on new leader");
        assert!(matches!(
            post_failover,
            CoordinatorResponse::TaskUpdated {
                state: TaskState::Completed,
                ..
            }
        ));

        for s in survivors {
            s.shutdown().await.expect("shutdown survivor");
        }
    }

    #[tokio::test]
    async fn sqlite_raft_store_persists_across_reopen_and_snapshot_install() {
        let dir = TempDir::new().expect("tempdir");
        let db_path = dir.path().join("persist.db");

        let snapshot = {
            let mut store = SqliteRaftStore::open(&db_path).expect("open store");
            let spec = TaskSpec {
                task_id: TaskId("t-persist".into()),
                ..Default::default()
            };
            let entry = openraft::Entry {
                log_id: openraft::LogId::new(openraft::CommittedLeaderId::new(1, 1), 1),
                payload: openraft::EntryPayload::Normal(CoordinatorCommand::UpsertTask {
                    spec: Box::new(spec),
                    state: TaskState::Running,
                    assigned_node: Some(NodeId("w1".into())),
                    updated_at_ms: 2_000,
                }),
            };
            store.append_to_log([entry.clone()]).await.expect("append");
            store.apply_to_state_machine(&[entry]).await.expect("apply");

            let mut builder = store.get_snapshot_builder().await;
            builder.build_snapshot().await.expect("build snapshot")
        };

        // Reopen from disk and verify log, applied state, task, and snapshot persist.
        let mut reopened = SqliteRaftStore::open(&db_path).expect("reopen store");
        let (last_applied, _) = reopened.last_applied_state().await.expect("applied state");
        assert_eq!(last_applied.map(|l| l.index), Some(1));
        let task = reopened
            .get_task(&TaskId("t-persist".into()))
            .expect("get task")
            .expect("task present");
        assert_eq!(task.state, TaskState::Running);
        assert!(reopened
            .get_current_snapshot()
            .await
            .expect("current snapshot")
            .is_some());

        // Install that snapshot into a fresh SQLite store and verify state transfer.
        let mut fresh = SqliteRaftStore::open_in_memory().expect("in-memory store");
        let mut buf = fresh
            .begin_receiving_snapshot()
            .await
            .expect("begin receiving snapshot");
        let bytes = snapshot.snapshot.into_inner();
        *buf.get_mut() = bytes;
        fresh
            .install_snapshot(&snapshot.meta, buf)
            .await
            .expect("install snapshot");
        let installed_task = fresh
            .get_task(&TaskId("t-persist".into()))
            .expect("get task")
            .expect("task from snapshot");
        assert_eq!(installed_task.state, TaskState::Running);
    }

    #[tokio::test]
    async fn two_node_standby_promotion_and_worker_reconciliation_via_ha_mode() {
        let mut mode = CoordinatorHaMode::new_two_node_standby(
            NodeId("coord-a".into()),
            NodeId("coord-b".into()),
            15_000,
            1_000,
        );
        assert!(mode.is_standby());
        assert_eq!(mode.mode_name(), "two_node_standby");
        assert_eq!(mode.participant_count(), 2);
        assert_eq!(
            mode.active_coordinator().await,
            Some(NodeId("coord-a".into()))
        );

        // Before expiry, auto-promotion must be refused
        assert!(mode.try_standby_auto_promote(10_000, 4).is_err());

        // After expiry, standby promotes and bumps epoch + fencing token floor
        let promoted = mode
            .try_standby_auto_promote(17_000, 6)
            .expect("auto promote after expiry");
        assert_eq!(promoted.holder, NodeId("coord-b".into()));
        assert_eq!(promoted.epoch, 2);
        assert!(promoted.fencing_token_floor >= 7);
        assert_eq!(
            mode.active_coordinator().await,
            Some(NodeId("coord-b".into()))
        );

        // Reconcile workers after failover: stale token 3 on w1 vs winning token 9 on w2
        let cap = LedgerResources {
            cpu_millis: 8_000,
            mem_bytes: 16 * GIB,
            commit_bytes: 16 * GIB,
            vram_bytes: 0,
            disk_bytes: 100 * GIB,
        };
        let req = LedgerResources {
            cpu_millis: 2_000,
            mem_bytes: 4 * GIB,
            commit_bytes: 4 * GIB,
            vram_bytes: 0,
            disk_bytes: 5 * GIB,
        };
        let report = mode.reconcile_workers(
            &[
                WorkerLeaseSnapshot {
                    node_id: NodeId("w1".into()),
                    usable_capacity: cap,
                    active_tasks: vec![WorkerTaskReport {
                        task_id: TaskId("t-dup".into()),
                        lease_id: "l-old".into(),
                        fencing_token: 3,
                        resources: req,
                        started_at_ms: 1_000,
                        predicted_finish_ms: 25_000,
                        lease_expires_ms: 40_000,
                    }],
                },
                WorkerLeaseSnapshot {
                    node_id: NodeId("w2".into()),
                    usable_capacity: cap,
                    active_tasks: vec![WorkerTaskReport {
                        task_id: TaskId("t-dup".into()),
                        lease_id: "l-new".into(),
                        fencing_token: 9,
                        resources: req,
                        started_at_ms: 5_000,
                        predicted_finish_ms: 25_000,
                        lease_expires_ms: 40_000,
                    }],
                },
            ],
            &[TaskId("t-dup".into()), TaskId("t-missing".into())],
            1,
            18_000,
        );

        assert_eq!(report.ledger.all_active_leases().len(), 1);
        assert_eq!(report.orphan_kill_directives.len(), 1);
        assert_eq!(report.orphan_kill_directives[0].node_id, NodeId("w1".into()));
        assert_eq!(
            report.missing_tasks_to_requeue,
            vec![TaskId("t-missing".into())]
        );
        assert!(report.next_fencing_token_floor >= 10);
    }
}
