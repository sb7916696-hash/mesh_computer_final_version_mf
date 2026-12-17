-- Mesh-Compute schema v2: origin ownership, fencing and restore bookkeeping.
--
-- These columns let a task keep the decision that produced it, the attempt and
-- lease that currently own it, and the state of the files moving in and out of
-- it. They are additive: existing rows keep every value they already had and
-- take the column default for the new ones. Nothing is dropped or rebuilt.
--
-- SQLite has no `ADD COLUMN IF NOT EXISTS`, so `AppState::open` applies these
-- statements one at a time through a tolerant helper: a "duplicate column name"
-- failure means this database already has the column and is skipped.

-- The node that owns this task's result. Long term this is not the same as the
-- submitter: work can be submitted on behalf of another device, and a task can
-- be re-homed when an origin rejoins the network under a new coordinator.
ALTER TABLE tasks ADD COLUMN origin_node_id TEXT;

-- The admission decision the origin reached before handing the work over, so
-- the reason a task left its origin is auditable after the fact.
ALTER TABLE tasks ADD COLUMN admission_decision_json TEXT;
-- The human-readable half of that decision, duplicated for cheap queries.
ALTER TABLE tasks ADD COLUMN admission_reason TEXT;

-- The current execution attempt and the lease that authorises it. Both change
-- on every claim; the fencing token below is what makes an old attempt unable
-- to finish work that has since been re-issued.
ALTER TABLE tasks ADD COLUMN attempt_id TEXT;
ALTER TABLE tasks ADD COLUMN lease_id TEXT;
ALTER TABLE tasks ADD COLUMN fencing_token INTEGER NOT NULL DEFAULT 0;

-- Restore / transfer bookkeeping, read by the origin when a task finishes.
-- `none` means no attempt has been made yet; other values are written by the
-- coordinator (`pending`, `restored`, `failed`, `complete`).
ALTER TABLE tasks ADD COLUMN restore_state TEXT NOT NULL DEFAULT 'none';
ALTER TABLE tasks ADD COLUMN input_transfer_state TEXT NOT NULL DEFAULT 'none';
ALTER TABLE tasks ADD COLUMN output_transfer_state TEXT NOT NULL DEFAULT 'none';
ALTER TABLE tasks ADD COLUMN input_bytes INTEGER NOT NULL DEFAULT 0;
ALTER TABLE tasks ADD COLUMN output_bytes INTEGER NOT NULL DEFAULT 0;
-- JSON array of artifact names the origin expects back.
ALTER TABLE tasks ADD COLUMN output_paths_json TEXT NOT NULL DEFAULT '[]';

-- "Which of my tasks are still open?" is the origin's main query.
CREATE INDEX IF NOT EXISTS idx_tasks_origin ON tasks(origin_node_id, state);

INSERT INTO schema_metadata(key, value) VALUES ('schema_version', '2')
ON CONFLICT(key) DO UPDATE SET value = excluded.value;
