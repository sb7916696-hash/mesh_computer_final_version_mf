-- Mesh-Compute initial schema
-- See docs/architecture/ for schema rationale

PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;

CREATE TABLE IF NOT EXISTS schema_metadata (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

INSERT INTO schema_metadata(key, value) VALUES ('schema_version', '1')
ON CONFLICT(key) DO UPDATE SET value = excluded.value;

CREATE TABLE IF NOT EXISTS clusters (
    cluster_id TEXT PRIMARY KEY,
    room_name TEXT NOT NULL,
    owner_node_id TEXT NOT NULL,
    governance_mode TEXT NOT NULL
        CHECK (governance_mode IN ('MASTER_SLAVE', 'DEMOCRACY')),
    protocol_version INTEGER NOT NULL DEFAULT 1,
    status TEXT NOT NULL DEFAULT 'active',
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS nodes (
    node_id TEXT PRIMARY KEY,
    cluster_id TEXT NOT NULL,
    display_name TEXT NOT NULL,
    role TEXT NOT NULL
        CHECK (role IN ('COORDINATOR', 'WORKER', 'HYBRID')),
    os_name TEXT NOT NULL,
    os_version TEXT,
    architecture TEXT NOT NULL,
    hostname TEXT,
    trust_state TEXT NOT NULL DEFAULT 'pending',
    status TEXT NOT NULL DEFAULT 'offline',
    public_key TEXT,
    certificate_fingerprint TEXT,
    capabilities_json TEXT NOT NULL DEFAULT '{}',
    telemetry_json TEXT NOT NULL DEFAULT '{}',
    last_seen_at_ms INTEGER,
    disconnected_at_ms INTEGER,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    FOREIGN KEY (cluster_id) REFERENCES clusters(cluster_id)
);

CREATE TABLE IF NOT EXISTS node_capabilities (
    capability_id TEXT PRIMARY KEY,
    node_id TEXT NOT NULL,
    capability_type TEXT NOT NULL,
    capability_name TEXT NOT NULL,
    capability_version TEXT,
    capability_json TEXT NOT NULL DEFAULT '{}',
    detected_at_ms INTEGER NOT NULL,
    FOREIGN KEY (node_id) REFERENCES nodes(node_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS node_sessions (
    session_id TEXT PRIMARY KEY,
    node_id TEXT NOT NULL,
    connection_state TEXT NOT NULL,
    remote_endpoint TEXT,
    protocol_version INTEGER NOT NULL,
    connected_at_ms INTEGER NOT NULL,
    last_activity_at_ms INTEGER NOT NULL,
    disconnected_at_ms INTEGER,
    FOREIGN KEY (node_id) REFERENCES nodes(node_id)
);

CREATE TABLE IF NOT EXISTS tasks (
    task_id TEXT PRIMARY KEY,
    cluster_id TEXT NOT NULL,
    submitter_node_id TEXT NOT NULL,
    workload_type TEXT NOT NULL,
    -- Human-readable label the submitter gave the task. Nullable so databases
    -- created before this column existed keep working; the daemon falls back
    -- to "<workload_type> task".
    name TEXT,
    execution_mode TEXT NOT NULL,
    runtime_id TEXT,
    state TEXT NOT NULL,
    priority INTEGER NOT NULL DEFAULT 5,
    idempotency_key TEXT,
    -- Device the scheduler picked, plus the display name at that moment.
    -- The name is snapshotted because remote nodes are not re-registered on
    -- restart, so a live lookup would come back empty.
    assigned_node_id TEXT,
    assigned_node_name TEXT,
    requirements_json TEXT NOT NULL DEFAULT '{}',
    input_manifest_json TEXT NOT NULL DEFAULT '{}',
    output_manifest_json TEXT NOT NULL DEFAULT '{}',
    retry_policy_json TEXT NOT NULL DEFAULT '{}',
    security_policy_json TEXT NOT NULL DEFAULT '{}',
    progress REAL NOT NULL DEFAULT 0
        CHECK (progress >= 0 AND progress <= 1),
    -- How many times a worker started executing this task. Incremented in
    -- `claim_next`, not when the scheduler assigns it.
    attempts INTEGER NOT NULL DEFAULT 0,
    offload_reason TEXT,
    estimated_local_ms INTEGER,
    estimated_remote_ms INTEGER,
    actual_duration_ms INTEGER,
    notified_once INTEGER NOT NULL DEFAULT 0
        CHECK (notified_once IN (0, 1)),
    max_retries INTEGER NOT NULL DEFAULT 2,
    deadline_at_ms INTEGER,
    created_at_ms INTEGER NOT NULL,
    started_at_ms INTEGER,
    completed_at_ms INTEGER,
    updated_at_ms INTEGER NOT NULL,
    FOREIGN KEY (cluster_id) REFERENCES clusters(cluster_id),
    FOREIGN KEY (submitter_node_id) REFERENCES nodes(node_id),
    UNIQUE (cluster_id, idempotency_key)
);

CREATE TABLE IF NOT EXISTS task_chunks (
    chunk_id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL,
    chunk_index INTEGER NOT NULL,
    state TEXT NOT NULL DEFAULT 'pending',
    assigned_node_id TEXT,
    input_artifact_id TEXT,
    output_artifact_id TEXT,
    checkpoint_artifact_id TEXT,
    input_bytes INTEGER NOT NULL DEFAULT 0,
    output_bytes INTEGER NOT NULL DEFAULT 0,
    progress REAL NOT NULL DEFAULT 0
        CHECK (progress >= 0 AND progress <= 1),
    attempt_number INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL,
    started_at_ms INTEGER,
    completed_at_ms INTEGER,
    updated_at_ms INTEGER NOT NULL,
    FOREIGN KEY (task_id) REFERENCES tasks(task_id) ON DELETE CASCADE,
    FOREIGN KEY (assigned_node_id) REFERENCES nodes(node_id),
    UNIQUE (task_id, chunk_index)
);

CREATE TABLE IF NOT EXISTS task_attempts (
    attempt_id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL,
    chunk_id TEXT,
    worker_node_id TEXT NOT NULL,
    attempt_number INTEGER NOT NULL,
    fencing_token INTEGER NOT NULL,
    state TEXT NOT NULL,
    started_at_ms INTEGER,
    ended_at_ms INTEGER,
    error_code TEXT,
    error_message TEXT,
    metrics_json TEXT NOT NULL DEFAULT '{}',
    FOREIGN KEY (task_id) REFERENCES tasks(task_id),
    FOREIGN KEY (chunk_id) REFERENCES task_chunks(chunk_id),
    FOREIGN KEY (worker_node_id) REFERENCES nodes(node_id)
);

CREATE TABLE IF NOT EXISTS worker_leases (
    lease_id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL,
    chunk_id TEXT NOT NULL,
    worker_node_id TEXT NOT NULL,
    fencing_token INTEGER NOT NULL,
    state TEXT NOT NULL,
    issued_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    renewed_at_ms INTEGER,
    released_at_ms INTEGER,
    FOREIGN KEY (task_id) REFERENCES tasks(task_id),
    FOREIGN KEY (chunk_id) REFERENCES task_chunks(chunk_id),
    FOREIGN KEY (worker_node_id) REFERENCES nodes(node_id)
);

CREATE TABLE IF NOT EXISTS task_events (
    event_id INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id TEXT NOT NULL,
    node_id TEXT,
    event_type TEXT NOT NULL,
    event_payload_json TEXT NOT NULL DEFAULT '{}',
    created_at_ms INTEGER NOT NULL,
    FOREIGN KEY (task_id) REFERENCES tasks(task_id),
    FOREIGN KEY (node_id) REFERENCES nodes(node_id)
);

CREATE TABLE IF NOT EXISTS artifacts (
    artifact_id TEXT PRIMARY KEY,
    task_id TEXT,
    owner_node_id TEXT NOT NULL,
    artifact_type TEXT NOT NULL,
    storage_uri TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    retention_until_ms INTEGER,
    created_at_ms INTEGER NOT NULL,
    FOREIGN KEY (task_id) REFERENCES tasks(task_id),
    FOREIGN KEY (owner_node_id) REFERENCES nodes(node_id)
);

CREATE TABLE IF NOT EXISTS notification_outbox (
    notification_id TEXT PRIMARY KEY,
    event_key TEXT NOT NULL UNIQUE,
    task_id TEXT,
    notification_type TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    delivery_state TEXT NOT NULL DEFAULT 'pending',
    attempt_count INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL,
    delivered_at_ms INTEGER,
    last_error TEXT,
    FOREIGN KEY (task_id) REFERENCES tasks(task_id)
);

CREATE TABLE IF NOT EXISTS pairing_sessions (
    pairing_id TEXT PRIMARY KEY,
    cluster_id TEXT NOT NULL,
    state TEXT NOT NULL,
    verifier_hash TEXT,
    peer_node_id TEXT,
    peer_fingerprint TEXT,
    created_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    failed_attempts INTEGER NOT NULL DEFAULT 0,
    completed_at_ms INTEGER,
    FOREIGN KEY (cluster_id) REFERENCES clusters(cluster_id)
);

CREATE TABLE IF NOT EXISTS port_conflict_audit (
    audit_id INTEGER PRIMARY KEY AUTOINCREMENT,
    node_id TEXT,
    service_name TEXT NOT NULL,
    protocol TEXT NOT NULL,
    requested_port INTEGER NOT NULL,
    selected_port INTEGER NOT NULL,
    conflict_reason TEXT,
    selection_method TEXT,
    created_at_ms INTEGER NOT NULL,
    FOREIGN KEY (node_id) REFERENCES nodes(node_id)
);

CREATE TABLE IF NOT EXISTS node_metrics (
    metric_id INTEGER PRIMARY KEY AUTOINCREMENT,
    node_id TEXT NOT NULL,
    sampled_at_ms INTEGER NOT NULL,
    metrics_json TEXT NOT NULL,
    FOREIGN KEY (node_id) REFERENCES nodes(node_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS task_dependencies (
    task_id TEXT NOT NULL,
    depends_on_task_id TEXT NOT NULL,
    PRIMARY KEY (task_id, depends_on_task_id),
    FOREIGN KEY (task_id) REFERENCES tasks(task_id),
    FOREIGN KEY (depends_on_task_id) REFERENCES tasks(task_id)
);

CREATE TABLE IF NOT EXISTS scheduling_decisions (
    decision_id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL,
    algorithm_name TEXT NOT NULL,
    algorithm_version TEXT NOT NULL,
    selected_strategy TEXT NOT NULL,
    selected_node_id TEXT,
    estimated_local_ms INTEGER,
    estimated_remote_ms INTEGER,
    estimated_transfer_ms INTEGER,
    predicted_completion_ms INTEGER,
    confidence REAL,
    decision_reason TEXT,
    candidate_scores_json TEXT NOT NULL DEFAULT '{}',
    created_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS resource_reservations (
    reservation_id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL,
    node_id TEXT NOT NULL,
    cpu_millis INTEGER NOT NULL DEFAULT 0,
    memory_bytes INTEGER NOT NULL DEFAULT 0,
    vram_bytes INTEGER NOT NULL DEFAULT 0,
    storage_bytes INTEGER NOT NULL DEFAULT 0,
    gpu_device_ids_json TEXT NOT NULL DEFAULT '[]',
    state TEXT NOT NULL,
    fencing_token INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER,
    released_at_ms INTEGER
);

CREATE INDEX IF NOT EXISTS idx_nodes_cluster_status ON nodes(cluster_id, status);
CREATE INDEX IF NOT EXISTS idx_nodes_last_seen ON nodes(last_seen_at_ms);
CREATE INDEX IF NOT EXISTS idx_tasks_cluster_state ON tasks(cluster_id, state);
CREATE INDEX IF NOT EXISTS idx_tasks_created ON tasks(created_at_ms);
CREATE INDEX IF NOT EXISTS idx_chunks_task_state ON task_chunks(task_id, state);
CREATE INDEX IF NOT EXISTS idx_chunks_worker_state ON task_chunks(assigned_node_id, state);
CREATE INDEX IF NOT EXISTS idx_attempts_task ON task_attempts(task_id);
CREATE INDEX IF NOT EXISTS idx_leases_expiry ON worker_leases(state, expires_at_ms);
CREATE INDEX IF NOT EXISTS idx_events_task_time ON task_events(task_id, created_at_ms);
CREATE INDEX IF NOT EXISTS idx_artifacts_task ON artifacts(task_id);
CREATE INDEX IF NOT EXISTS idx_outbox_state ON notification_outbox(delivery_state, created_at_ms);
CREATE INDEX IF NOT EXISTS idx_pairing_expiry ON pairing_sessions(expires_at_ms);
CREATE INDEX IF NOT EXISTS idx_metrics_node_time ON node_metrics(node_id, sampled_at_ms);
CREATE INDEX IF NOT EXISTS idx_decisions_task ON scheduling_decisions(task_id);
CREATE INDEX IF NOT EXISTS idx_reservations_node_state ON resource_reservations(node_id, state);
CREATE INDEX IF NOT EXISTS idx_reservations_expiry ON resource_reservations(state, expires_at_ms);

-- Partial unique index: only one active lease per task chunk
CREATE UNIQUE INDEX IF NOT EXISTS idx_leases_active_chunk
ON worker_leases(chunk_id) WHERE state IN ('issued', 'active', 'renewed');
