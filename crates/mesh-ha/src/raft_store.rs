//! `openraft` (0.9.26) Raft state machine & SQLite persistence for 3+ voter
//! coordinator clusters (Section 15.2).
//!
//! Stores:
//! - Node registry (`NodeAd` + usable capacity snapshots)
//! - Tasks (`TaskSpec`, `TaskState`, assigned node, attempt metadata)
//! - Leases (`V2Lease`, resource reservations, monotonic fencing-token floor)
//! - Policies (election, admission, donation, and custom cluster policies)
//! - Raft hard state (`vote`, `committed`, `last_purged_log_id`), log entries,
//!   applied state, and compacted snapshots inside SQLite (`rusqlite`).

use std::collections::BTreeMap;
use std::io::Cursor;
use std::ops::{Bound, RangeBounds};
use std::path::Path;
use std::sync::{Arc, Mutex};

use mesh_algorithms::ledger::LedgerResources;
use mesh_types::{
    AdmissionPolicy, DonationPolicy, LeaseId, NodeAd, NodeId, TaskId, TaskSpec, TaskState, V2Lease,
};
use openraft::error::{
    InstallSnapshotError, NetworkError, RPCError, RaftError, RemoteError, Unreachable,
};
use openraft::network::{RPCOption, RaftNetwork, RaftNetworkFactory};
use openraft::raft::{
    AppendEntriesRequest, AppendEntriesResponse, InstallSnapshotRequest, InstallSnapshotResponse,
    VoteRequest, VoteResponse,
};
use openraft::storage::{
    Adaptor, LogState, RaftLogReader, RaftSnapshotBuilder, RaftStorage, Snapshot, SnapshotMeta,
};
use openraft::{
    AnyError, BasicNode, Entry, EntryPayload, ErrorSubject, ErrorVerb, LogId, OptionalSend, Raft,
    StorageError, StorageIOError, StoredMembership, Vote,
};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::election::ElectionPolicy;

/// Numeric Raft member identifier used by `openraft` (`Copy + Ord + Display`).
pub type HaRaftNodeId = u64;

openraft::declare_raft_types!(
    pub HaTypeConfig:
        D            = CoordinatorCommand,
        R            = CoordinatorResponse,
        NodeId       = HaRaftNodeId,
        Node         = BasicNode,
        Entry        = Entry<HaTypeConfig>,
        SnapshotData = Cursor<Vec<u8>>,
        Responder    = openraft::impls::OneshotResponder<HaTypeConfig>,
        AsyncRuntime = openraft::TokioRuntime,
);

/// Convenience alias for the `openraft::Raft` handle used by 3+ voter clusters.
pub type HaRaft = Raft<HaTypeConfig>;

/// Errors returned by the Raft SQLite store and cluster state machine.
#[derive(Debug, Error)]
pub enum HaRaftError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("lock poisoned: {0}")]
    LockPoisoned(String),
    #[error("invalid storage state: {0}")]
    InvalidState(String),
}

/// Replicated node registry record stored by the coordinator state machine.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisteredNodeRecord {
    pub node_id: NodeId,
    pub ad: NodeAd,
    pub usable_capacity: LedgerResources,
    pub updated_at_ms: u64,
}

/// Replicated task record stored by the coordinator state machine.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplicatedTaskRecord {
    pub spec: TaskSpec,
    pub state: TaskState,
    pub assigned_node: Option<NodeId>,
    pub result_summary: Option<String>,
    pub updated_at_ms: u64,
}

/// Replicated lease record stored by the coordinator state machine.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplicatedLeaseRecord {
    pub lease: V2Lease,
    pub resources: LedgerResources,
    pub issued_at_ms: u64,
}

/// Cluster-wide policy variants replicated through Raft.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ClusterPolicyValue {
    Election(ElectionPolicy),
    Admission(AdmissionPolicy),
    Donation(DonationPolicy),
    Custom(serde_json::Value),
}

/// Versioned policy entry stored in the coordinator state machine.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClusterPolicyRecord {
    pub key: String,
    pub version: u64,
    pub updated_at_ms: u64,
    pub value: ClusterPolicyValue,
}

/// Deterministic state-machine commands replicated across Raft voters.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum CoordinatorCommand {
    UpsertNode {
        ad: Box<NodeAd>,
        updated_at_ms: u64,
    },
    RemoveNode {
        node_id: NodeId,
    },
    UpsertTask {
        spec: Box<TaskSpec>,
        state: TaskState,
        assigned_node: Option<NodeId>,
        updated_at_ms: u64,
    },
    TransitionTask {
        task_id: TaskId,
        state: TaskState,
        assigned_node: Option<NodeId>,
        result_summary: Option<String>,
        updated_at_ms: u64,
    },
    GrantLease {
        lease: V2Lease,
        resources: LedgerResources,
        issued_at_ms: u64,
    },
    RenewLease {
        task_id: TaskId,
        lease_id: LeaseId,
        fencing_token: u64,
        new_expires_ms: u64,
    },
    ReleaseLease {
        task_id: TaskId,
        lease_id: LeaseId,
    },
    ExpireLeases {
        now_ms: u64,
    },
    SetPolicy {
        key: String,
        value: ClusterPolicyValue,
        updated_at_ms: u64,
    },
    DeletePolicy {
        key: String,
    },
}

/// Result returned when a [`CoordinatorCommand`] is applied to the state machine.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum CoordinatorResponse {
    Ok,
    NodeRemoved {
        node_id: NodeId,
        existed: bool,
    },
    TaskUpdated {
        task_id: TaskId,
        state: TaskState,
    },
    LeaseGranted {
        lease: V2Lease,
    },
    LeaseRejected {
        reason: String,
    },
    LeaseRenewed {
        lease_id: LeaseId,
        expires_ms: u64,
    },
    LeaseReleased {
        task_id: TaskId,
        released: bool,
    },
    LeasesExpired {
        expired_tasks: Vec<TaskId>,
    },
    PolicySet {
        key: String,
        version: u64,
    },
    PolicyDeleted {
        key: String,
        existed: bool,
    },
}

/// Serializable full snapshot of the coordinator state machine.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CoordinatorSnapshotData {
    pub nodes: BTreeMap<String, RegisteredNodeRecord>,
    pub tasks: BTreeMap<String, ReplicatedTaskRecord>,
    pub leases: BTreeMap<String, ReplicatedLeaseRecord>,
    pub policies: BTreeMap<String, ClusterPolicyRecord>,
    pub fencing_token_floor: u64,
}

const META_VOTE: &str = "vote";
const META_COMMITTED: &str = "committed";
const META_LAST_PURGED: &str = "last_purged_log_id";
const META_LAST_APPLIED: &str = "last_applied_log_id";
const META_LAST_MEMBERSHIP: &str = "last_membership";
const META_FENCING_FLOOR: &str = "fencing_token_floor";
const META_SNAPSHOT_SEQ: &str = "snapshot_seq";

struct SqliteDb {
    conn: Connection,
}

impl SqliteDb {
    fn init_schema(&self) -> Result<(), HaRaftError> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS ha_raft_meta (
                key TEXT PRIMARY KEY,
                value_json TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS ha_raft_logs (
                log_index INTEGER PRIMARY KEY,
                entry_json TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS ha_nodes (
                node_id TEXT PRIMARY KEY,
                record_json TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS ha_tasks (
                task_id TEXT PRIMARY KEY,
                record_json TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS ha_leases (
                task_id TEXT PRIMARY KEY,
                record_json TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS ha_policies (
                policy_key TEXT PRIMARY KEY,
                record_json TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS ha_snapshots (
                id INTEGER PRIMARY KEY CHECK (id = 1),
                meta_json TEXT NOT NULL,
                data_blob BLOB NOT NULL
            );",
        )?;
        Ok(())
    }
}

fn storage_io_err(
    subject: ErrorSubject<HaRaftNodeId>,
    verb: ErrorVerb,
    err: impl std::fmt::Display,
) -> StorageError<HaRaftNodeId> {
    StorageError::IO {
        source: StorageIOError::new(subject, verb, AnyError::error(err.to_string())),
    }
}

fn lock_db<'a>(
    arc: &'a Arc<Mutex<SqliteDb>>,
) -> Result<std::sync::MutexGuard<'a, SqliteDb>, HaRaftError> {
    arc.lock()
        .map_err(|e| HaRaftError::LockPoisoned(format!("sqlite mutex poisoned: {e}")))
}

fn read_meta_json<T: for<'de> Deserialize<'de>>(
    conn: &Connection,
    key: &str,
) -> Result<Option<T>, HaRaftError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value_json FROM ha_raft_meta WHERE key = ?1",
            params![key],
            |row| row.get(0),
        )
        .optional()?;
    match raw {
        Some(json) => Ok(Some(serde_json::from_str(&json)?)),
        None => Ok(None),
    }
}

fn write_meta_json<T: Serialize>(
    conn: &Connection,
    key: &str,
    value: &T,
) -> Result<(), HaRaftError> {
    let json = serde_json::to_string(value)?;
    conn.execute(
        "INSERT OR REPLACE INTO ha_raft_meta (key, value_json) VALUES (?1, ?2)",
        params![key, json],
    )?;
    Ok(())
}

fn read_fencing_floor(conn: &Connection) -> Result<u64, HaRaftError> {
    Ok(read_meta_json::<u64>(conn, META_FENCING_FLOOR)?.unwrap_or(0))
}

fn load_snapshot_data(conn: &Connection) -> Result<CoordinatorSnapshotData, HaRaftError> {
    let mut data = CoordinatorSnapshotData {
        fencing_token_floor: read_fencing_floor(conn)?,
        ..Default::default()
    };

    {
        let mut stmt = conn.prepare("SELECT node_id, record_json FROM ha_nodes ORDER BY node_id")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let json: String = row.get(1)?;
            let rec: RegisteredNodeRecord = serde_json::from_str(&json)?;
            data.nodes.insert(id, rec);
        }
    }
    {
        let mut stmt = conn.prepare("SELECT task_id, record_json FROM ha_tasks ORDER BY task_id")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let json: String = row.get(1)?;
            let rec: ReplicatedTaskRecord = serde_json::from_str(&json)?;
            data.tasks.insert(id, rec);
        }
    }
    {
        let mut stmt = conn.prepare("SELECT task_id, record_json FROM ha_leases ORDER BY task_id")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let json: String = row.get(1)?;
            let rec: ReplicatedLeaseRecord = serde_json::from_str(&json)?;
            data.leases.insert(id, rec);
        }
    }
    {
        let mut stmt =
            conn.prepare("SELECT policy_key, record_json FROM ha_policies ORDER BY policy_key")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let key: String = row.get(0)?;
            let json: String = row.get(1)?;
            let rec: ClusterPolicyRecord = serde_json::from_str(&json)?;
            data.policies.insert(key, rec);
        }
    }

    Ok(data)
}

fn replace_state_machine_tables(
    tx: &Connection,
    data: &CoordinatorSnapshotData,
) -> Result<(), HaRaftError> {
    tx.execute("DELETE FROM ha_nodes", [])?;
    tx.execute("DELETE FROM ha_tasks", [])?;
    tx.execute("DELETE FROM ha_leases", [])?;
    tx.execute("DELETE FROM ha_policies", [])?;

    for (k, v) in &data.nodes {
        tx.execute(
            "INSERT INTO ha_nodes (node_id, record_json) VALUES (?1, ?2)",
            params![k, serde_json::to_string(v)?],
        )?;
    }
    for (k, v) in &data.tasks {
        tx.execute(
            "INSERT INTO ha_tasks (task_id, record_json) VALUES (?1, ?2)",
            params![k, serde_json::to_string(v)?],
        )?;
    }
    for (k, v) in &data.leases {
        tx.execute(
            "INSERT INTO ha_leases (task_id, record_json) VALUES (?1, ?2)",
            params![k, serde_json::to_string(v)?],
        )?;
    }
    for (k, v) in &data.policies {
        tx.execute(
            "INSERT INTO ha_policies (policy_key, record_json) VALUES (?1, ?2)",
            params![k, serde_json::to_string(v)?],
        )?;
    }
    write_meta_json(tx, META_FENCING_FLOOR, &data.fencing_token_floor)?;
    Ok(())
}

fn apply_command_in_tx(
    tx: &Connection,
    cmd: &CoordinatorCommand,
) -> Result<CoordinatorResponse, HaRaftError> {
    match cmd {
        CoordinatorCommand::UpsertNode { ad, updated_at_ms } => {
            let record = RegisteredNodeRecord {
                node_id: ad.node_id.clone(),
                usable_capacity: LedgerResources::from_node_ad_usable(ad),
                ad: (**ad).clone(),
                updated_at_ms: *updated_at_ms,
            };
            tx.execute(
                "INSERT OR REPLACE INTO ha_nodes (node_id, record_json) VALUES (?1, ?2)",
                params![ad.node_id.0, serde_json::to_string(&record)?],
            )?;
            Ok(CoordinatorResponse::Ok)
        }
        CoordinatorCommand::RemoveNode { node_id } => {
            let affected = tx.execute(
                "DELETE FROM ha_nodes WHERE node_id = ?1",
                params![node_id.0],
            )?;
            Ok(CoordinatorResponse::NodeRemoved {
                node_id: node_id.clone(),
                existed: affected > 0,
            })
        }
        CoordinatorCommand::UpsertTask {
            spec,
            state,
            assigned_node,
            updated_at_ms,
        } => {
            let record = ReplicatedTaskRecord {
                spec: (**spec).clone(),
                state: *state,
                assigned_node: assigned_node.clone(),
                result_summary: None,
                updated_at_ms: *updated_at_ms,
            };
            tx.execute(
                "INSERT OR REPLACE INTO ha_tasks (task_id, record_json) VALUES (?1, ?2)",
                params![spec.task_id.0, serde_json::to_string(&record)?],
            )?;
            Ok(CoordinatorResponse::TaskUpdated {
                task_id: spec.task_id.clone(),
                state: *state,
            })
        }
        CoordinatorCommand::TransitionTask {
            task_id,
            state,
            assigned_node,
            result_summary,
            updated_at_ms,
        } => {
            let existing_json: Option<String> = tx
                .query_row(
                    "SELECT record_json FROM ha_tasks WHERE task_id = ?1",
                    params![task_id.0],
                    |row| row.get(0),
                )
                .optional()?;
            let mut record = match existing_json {
                Some(json) => serde_json::from_str::<ReplicatedTaskRecord>(&json)?,
                None => {
                    let spec = TaskSpec {
                        task_id: task_id.clone(),
                        ..Default::default()
                    };
                    ReplicatedTaskRecord {
                        spec,
                        state: *state,
                        assigned_node: None,
                        result_summary: None,
                        updated_at_ms: *updated_at_ms,
                    }
                }
            };
            record.state = *state;
            if assigned_node.is_some() {
                record.assigned_node = assigned_node.clone();
            }
            if result_summary.is_some() {
                record.result_summary = result_summary.clone();
            }
            record.updated_at_ms = *updated_at_ms;
            tx.execute(
                "INSERT OR REPLACE INTO ha_tasks (task_id, record_json) VALUES (?1, ?2)",
                params![task_id.0, serde_json::to_string(&record)?],
            )?;
            Ok(CoordinatorResponse::TaskUpdated {
                task_id: task_id.clone(),
                state: *state,
            })
        }
        CoordinatorCommand::GrantLease {
            lease,
            resources,
            issued_at_ms,
        } => {
            let floor = read_fencing_floor(tx)?;
            if lease.fencing_token <= floor {
                return Ok(CoordinatorResponse::LeaseRejected {
                    reason: format!(
                        "stale fencing token {} <= floor {}",
                        lease.fencing_token, floor
                    ),
                });
            }

            let existing_json: Option<String> = tx
                .query_row(
                    "SELECT record_json FROM ha_leases WHERE task_id = ?1",
                    params![lease.task_id.0],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(json) = existing_json {
                let existing: ReplicatedLeaseRecord = serde_json::from_str(&json)?;
                if existing.lease.expires_ms > *issued_at_ms {
                    return Ok(CoordinatorResponse::LeaseRejected {
                        reason: format!(
                            "task {} already holds active lease {}",
                            lease.task_id, existing.lease.lease_id
                        ),
                    });
                }
            }

            let record = ReplicatedLeaseRecord {
                lease: lease.clone(),
                resources: *resources,
                issued_at_ms: *issued_at_ms,
            };
            tx.execute(
                "INSERT OR REPLACE INTO ha_leases (task_id, record_json) VALUES (?1, ?2)",
                params![lease.task_id.0, serde_json::to_string(&record)?],
            )?;
            write_meta_json(tx, META_FENCING_FLOOR, &lease.fencing_token)?;
            Ok(CoordinatorResponse::LeaseGranted {
                lease: lease.clone(),
            })
        }
        CoordinatorCommand::RenewLease {
            task_id,
            lease_id,
            fencing_token,
            new_expires_ms,
        } => {
            let existing_json: Option<String> = tx
                .query_row(
                    "SELECT record_json FROM ha_leases WHERE task_id = ?1",
                    params![task_id.0],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(json) = existing_json else {
                return Ok(CoordinatorResponse::LeaseRejected {
                    reason: format!("no active lease for task {task_id}"),
                });
            };
            let mut record: ReplicatedLeaseRecord = serde_json::from_str(&json)?;
            if record.lease.lease_id != *lease_id || record.lease.fencing_token != *fencing_token {
                return Ok(CoordinatorResponse::LeaseRejected {
                    reason: format!(
                        "lease mismatch for task {task_id}: expected {} (token {}), got {} (token {})",
                        record.lease.lease_id,
                        record.lease.fencing_token,
                        lease_id,
                        fencing_token
                    ),
                });
            }
            record.lease.expires_ms = *new_expires_ms;
            tx.execute(
                "INSERT OR REPLACE INTO ha_leases (task_id, record_json) VALUES (?1, ?2)",
                params![task_id.0, serde_json::to_string(&record)?],
            )?;
            Ok(CoordinatorResponse::LeaseRenewed {
                lease_id: lease_id.clone(),
                expires_ms: *new_expires_ms,
            })
        }
        CoordinatorCommand::ReleaseLease { task_id, lease_id } => {
            let existing_json: Option<String> = tx
                .query_row(
                    "SELECT record_json FROM ha_leases WHERE task_id = ?1",
                    params![task_id.0],
                    |row| row.get(0),
                )
                .optional()?;
            let released = if let Some(json) = existing_json {
                let record: ReplicatedLeaseRecord = serde_json::from_str(&json)?;
                if record.lease.lease_id == *lease_id {
                    tx.execute("DELETE FROM ha_leases WHERE task_id = ?1", params![task_id.0])?;
                    true
                } else {
                    false
                }
            } else {
                false
            };
            Ok(CoordinatorResponse::LeaseReleased {
                task_id: task_id.clone(),
                released,
            })
        }
        CoordinatorCommand::ExpireLeases { now_ms } => {
            let mut expired = Vec::new();
            {
                let mut stmt = tx.prepare("SELECT task_id, record_json FROM ha_leases")?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    let key: String = row.get(0)?;
                    let json: String = row.get(1)?;
                    let rec: ReplicatedLeaseRecord = serde_json::from_str(&json)?;
                    if rec.lease.expires_ms <= *now_ms {
                        expired.push((key, rec.lease.task_id));
                    }
                }
            }
            let mut expired_tasks = Vec::with_capacity(expired.len());
            for (key, tid) in expired {
                tx.execute("DELETE FROM ha_leases WHERE task_id = ?1", params![key])?;
                expired_tasks.push(tid);
            }
            Ok(CoordinatorResponse::LeasesExpired { expired_tasks })
        }
        CoordinatorCommand::SetPolicy {
            key,
            value,
            updated_at_ms,
        } => {
            let existing_version = tx
                .query_row(
                    "SELECT record_json FROM ha_policies WHERE policy_key = ?1",
                    params![key],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .map(|json| serde_json::from_str::<ClusterPolicyRecord>(&json))
                .transpose()?
                .map(|r| r.version)
                .unwrap_or(0);
            let version = existing_version.saturating_add(1);
            let record = ClusterPolicyRecord {
                key: key.clone(),
                version,
                updated_at_ms: *updated_at_ms,
                value: value.clone(),
            };
            tx.execute(
                "INSERT OR REPLACE INTO ha_policies (policy_key, record_json) VALUES (?1, ?2)",
                params![key, serde_json::to_string(&record)?],
            )?;
            Ok(CoordinatorResponse::PolicySet {
                key: key.clone(),
                version,
            })
        }
        CoordinatorCommand::DeletePolicy { key } => {
            let affected = tx.execute(
                "DELETE FROM ha_policies WHERE policy_key = ?1",
                params![key],
            )?;
            Ok(CoordinatorResponse::PolicyDeleted {
                key: key.clone(),
                existed: affected > 0,
            })
        }
    }
}

/// SQLite-backed `openraft` storage implementing both Raft log persistence and
/// the coordinator state machine (nodes, tasks, leases, policies, snapshots).
#[derive(Clone)]
pub struct SqliteRaftStore {
    db: Arc<Mutex<SqliteDb>>,
}

impl SqliteRaftStore {
    /// Open or create a persistent SQLite Raft store at `path` with WAL mode.
    pub fn open(path: &Path) -> Result<Self, HaRaftError> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;",
        )?;
        let inner = SqliteDb { conn };
        inner.init_schema()?;
        tracing::info!(path = %path.display(), "opened SQLite Raft HA store");
        Ok(Self {
            db: Arc::new(Mutex::new(inner)),
        })
    }

    /// Open an ephemeral in-memory SQLite Raft store (useful for tests/simulation).
    pub fn open_in_memory() -> Result<Self, HaRaftError> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )?;
        let inner = SqliteDb { conn };
        inner.init_schema()?;
        tracing::debug!("opened in-memory SQLite Raft HA store");
        Ok(Self {
            db: Arc::new(Mutex::new(inner)),
        })
    }

    /// Wrap this `RaftStorage` implementation into the `(RaftLogStorage, RaftStateMachine)`
    /// pair expected by `openraft::Raft::new`.
    pub fn into_raft_storage_pair(
        self,
    ) -> (
        Adaptor<HaTypeConfig, Self>,
        Adaptor<HaTypeConfig, Self>,
    ) {
        Adaptor::new(self)
    }

    /// Read a full consistent copy of the applied coordinator state machine.
    pub fn snapshot_state(&self) -> Result<CoordinatorSnapshotData, HaRaftError> {
        let guard = self
            .db
            .lock()
            .map_err(|e| HaRaftError::LockPoisoned(e.to_string()))?;
        load_snapshot_data(&guard.conn)
    }

    /// Read a single registered node from the state machine.
    pub fn get_node(&self, node_id: &NodeId) -> Result<Option<RegisteredNodeRecord>, HaRaftError> {
        let guard = self
            .db
            .lock()
            .map_err(|e| HaRaftError::LockPoisoned(e.to_string()))?;
        let raw: Option<String> = guard
            .conn
            .query_row(
                "SELECT record_json FROM ha_nodes WHERE node_id = ?1",
                params![node_id.0],
                |row| row.get(0),
            )
            .optional()?;
        Ok(raw.map(|s| serde_json::from_str(&s)).transpose()?)
    }

    /// Read a single task record from the state machine.
    pub fn get_task(&self, task_id: &TaskId) -> Result<Option<ReplicatedTaskRecord>, HaRaftError> {
        let guard = self
            .db
            .lock()
            .map_err(|e| HaRaftError::LockPoisoned(e.to_string()))?;
        let raw: Option<String> = guard
            .conn
            .query_row(
                "SELECT record_json FROM ha_tasks WHERE task_id = ?1",
                params![task_id.0],
                |row| row.get(0),
            )
            .optional()?;
        Ok(raw.map(|s| serde_json::from_str(&s)).transpose()?)
    }

    /// Read a single lease record from the state machine.
    pub fn get_lease(&self, task_id: &TaskId) -> Result<Option<ReplicatedLeaseRecord>, HaRaftError> {
        let guard = self
            .db
            .lock()
            .map_err(|e| HaRaftError::LockPoisoned(e.to_string()))?;
        let raw: Option<String> = guard
            .conn
            .query_row(
                "SELECT record_json FROM ha_leases WHERE task_id = ?1",
                params![task_id.0],
                |row| row.get(0),
            )
            .optional()?;
        Ok(raw.map(|s| serde_json::from_str(&s)).transpose()?)
    }

    /// Read a single policy record from the state machine.
    pub fn get_policy(&self, key: &str) -> Result<Option<ClusterPolicyRecord>, HaRaftError> {
        let guard = self
            .db
            .lock()
            .map_err(|e| HaRaftError::LockPoisoned(e.to_string()))?;
        let raw: Option<String> = guard
            .conn
            .query_row(
                "SELECT record_json FROM ha_policies WHERE policy_key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()?;
        Ok(raw.map(|s| serde_json::from_str(&s)).transpose()?)
    }

    /// Current monotonic fencing token floor persisted in the state machine.
    pub fn fencing_token_floor(&self) -> Result<u64, HaRaftError> {
        let guard = self
            .db
            .lock()
            .map_err(|e| HaRaftError::LockPoisoned(e.to_string()))?;
        read_fencing_floor(&guard.conn)
    }
}

/// Read-only log reader handle backed by SQLite.
#[derive(Clone)]
pub struct SqliteLogReader {
    db: Arc<Mutex<SqliteDb>>,
}

/// Snapshot builder backed by SQLite.
#[derive(Clone)]
pub struct SqliteSnapshotBuilder {
    db: Arc<Mutex<SqliteDb>>,
}

fn query_log_entries<RB: RangeBounds<u64>>(
    conn: &Connection,
    range: RB,
) -> Result<Vec<Entry<HaTypeConfig>>, HaRaftError> {
    let start = match range.start_bound() {
        Bound::Included(&s) => s,
        Bound::Excluded(&s) => s.saturating_add(1),
        Bound::Unbounded => 0,
    };
    let end_inclusive = match range.end_bound() {
        Bound::Included(&e) => Some(e),
        Bound::Excluded(&0) => return Ok(Vec::new()),
        Bound::Excluded(&e) => Some(e - 1),
        Bound::Unbounded => None,
    };

    if let Some(end) = end_inclusive {
        if start > end {
            return Ok(Vec::new());
        }
        let start_i = i64::try_from(start).unwrap_or(i64::MAX);
        let end_i = i64::try_from(end).unwrap_or(i64::MAX);
        let mut stmt = conn.prepare(
            "SELECT entry_json FROM ha_raft_logs WHERE log_index >= ?1 AND log_index <= ?2 ORDER BY log_index ASC",
        )?;
        let mut rows = stmt.query(params![start_i, end_i])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let json: String = row.get(0)?;
            out.push(serde_json::from_str(&json)?);
        }
        Ok(out)
    } else {
        let start_i = i64::try_from(start).unwrap_or(i64::MAX);
        let mut stmt = conn.prepare(
            "SELECT entry_json FROM ha_raft_logs WHERE log_index >= ?1 ORDER BY log_index ASC",
        )?;
        let mut rows = stmt.query(params![start_i])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let json: String = row.get(0)?;
            out.push(serde_json::from_str(&json)?);
        }
        Ok(out)
    }
}

impl RaftLogReader<HaTypeConfig> for SqliteLogReader {
    async fn try_get_log_entries<RB: RangeBounds<u64> + Clone + std::fmt::Debug + OptionalSend>(
        &mut self,
        range: RB,
    ) -> Result<Vec<Entry<HaTypeConfig>>, StorageError<HaRaftNodeId>> {
        let guard =
            lock_db(&self.db).map_err(|e| storage_io_err(ErrorSubject::Logs, ErrorVerb::Read, e))?;
        query_log_entries(&guard.conn, range)
            .map_err(|e| storage_io_err(ErrorSubject::Logs, ErrorVerb::Read, e))
    }
}

impl RaftLogReader<HaTypeConfig> for SqliteRaftStore {
    async fn try_get_log_entries<RB: RangeBounds<u64> + Clone + std::fmt::Debug + OptionalSend>(
        &mut self,
        range: RB,
    ) -> Result<Vec<Entry<HaTypeConfig>>, StorageError<HaRaftNodeId>> {
        let guard =
            lock_db(&self.db).map_err(|e| storage_io_err(ErrorSubject::Logs, ErrorVerb::Read, e))?;
        query_log_entries(&guard.conn, range)
            .map_err(|e| storage_io_err(ErrorSubject::Logs, ErrorVerb::Read, e))
    }
}

impl RaftSnapshotBuilder<HaTypeConfig> for SqliteSnapshotBuilder {
    async fn build_snapshot(
        &mut self,
    ) -> Result<Snapshot<HaTypeConfig>, StorageError<HaRaftNodeId>> {
        let mut guard = lock_db(&self.db)
            .map_err(|e| storage_io_err(ErrorSubject::Snapshot(None), ErrorVerb::Write, e))?;
        let tx = guard
            .conn
            .transaction()
            .map_err(|e| storage_io_err(ErrorSubject::Snapshot(None), ErrorVerb::Write, e))?;

        let last_applied: Option<LogId<HaRaftNodeId>> =
            read_meta_json(&tx, META_LAST_APPLIED)
                .map_err(|e| storage_io_err(ErrorSubject::Snapshot(None), ErrorVerb::Read, e))?;
        let last_membership: StoredMembership<HaRaftNodeId, BasicNode> =
            read_meta_json(&tx, META_LAST_MEMBERSHIP)
                .map_err(|e| storage_io_err(ErrorSubject::Snapshot(None), ErrorVerb::Read, e))?
                .unwrap_or_default();

        let seq: u64 = read_meta_json::<u64>(&tx, META_SNAPSHOT_SEQ)
            .map_err(|e| storage_io_err(ErrorSubject::Snapshot(None), ErrorVerb::Read, e))?
            .unwrap_or(0)
            .saturating_add(1);
        write_meta_json(&tx, META_SNAPSHOT_SEQ, &seq)
            .map_err(|e| storage_io_err(ErrorSubject::Snapshot(None), ErrorVerb::Write, e))?;

        let data = load_snapshot_data(&tx)
            .map_err(|e| storage_io_err(ErrorSubject::StateMachine, ErrorVerb::Read, e))?;
        let bytes = serde_json::to_vec(&data)
            .map_err(|e| storage_io_err(ErrorSubject::Snapshot(None), ErrorVerb::Write, e))?;

        let snapshot_id = match &last_applied {
            Some(lid) => format!("{}-{}-{}", lid.leader_id, lid.index, seq),
            None => format!("0-0-{seq}"),
        };

        let meta = SnapshotMeta {
            last_log_id: last_applied,
            last_membership,
            snapshot_id,
        };
        let meta_json = serde_json::to_string(&meta)
            .map_err(|e| storage_io_err(ErrorSubject::Snapshot(None), ErrorVerb::Write, e))?;

        tx.execute(
            "INSERT OR REPLACE INTO ha_snapshots (id, meta_json, data_blob) VALUES (1, ?1, ?2)",
            params![meta_json, bytes],
        )
        .map_err(|e| storage_io_err(ErrorSubject::Snapshot(None), ErrorVerb::Write, e))?;

        tx.commit()
            .map_err(|e| storage_io_err(ErrorSubject::Snapshot(None), ErrorVerb::Write, e))?;

        tracing::info!(
            snapshot_id = %meta.snapshot_id,
            last_log = ?meta.last_log_id,
            nodes = data.nodes.len(),
            tasks = data.tasks.len(),
            leases = data.leases.len(),
            policies = data.policies.len(),
            "built coordinator Raft snapshot"
        );

        Ok(Snapshot {
            meta,
            snapshot: Box::new(Cursor::new(bytes)),
        })
    }
}

impl RaftStorage<HaTypeConfig> for SqliteRaftStore {
    type LogReader = SqliteLogReader;
    type SnapshotBuilder = SqliteSnapshotBuilder;

    async fn save_vote(
        &mut self,
        vote: &Vote<HaRaftNodeId>,
    ) -> Result<(), StorageError<HaRaftNodeId>> {
        let guard = lock_db(&self.db)
            .map_err(|e| storage_io_err(ErrorSubject::Vote, ErrorVerb::Write, e))?;
        write_meta_json(&guard.conn, META_VOTE, vote)
            .map_err(|e| storage_io_err(ErrorSubject::Vote, ErrorVerb::Write, e))?;
        Ok(())
    }

    async fn read_vote(&mut self) -> Result<Option<Vote<HaRaftNodeId>>, StorageError<HaRaftNodeId>> {
        let guard = lock_db(&self.db)
            .map_err(|e| storage_io_err(ErrorSubject::Vote, ErrorVerb::Read, e))?;
        read_meta_json(&guard.conn, META_VOTE)
            .map_err(|e| storage_io_err(ErrorSubject::Vote, ErrorVerb::Read, e))
    }

    async fn save_committed(
        &mut self,
        committed: Option<LogId<HaRaftNodeId>>,
    ) -> Result<(), StorageError<HaRaftNodeId>> {
        let guard = lock_db(&self.db)
            .map_err(|e| storage_io_err(ErrorSubject::Store, ErrorVerb::Write, e))?;
        write_meta_json(&guard.conn, META_COMMITTED, &committed)
            .map_err(|e| storage_io_err(ErrorSubject::Store, ErrorVerb::Write, e))?;
        Ok(())
    }

    async fn read_committed(
        &mut self,
    ) -> Result<Option<LogId<HaRaftNodeId>>, StorageError<HaRaftNodeId>> {
        let guard = lock_db(&self.db)
            .map_err(|e| storage_io_err(ErrorSubject::Store, ErrorVerb::Read, e))?;
        Ok(read_meta_json::<Option<LogId<HaRaftNodeId>>>(&guard.conn, META_COMMITTED)
            .map_err(|e| storage_io_err(ErrorSubject::Store, ErrorVerb::Read, e))?
            .flatten())
    }

    async fn get_log_state(&mut self) -> Result<LogState<HaTypeConfig>, StorageError<HaRaftNodeId>> {
        let guard = lock_db(&self.db)
            .map_err(|e| storage_io_err(ErrorSubject::Logs, ErrorVerb::Read, e))?;
        let last_purged_log_id: Option<LogId<HaRaftNodeId>> =
            read_meta_json::<Option<LogId<HaRaftNodeId>>>(&guard.conn, META_LAST_PURGED)
                .map_err(|e| storage_io_err(ErrorSubject::Logs, ErrorVerb::Read, e))?
                .flatten();

        let last_entry_json: Option<String> = guard
            .conn
            .query_row(
                "SELECT entry_json FROM ha_raft_logs ORDER BY log_index DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| storage_io_err(ErrorSubject::Logs, ErrorVerb::Read, e))?;

        let last_log_id = match last_entry_json {
            Some(json) => {
                let entry: Entry<HaTypeConfig> = serde_json::from_str(&json)
                    .map_err(|e| storage_io_err(ErrorSubject::Logs, ErrorVerb::Read, e))?;
                Some(entry.log_id)
            }
            None => last_purged_log_id,
        };

        Ok(LogState {
            last_purged_log_id,
            last_log_id,
        })
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        SqliteLogReader {
            db: Arc::clone(&self.db),
        }
    }

    async fn append_to_log<I>(&mut self, entries: I) -> Result<(), StorageError<HaRaftNodeId>>
    where
        I: IntoIterator<Item = Entry<HaTypeConfig>> + OptionalSend,
    {
        let mut guard = lock_db(&self.db)
            .map_err(|e| storage_io_err(ErrorSubject::Logs, ErrorVerb::Write, e))?;
        let tx = guard
            .conn
            .transaction()
            .map_err(|e| storage_io_err(ErrorSubject::Logs, ErrorVerb::Write, e))?;
        for entry in entries {
            let idx = i64::try_from(entry.log_id.index).map_err(|e| {
                storage_io_err(ErrorSubject::Log(entry.log_id), ErrorVerb::Write, e)
            })?;
            let json = serde_json::to_string(&entry).map_err(|e| {
                storage_io_err(ErrorSubject::Log(entry.log_id), ErrorVerb::Write, e)
            })?;
            tx.execute(
                "INSERT OR REPLACE INTO ha_raft_logs (log_index, entry_json) VALUES (?1, ?2)",
                params![idx, json],
            )
            .map_err(|e| storage_io_err(ErrorSubject::Log(entry.log_id), ErrorVerb::Write, e))?;
        }
        tx.commit()
            .map_err(|e| storage_io_err(ErrorSubject::Logs, ErrorVerb::Write, e))?;
        Ok(())
    }

    async fn delete_conflict_logs_since(
        &mut self,
        log_id: LogId<HaRaftNodeId>,
    ) -> Result<(), StorageError<HaRaftNodeId>> {
        let guard = lock_db(&self.db)
            .map_err(|e| storage_io_err(ErrorSubject::Logs, ErrorVerb::Delete, e))?;
        let idx = i64::try_from(log_id.index)
            .map_err(|e| storage_io_err(ErrorSubject::Log(log_id), ErrorVerb::Delete, e))?;
        guard
            .conn
            .execute("DELETE FROM ha_raft_logs WHERE log_index >= ?1", params![idx])
            .map_err(|e| storage_io_err(ErrorSubject::Logs, ErrorVerb::Delete, e))?;
        tracing::debug!(from_index = log_id.index, "deleted conflicting Raft logs");
        Ok(())
    }

    async fn purge_logs_upto(
        &mut self,
        log_id: LogId<HaRaftNodeId>,
    ) -> Result<(), StorageError<HaRaftNodeId>> {
        let mut guard = lock_db(&self.db)
            .map_err(|e| storage_io_err(ErrorSubject::Logs, ErrorVerb::Delete, e))?;
        let tx = guard
            .conn
            .transaction()
            .map_err(|e| storage_io_err(ErrorSubject::Logs, ErrorVerb::Delete, e))?;
        let idx = i64::try_from(log_id.index)
            .map_err(|e| storage_io_err(ErrorSubject::Log(log_id), ErrorVerb::Delete, e))?;
        write_meta_json(&tx, META_LAST_PURGED, &Some(log_id))
            .map_err(|e| storage_io_err(ErrorSubject::Logs, ErrorVerb::Write, e))?;
        tx.execute("DELETE FROM ha_raft_logs WHERE log_index <= ?1", params![idx])
            .map_err(|e| storage_io_err(ErrorSubject::Logs, ErrorVerb::Delete, e))?;
        tx.commit()
            .map_err(|e| storage_io_err(ErrorSubject::Logs, ErrorVerb::Delete, e))?;
        tracing::debug!(upto_index = log_id.index, "purged Raft logs");
        Ok(())
    }

    async fn last_applied_state(
        &mut self,
    ) -> Result<
        (
            Option<LogId<HaRaftNodeId>>,
            StoredMembership<HaRaftNodeId, BasicNode>,
        ),
        StorageError<HaRaftNodeId>,
    > {
        let guard = lock_db(&self.db)
            .map_err(|e| storage_io_err(ErrorSubject::StateMachine, ErrorVerb::Read, e))?;
        let last_applied: Option<LogId<HaRaftNodeId>> =
            read_meta_json::<Option<LogId<HaRaftNodeId>>>(&guard.conn, META_LAST_APPLIED)
                .map_err(|e| storage_io_err(ErrorSubject::StateMachine, ErrorVerb::Read, e))?
                .flatten();
        let last_membership: StoredMembership<HaRaftNodeId, BasicNode> =
            read_meta_json(&guard.conn, META_LAST_MEMBERSHIP)
                .map_err(|e| storage_io_err(ErrorSubject::StateMachine, ErrorVerb::Read, e))?
                .unwrap_or_default();
        Ok((last_applied, last_membership))
    }

    async fn apply_to_state_machine(
        &mut self,
        entries: &[Entry<HaTypeConfig>],
    ) -> Result<Vec<CoordinatorResponse>, StorageError<HaRaftNodeId>> {
        let mut guard = lock_db(&self.db)
            .map_err(|e| storage_io_err(ErrorSubject::StateMachine, ErrorVerb::Write, e))?;
        let tx = guard
            .conn
            .transaction()
            .map_err(|e| storage_io_err(ErrorSubject::StateMachine, ErrorVerb::Write, e))?;

        let mut responses = Vec::with_capacity(entries.len());
        let mut last_applied: Option<LogId<HaRaftNodeId>> = None;

        for entry in entries {
            last_applied = Some(entry.log_id);
            let resp = match &entry.payload {
                EntryPayload::Blank => CoordinatorResponse::Ok,
                EntryPayload::Membership(membership) => {
                    let stored = StoredMembership::new(Some(entry.log_id), membership.clone());
                    write_meta_json(&tx, META_LAST_MEMBERSHIP, &stored).map_err(|e| {
                        storage_io_err(ErrorSubject::Apply(entry.log_id), ErrorVerb::Write, e)
                    })?;
                    CoordinatorResponse::Ok
                }
                EntryPayload::Normal(cmd) => apply_command_in_tx(&tx, cmd).map_err(|e| {
                    storage_io_err(ErrorSubject::Apply(entry.log_id), ErrorVerb::Write, e)
                })?,
            };
            responses.push(resp);
        }

        if let Some(lid) = last_applied {
            write_meta_json(&tx, META_LAST_APPLIED, &Some(lid))
                .map_err(|e| storage_io_err(ErrorSubject::StateMachine, ErrorVerb::Write, e))?;
        }

        tx.commit()
            .map_err(|e| storage_io_err(ErrorSubject::StateMachine, ErrorVerb::Write, e))?;
        Ok(responses)
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        SqliteSnapshotBuilder {
            db: Arc::clone(&self.db),
        }
    }

    async fn begin_receiving_snapshot(
        &mut self,
    ) -> Result<Box<Cursor<Vec<u8>>>, StorageError<HaRaftNodeId>> {
        Ok(Box::new(Cursor::new(Vec::new())))
    }

    async fn install_snapshot(
        &mut self,
        meta: &SnapshotMeta<HaRaftNodeId, BasicNode>,
        snapshot: Box<Cursor<Vec<u8>>>,
    ) -> Result<(), StorageError<HaRaftNodeId>> {
        let sig = meta.signature();
        let bytes = snapshot.into_inner();
        let data: CoordinatorSnapshotData = serde_json::from_slice(&bytes).map_err(|e| {
            storage_io_err(
                ErrorSubject::Snapshot(Some(sig.clone())),
                ErrorVerb::Read,
                e,
            )
        })?;
        let meta_json = serde_json::to_string(meta).map_err(|e| {
            storage_io_err(
                ErrorSubject::Snapshot(Some(sig.clone())),
                ErrorVerb::Write,
                e,
            )
        })?;

        let mut guard = lock_db(&self.db).map_err(|e| {
            storage_io_err(
                ErrorSubject::Snapshot(Some(sig.clone())),
                ErrorVerb::Write,
                e,
            )
        })?;
        let tx = guard.conn.transaction().map_err(|e| {
            storage_io_err(
                ErrorSubject::Snapshot(Some(sig.clone())),
                ErrorVerb::Write,
                e,
            )
        })?;

        replace_state_machine_tables(&tx, &data).map_err(|e| {
            storage_io_err(
                ErrorSubject::Snapshot(Some(sig.clone())),
                ErrorVerb::Write,
                e,
            )
        })?;
        write_meta_json(&tx, META_LAST_APPLIED, &meta.last_log_id).map_err(|e| {
            storage_io_err(
                ErrorSubject::Snapshot(Some(sig.clone())),
                ErrorVerb::Write,
                e,
            )
        })?;
        write_meta_json(&tx, META_LAST_MEMBERSHIP, &meta.last_membership).map_err(|e| {
            storage_io_err(
                ErrorSubject::Snapshot(Some(sig.clone())),
                ErrorVerb::Write,
                e,
            )
        })?;
        tx.execute(
            "INSERT OR REPLACE INTO ha_snapshots (id, meta_json, data_blob) VALUES (1, ?1, ?2)",
            params![meta_json, bytes],
        )
        .map_err(|e| {
            storage_io_err(
                ErrorSubject::Snapshot(Some(sig.clone())),
                ErrorVerb::Write,
                e,
            )
        })?;

        tx.commit().map_err(|e| {
            storage_io_err(ErrorSubject::Snapshot(Some(sig)), ErrorVerb::Write, e)
        })?;

        tracing::info!(
            snapshot_id = %meta.snapshot_id,
            last_log = ?meta.last_log_id,
            nodes = data.nodes.len(),
            tasks = data.tasks.len(),
            leases = data.leases.len(),
            policies = data.policies.len(),
            "installed coordinator Raft snapshot"
        );
        Ok(())
    }

    async fn get_current_snapshot(
        &mut self,
    ) -> Result<Option<Snapshot<HaTypeConfig>>, StorageError<HaRaftNodeId>> {
        let guard = lock_db(&self.db)
            .map_err(|e| storage_io_err(ErrorSubject::Snapshot(None), ErrorVerb::Read, e))?;
        let row: Option<(String, Vec<u8>)> = guard
            .conn
            .query_row(
                "SELECT meta_json, data_blob FROM ha_snapshots WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| storage_io_err(ErrorSubject::Snapshot(None), ErrorVerb::Read, e))?;

        match row {
            Some((meta_json, data_blob)) => {
                let meta: SnapshotMeta<HaRaftNodeId, BasicNode> = serde_json::from_str(&meta_json)
                    .map_err(|e| storage_io_err(ErrorSubject::Snapshot(None), ErrorVerb::Read, e))?;
                Ok(Some(Snapshot {
                    meta,
                    snapshot: Box::new(Cursor::new(data_blob)),
                }))
            }
            None => Ok(None),
        }
    }
}

/// In-process Raft RPC router implementing [`RaftNetworkFactory`] and
/// [`RaftNetwork`] for multi-node coordinator clusters and deterministic tests.
#[derive(Clone, Default)]
pub struct InMemoryRaftRouter {
    peers: Arc<Mutex<BTreeMap<HaRaftNodeId, HaRaft>>>,
}

impl InMemoryRaftRouter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, id: HaRaftNodeId, raft: HaRaft) -> Result<(), HaRaftError> {
        let mut guard = self
            .peers
            .lock()
            .map_err(|e| HaRaftError::LockPoisoned(e.to_string()))?;
        guard.insert(id, raft);
        Ok(())
    }

    pub fn remove(&self, id: HaRaftNodeId) -> Result<Option<HaRaft>, HaRaftError> {
        let mut guard = self
            .peers
            .lock()
            .map_err(|e| HaRaftError::LockPoisoned(e.to_string()))?;
        Ok(guard.remove(&id))
    }

    fn get_peer(&self, target: HaRaftNodeId) -> Option<HaRaft> {
        self.peers.lock().ok().and_then(|g| g.get(&target).cloned())
    }
}

/// Connection wrapper produced by [`InMemoryRaftRouter`].
pub struct InMemoryRaftConnection {
    target: HaRaftNodeId,
    target_node: BasicNode,
    router: InMemoryRaftRouter,
}

impl RaftNetworkFactory<HaTypeConfig> for InMemoryRaftRouter {
    type Network = InMemoryRaftConnection;

    async fn new_client(&mut self, target: HaRaftNodeId, node: &BasicNode) -> Self::Network {
        InMemoryRaftConnection {
            target,
            target_node: node.clone(),
            router: self.clone(),
        }
    }
}

impl RaftNetwork<HaTypeConfig> for InMemoryRaftConnection {
    async fn append_entries(
        &mut self,
        rpc: AppendEntriesRequest<HaTypeConfig>,
        _option: RPCOption,
    ) -> Result<
        AppendEntriesResponse<HaRaftNodeId>,
        RPCError<HaRaftNodeId, BasicNode, RaftError<HaRaftNodeId>>,
    > {
        let Some(peer) = self.router.get_peer(self.target) else {
            let err = std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                format!("peer {} unreachable", self.target),
            );
            return Err(RPCError::Unreachable(Unreachable::new(&err)));
        };
        peer.append_entries(rpc).await.map_err(|e| {
            RPCError::RemoteError(RemoteError::new_with_node(
                self.target,
                self.target_node.clone(),
                e,
            ))
        })
    }

    async fn install_snapshot(
        &mut self,
        rpc: InstallSnapshotRequest<HaTypeConfig>,
        _option: RPCOption,
    ) -> Result<
        InstallSnapshotResponse<HaRaftNodeId>,
        RPCError<HaRaftNodeId, BasicNode, RaftError<HaRaftNodeId, InstallSnapshotError>>,
    > {
        let Some(peer) = self.router.get_peer(self.target) else {
            let err = std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                format!("peer {} unreachable", self.target),
            );
            return Err(RPCError::Unreachable(Unreachable::new(&err)));
        };
        peer.install_snapshot(rpc).await.map_err(|e| {
            RPCError::RemoteError(RemoteError::new_with_node(
                self.target,
                self.target_node.clone(),
                e,
            ))
        })
    }

    async fn vote(
        &mut self,
        rpc: VoteRequest<HaRaftNodeId>,
        _option: RPCOption,
    ) -> Result<
        VoteResponse<HaRaftNodeId>,
        RPCError<HaRaftNodeId, BasicNode, RaftError<HaRaftNodeId>>,
    > {
        let Some(peer) = self.router.get_peer(self.target) else {
            let err = std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                format!("peer {} unreachable", self.target),
            );
            return Err(RPCError::Network(NetworkError::new(&err)));
        };
        peer.vote(rpc).await.map_err(|e| {
            RPCError::RemoteError(RemoteError::new_with_node(
                self.target,
                self.target_node.clone(),
                e,
            ))
        })
    }
}
