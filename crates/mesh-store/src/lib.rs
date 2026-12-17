use rusqlite::{Connection, OpenFlags};
use std::path::Path;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NodeRecord {
    pub node_id: String,
    pub cluster_id: String,
    pub display_name: String,
    pub role: String,
    pub os_name: String,
    pub os_version: Option<String>,
    pub architecture: String,
    pub hostname: Option<String>,
    pub trust_state: String,
    pub status: String,
    pub public_key: Option<String>,
    pub certificate_fingerprint: Option<String>,
    pub capabilities_json: String,
    pub telemetry_json: String,
    pub last_seen_at_ms: Option<i64>,
    pub disconnected_at_ms: Option<i64>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NodeSessionRecord {
    pub session_id: String,
    pub node_id: String,
    pub connection_state: String,
    pub remote_endpoint: Option<String>,
    pub protocol_version: i64,
    pub connected_at_ms: i64,
    pub last_activity_at_ms: i64,
    pub disconnected_at_ms: Option<i64>,
}

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        // Apply pragmas
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;",
        )?;
        Ok(Self { conn })
    }

    pub fn open_in_memory() -> Result<Self, StoreError> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )?;
        Ok(Self { conn })
    }

    pub fn migrate(&self, sql: &str) -> Result<(), StoreError> {
        self.conn.execute_batch(sql)?;
        Ok(())
    }

    pub fn schema_version(&self) -> Result<Option<String>, StoreError> {
        let mut stmt = self
            .conn
            .prepare("SELECT value FROM schema_metadata WHERE key = 'schema_version'")?;
        let mut rows = stmt.query([])?;
        if let Some(row) = rows.next()? {
            Ok(Some(row.get(0)?))
        } else {
            Ok(None)
        }
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    pub fn execute(&self, sql: &str, params: &[&dyn rusqlite::ToSql]) -> Result<usize, StoreError> {
        Ok(self.conn.execute(sql, params)?)
    }

    pub fn query_count(&self, sql: &str) -> Result<i64, StoreError> {
        let mut stmt = self.conn.prepare(sql)?;
        let count: i64 = stmt.query_row([], |r| r.get(0))?;
        Ok(count)
    }

    pub fn insert_node(&self, node: &NodeRecord) -> Result<(), StoreError> {
        self.conn.execute(
            "INSERT INTO nodes (node_id, cluster_id, display_name, role, os_name, os_version, \
             architecture, hostname, trust_state, status, public_key, certificate_fingerprint, \
             capabilities_json, telemetry_json, last_seen_at_ms, disconnected_at_ms, \
             created_at_ms, updated_at_ms) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
            rusqlite::params![
                node.node_id,
                node.cluster_id,
                node.display_name,
                node.role,
                node.os_name,
                node.os_version,
                node.architecture,
                node.hostname,
                node.trust_state,
                node.status,
                node.public_key,
                node.certificate_fingerprint,
                node.capabilities_json,
                node.telemetry_json,
                node.last_seen_at_ms,
                node.disconnected_at_ms,
                node.created_at_ms,
                node.updated_at_ms,
            ],
        )?;
        Ok(())
    }

    pub fn update_node_status(&self, node_id: &str, status: &str) -> Result<(), StoreError> {
        let now = chrono::Utc::now().timestamp_millis();
        self.conn.execute(
            "UPDATE nodes SET status = ?1, updated_at_ms = ?2 WHERE node_id = ?3",
            rusqlite::params![status, now, node_id],
        )?;
        Ok(())
    }

    pub fn update_node_telemetry(&self, node_id: &str, telemetry_json: &str) -> Result<(), StoreError> {
        let now = chrono::Utc::now().timestamp_millis();
        self.conn.execute(
            "UPDATE nodes SET telemetry_json = ?1, updated_at_ms = ?2 WHERE node_id = ?3",
            rusqlite::params![telemetry_json, now, node_id],
        )?;
        Ok(())
    }

    pub fn get_node(&self, node_id: &str) -> Result<Option<NodeRecord>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT node_id, cluster_id, display_name, role, os_name, os_version, architecture, \
             hostname, trust_state, status, public_key, certificate_fingerprint, capabilities_json, \
             telemetry_json, last_seen_at_ms, disconnected_at_ms, created_at_ms, updated_at_ms \
             FROM nodes WHERE node_id = ?1",
        )?;
        let mut rows = stmt.query(rusqlite::params![node_id])?;
        if let Some(row) = rows.next()? {
            Ok(Some(row_to_node(row)?))
        } else {
            Ok(None)
        }
    }

    pub fn list_nodes(&self) -> Result<Vec<NodeRecord>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT node_id, cluster_id, display_name, role, os_name, os_version, architecture, \
             hostname, trust_state, status, public_key, certificate_fingerprint, capabilities_json, \
             telemetry_json, last_seen_at_ms, disconnected_at_ms, created_at_ms, updated_at_ms \
             FROM nodes ORDER BY node_id",
        )?;
        let mut rows = stmt.query([])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            out.push(row_to_node(row)?);
        }
        Ok(out)
    }

    pub fn insert_node_session(&self, session: &NodeSessionRecord) -> Result<(), StoreError> {
        self.conn.execute(
            "INSERT INTO node_sessions (session_id, node_id, connection_state, remote_endpoint, \
             protocol_version, connected_at_ms, last_activity_at_ms, disconnected_at_ms) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                session.session_id,
                session.node_id,
                session.connection_state,
                session.remote_endpoint,
                session.protocol_version,
                session.connected_at_ms,
                session.last_activity_at_ms,
                session.disconnected_at_ms,
            ],
        )?;
        Ok(())
    }

    pub fn update_session_activity(&self, session_id: &str, last_activity_at_ms: i64) -> Result<(), StoreError> {
        self.conn.execute(
            "UPDATE node_sessions SET last_activity_at_ms = ?1 WHERE session_id = ?2",
            rusqlite::params![last_activity_at_ms, session_id],
        )?;
        Ok(())
    }
}

fn row_to_node(row: &rusqlite::Row<'_>) -> Result<NodeRecord, rusqlite::Error> {
    Ok(NodeRecord {
        node_id: row.get(0)?,
        cluster_id: row.get(1)?,
        display_name: row.get(2)?,
        role: row.get(3)?,
        os_name: row.get(4)?,
        os_version: row.get(5)?,
        architecture: row.get(6)?,
        hostname: row.get(7)?,
        trust_state: row.get(8)?,
        status: row.get(9)?,
        public_key: row.get(10)?,
        certificate_fingerprint: row.get(11)?,
        capabilities_json: row.get(12)?,
        telemetry_json: row.get(13)?,
        last_seen_at_ms: row.get(14)?,
        disconnected_at_ms: row.get(15)?,
        created_at_ms: row.get(16)?,
        updated_at_ms: row.get(17)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCHEMA: &str = include_str!("../../../migrations/001_initial_schema.sql");

    fn setup() -> Store {
        let store = Store::open_in_memory().unwrap();
        store.migrate(SCHEMA).unwrap();
        // insert a cluster for FK
        store
            .execute(
                "INSERT INTO clusters (cluster_id, room_name, owner_node_id, governance_mode, created_at_ms, updated_at_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                &[&"c1" as &dyn rusqlite::ToSql, &"room" as &dyn rusqlite::ToSql, &"n1" as &dyn rusqlite::ToSql, &"MASTER_SLAVE" as &dyn rusqlite::ToSql, &1i64 as &dyn rusqlite::ToSql, &1i64 as &dyn rusqlite::ToSql],
            )
            .unwrap();
        store
    }

    fn sample_node(id: &str) -> NodeRecord {
        NodeRecord {
            node_id: id.to_string(),
            cluster_id: "c1".to_string(),
            display_name: "node".to_string(),
            role: "WORKER".to_string(),
            os_name: "linux".to_string(),
            os_version: Some("1.0".to_string()),
            architecture: "x86_64".to_string(),
            hostname: Some("host".to_string()),
            trust_state: "pending".to_string(),
            status: "offline".to_string(),
            public_key: None,
            certificate_fingerprint: None,
            capabilities_json: "{}".to_string(),
            telemetry_json: "{}".to_string(),
            last_seen_at_ms: None,
            disconnected_at_ms: None,
            created_at_ms: 1,
            updated_at_ms: 1,
        }
    }

    #[test]
    fn insert_and_get_node() {
        let store = setup();
        let node = sample_node("n1");
        store.insert_node(&node).unwrap();
        let got = store.get_node("n1").unwrap().unwrap();
        assert_eq!(got, node);
    }

    #[test]
    fn list_nodes() {
        let store = setup();
        store.insert_node(&sample_node("n1")).unwrap();
        store.insert_node(&sample_node("n2")).unwrap();
        let nodes = store.list_nodes().unwrap();
        assert_eq!(nodes.len(), 2);
    }

    #[test]
    fn update_node_status() {
        let store = setup();
        store.insert_node(&sample_node("n1")).unwrap();
        store.update_node_status("n1", "online").unwrap();
        let got = store.get_node("n1").unwrap().unwrap();
        assert_eq!(got.status, "online");
    }

    #[test]
    fn update_node_telemetry() {
        let store = setup();
        store.insert_node(&sample_node("n1")).unwrap();
        store.update_node_telemetry("n1", "{\"cpu\":1}").unwrap();
        let got = store.get_node("n1").unwrap().unwrap();
        assert_eq!(got.telemetry_json, "{\"cpu\":1}");
    }

    #[test]
    fn get_missing_node() {
        let store = setup();
        assert!(store.get_node("nope").unwrap().is_none());
    }

    #[test]
    fn insert_and_update_session() {
        let store = setup();
        store.insert_node(&sample_node("n1")).unwrap();
        let session = NodeSessionRecord {
            session_id: "s1".to_string(),
            node_id: "n1".to_string(),
            connection_state: "connected".to_string(),
            remote_endpoint: Some("127.0.0.1".to_string()),
            protocol_version: 1,
            connected_at_ms: 10,
            last_activity_at_ms: 10,
            disconnected_at_ms: None,
        };
        store.insert_node_session(&session).unwrap();
        store.update_session_activity("s1", 20).unwrap();
        let count: i64 = store
            .connection()
            .query_row("SELECT last_activity_at_ms FROM node_sessions WHERE session_id = 's1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 20);
    }
}