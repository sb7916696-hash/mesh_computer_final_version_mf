//! Mesh-Compute notification subsystem.
//!
//! A durable, deduplicated notification outbox plus the event type that the
//! daemon and the origin agent exchange.
//!
//! # One offload, one notification
//!
//! A single offload produces exactly **one** logical [`NotificationEvent`]. It
//! carries the device, the strategy, the reason, the aggregate transfer
//! progress, the byte counters and the latency - not a stream of per-chunk or
//! per-frame updates. Anything that wants to report finer detail belongs in the
//! task event feed, not here.
//!
//! `event_id` is the stable dedupe key (see [`NotificationEvent::stable_id`]).
//! It is the primary key of the outbox, so a replayed event - after a crash, a
//! reconnect or a restart - is never queued again and never announced twice.
//!
//! # Why a separate table
//!
//! The main schema (`migrations/001_initial_schema.sql`) already has a
//! `notification_outbox` table, but its shape does not fit a standalone
//! delivery queue:
//!
//! * it has `FOREIGN KEY (task_id) REFERENCES tasks(task_id)`, and a delivery
//!   queue must accept an `admission_refused` event for work that never became
//!   a task;
//! * it has no `next_attempt_ms`, so retry backoff cannot be scheduled, and no
//!   `channel`, so the report of what actually delivered has nowhere to live;
//! * its primary key is a surrogate `notification_id` while the dedupe key is
//!   only a UNIQUE column.
//!
//! [`Outbox`] therefore owns `notification_delivery_outbox` in its own SQLite
//! file (WAL, 5 s busy timeout) and can be opened by any process, with or
//! without the main database.
//!
//! # Compatibility note
//!
//! This module used to expose an in-memory `NotificationEngine` /
//! `NotificationOutbox`. Nothing in the workspace imported them (only the
//! `mesh-agent` Cargo manifest lists this crate, and only as an unused
//! dependency), so they have been replaced by the durable [`Outbox`], which
//! provides the same dedupe guarantee and survives restarts.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use thiserror::Error;

/// Retries after which an event is parked as `failed` and never retried again.
pub const MAX_ATTEMPTS: u32 = 5;

/// Retry delays in milliseconds: 5 s, 15 s, 60 s, 5 min, 15 min.
pub const BACKOFF_STEPS_MS: [i64; 5] = [5_000, 15_000, 60_000, 300_000, 900_000];

/// Delay before retry number `attempts` (1-based). The sequence is
/// 5 s, 15 s, 60 s, 300 s, 900 s and then stays at 900 s.
///
/// `attempts == 0` (the first retry after the initial delivery failed) maps to
/// the first step so a caller cannot accidentally schedule an instant retry.
pub fn backoff_ms(attempts: u32) -> i64 {
    if attempts == 0 {
        return BACKOFF_STEPS_MS[0];
    }
    let idx = (attempts as usize - 1).min(BACKOFF_STEPS_MS.len() - 1);
    BACKOFF_STEPS_MS[idx]
}

/// Milliseconds since the Unix epoch, the clock every timestamp here uses.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// The transitions worth announcing to a person.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationKind {
    Offloaded,
    Completed,
    Failed,
    Restored,
    Paired,
    AdmissionRefused,
}

impl NotificationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Offloaded => "offloaded",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Restored => "restored",
            Self::Paired => "paired",
            Self::AdmissionRefused => "admission_refused",
        }
    }

    /// Parse the wire form. Unknown strings are rejected so a typo cannot
    /// silently create a second dedupe key for the same transition.
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "offloaded" => Self::Offloaded,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "restored" => Self::Restored,
            "paired" => Self::Paired,
            "admission_refused" => Self::AdmissionRefused,
            _ => return None,
        })
    }
}

impl std::fmt::Display for NotificationKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<NotificationKind> for String {
    fn from(kind: NotificationKind) -> Self {
        kind.as_str().to_string()
    }
}

/// One logical notification: what happened, where, why, and what it cost.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NotificationEvent {
    /// Stable dedupe key. See [`NotificationEvent::stable_id`].
    pub event_id: String,
    /// Task this refers to. `None` for events that never became a task
    /// (for example an admission refusal).
    #[serde(default)]
    pub task_id: Option<String>,
    pub kind: NotificationKind,
    pub title: String,
    pub body: String,
    /// Device that ran (or was asked to run) the work.
    #[serde(default)]
    pub device: Option<String>,
    /// Scheduler strategy, e.g. `remote` / `local`.
    #[serde(default)]
    pub strategy: Option<String>,
    /// Why the scheduler chose that strategy.
    #[serde(default)]
    pub reason: Option<String>,
    /// Aggregate progress of the transfer this notification reports,
    /// 0.0 - 1.0. One number, not a per-chunk stream.
    #[serde(default)]
    pub progress: Option<f32>,
    #[serde(default)]
    pub bytes_in: u64,
    #[serde(default)]
    pub bytes_out: u64,
    #[serde(default)]
    pub latency_ms: u64,
    /// Creation time, ms since the Unix epoch.
    pub created_ms: i64,
}

impl NotificationEvent {
    /// The stable dedupe key for one transition of one task.
    ///
    /// Deriving the id (instead of generating a UUID) is what makes replay
    /// safe: the same `(task, kind)` always maps to the same outbox row, so a
    /// second announcement is dropped by the primary key even after a restart.
    /// Events that have no task (admission refusals) pass the refusal's own
    /// stable subject as `task_id`.
    pub fn stable_id(task_id: &str, kind: NotificationKind) -> String {
        format!("{}:{}", kind.as_str(), task_id)
    }

    /// Build an event with the required text and defaults for everything else.
    pub fn new(
        task_id: Option<String>,
        kind: NotificationKind,
        title: impl Into<String>,
        body: impl Into<String>,
        created_ms: i64,
    ) -> Self {
        let event_id = match task_id.as_deref() {
            Some(task) => Self::stable_id(task, kind),
            None => format!("{}:{}", kind.as_str(), created_ms),
        };
        Self {
            event_id,
            task_id,
            kind,
            title: title.into(),
            body: body.into(),
            device: None,
            strategy: None,
            reason: None,
            progress: None,
            bytes_in: 0,
            bytes_out: 0,
            latency_ms: 0,
            created_ms,
        }
    }
}

/// Delivery state of an outbox row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboxState {
    Pending,
    Delivered,
    Failed,
}

impl OutboxState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Delivered => "delivered",
            Self::Failed => "failed",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "pending" => Self::Pending,
            "delivered" => Self::Delivered,
            "failed" => Self::Failed,
            _ => return None,
        })
    }
}

#[derive(Debug, Error)]
pub enum OutboxError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid notification payload: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid notification event: {0}")]
    Invalid(String),
    #[error("notification not found: {0}")]
    NotFound(String),
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS notification_delivery_outbox (
    event_id TEXT PRIMARY KEY,
    payload_json TEXT NOT NULL,
    state TEXT NOT NULL
        CHECK (state IN ('pending', 'delivered', 'failed')),
    attempts INTEGER NOT NULL DEFAULT 0,
    next_attempt_ms INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    delivered_ms INTEGER,
    channel TEXT
);
CREATE INDEX IF NOT EXISTS idx_notification_delivery_due
    ON notification_delivery_outbox(state, next_attempt_ms);
";

/// Durable notification outbox.
///
/// Every method takes `&self`; the connection sits behind a mutex so one
/// `Outbox` can be shared across tasks. The on-disk file is the single source
/// of truth, so two processes opening the same path see the same rows and the
/// same dedupe decisions.
#[derive(Debug)]
pub struct Outbox {
    path: Option<PathBuf>,
    conn: Mutex<Connection>,
}

impl Outbox {
    /// Open (creating if needed) the outbox at `path`, enable WAL and a 5 s
    /// busy timeout, and create the table.
    pub fn open(path: &Path) -> Result<Self, OutboxError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path)?;
        Self::configure(&conn)?;
        Ok(Self {
            path: Some(path.to_path_buf()),
            conn: Mutex::new(conn),
        })
    }

    /// In-memory outbox for tests and short-lived callers. Dedupe holds for the
    /// lifetime of the connection only.
    pub fn open_in_memory() -> Result<Self, OutboxError> {
        let conn = Connection::open_in_memory()?;
        Self::configure(&conn)?;
        Ok(Self {
            path: None,
            conn: Mutex::new(conn),
        })
    }

    fn configure(conn: &Connection) -> Result<(), OutboxError> {
        // `PRAGMA journal_mode` returns the resulting mode, so it must be read
        // rather than executed.
        let _mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch(
            "PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;",
        )?;
        conn.execute_batch(SCHEMA)?;
        Ok(())
    }

    /// Path this outbox was opened from, if it is file backed.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Queue one event. Returns `false` when `event_id` is already known -
    /// queued or delivered - in which case nothing is written. This is the
    /// whole dedupe contract and it holds across process restarts.
    pub fn enqueue(&self, event: &NotificationEvent) -> Result<bool, OutboxError> {
        if event.event_id.trim().is_empty() {
            return Err(OutboxError::Invalid(
                "notification event_id must not be empty".into(),
            ));
        }
        let payload = serde_json::to_string(event)?;
        let conn = self.lock();
        let inserted = conn.execute(
            "INSERT OR IGNORE INTO notification_delivery_outbox
                 (event_id, payload_json, state, attempts, next_attempt_ms)
             VALUES (?1, ?2, 'pending', 0, 0)",
            params![event.event_id, payload],
        )?;
        if inserted == 1 {
            tracing::debug!(event_id = %event.event_id, kind = %event.kind, "notification queued");
        } else {
            // The replay protection working as designed.
            tracing::debug!(event_id = %event.event_id, "notification already known; not queued again");
        }
        Ok(inserted == 1)
    }

    /// Pending events whose retry time has arrived, oldest first.
    pub fn due(&self, now_ms: i64, limit: usize) -> Result<Vec<NotificationEvent>, OutboxError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT payload_json
               FROM notification_delivery_outbox
              WHERE state = 'pending' AND next_attempt_ms <= ?1
              ORDER BY next_attempt_ms ASC, rowid ASC
              LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![now_ms, limit as i64], |row| {
            row.get::<_, String>(0)
        })?;
        let mut events = Vec::new();
        for row in rows {
            events.push(serde_json::from_str(&row?)?);
        }
        Ok(events)
    }

    /// Record a successful delivery.
    pub fn mark_delivered(
        &self,
        event_id: &str,
        channel: &str,
        now_ms: i64,
    ) -> Result<(), OutboxError> {
        let conn = self.lock();
        let changed = conn.execute(
            "UPDATE notification_delivery_outbox
                SET state = 'delivered',
                    delivered_ms = ?2,
                    channel = ?3,
                    last_error = NULL,
                    next_attempt_ms = 0
              WHERE event_id = ?1",
            params![event_id, now_ms, channel],
        )?;
        if changed == 0 {
            return Err(OutboxError::NotFound(event_id.to_string()));
        }
        Ok(())
    }

    /// Record a failed delivery attempt.
    ///
    /// `attempts` is the total number of attempts made so far (1 on the first
    /// failure). Once it reaches [`MAX_ATTEMPTS`] the row moves to `failed`
    /// and [`Outbox::due`] will never return it again.
    pub fn mark_failed(
        &self,
        event_id: &str,
        error: &str,
        attempts: u32,
        next_attempt_ms: i64,
    ) -> Result<(), OutboxError> {
        let state = if attempts >= MAX_ATTEMPTS {
            OutboxState::Failed
        } else {
            OutboxState::Pending
        };
        let conn = self.lock();
        let changed = conn.execute(
            "UPDATE notification_delivery_outbox
                SET state = ?2,
                    attempts = ?3,
                    next_attempt_ms = ?4,
                    last_error = ?5
              WHERE event_id = ?1",
            params![event_id, state.as_str(), attempts, next_attempt_ms, error],
        )?;
        if changed == 0 {
            return Err(OutboxError::NotFound(event_id.to_string()));
        }
        if state == OutboxState::Failed {
            tracing::warn!(
                event_id,
                attempts,
                error,
                "notification parked as failed after the retry cap"
            );
        }
        Ok(())
    }

    /// Number of events still waiting to be delivered.
    pub fn pending_count(&self) -> Result<usize, OutboxError> {
        let conn = self.lock();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM notification_delivery_outbox WHERE state = 'pending'",
            [],
            |row| row.get(0),
        )?;
        Ok(count.max(0) as usize)
    }

    /// Whether this event id has ever been queued. `true` for pending,
    /// delivered and failed rows alike, which is what replay protection needs.
    pub fn is_known(&self, event_id: &str) -> Result<bool, OutboxError> {
        let conn = self.lock();
        let exists: i64 = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM notification_delivery_outbox WHERE event_id = ?1)",
            params![event_id],
            |row| row.get(0),
        )?;
        Ok(exists != 0)
    }

    /// Current state of an event, or `None` if it was never queued.
    pub fn state_of(&self, event_id: &str) -> Result<Option<OutboxState>, OutboxError> {
        let conn = self.lock();
        let state: Option<String> = conn
            .query_row(
                "SELECT state FROM notification_delivery_outbox WHERE event_id = ?1",
                params![event_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(state.as_deref().and_then(OutboxState::parse))
    }

    /// Delivery attempts recorded for an event.
    ///
    /// A retry loop needs this to compute the next backoff step: the row stores
    /// the count but [`Outbox::due`] returns only the events, and a caller that
    /// guessed the count would restart the 5 s step after every restart.
    /// `Ok(0)` for an event that was never queued (or was queued but never
    /// attempted) is indistinguishable from "not queued"; use
    /// [`Outbox::is_known`] when that distinction matters.
    pub fn attempts_of(&self, event_id: &str) -> Result<u32, OutboxError> {
        let conn = self.lock();
        let attempts: Option<i64> = conn
            .query_row(
                "SELECT attempts FROM notification_delivery_outbox WHERE event_id = ?1",
                params![event_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(attempts.unwrap_or(0).max(0) as u32)
    }

    /// Channel that delivered an event, if it has been delivered.
    pub fn delivered_channel(&self, event_id: &str) -> Result<Option<String>, OutboxError> {
        let conn = self.lock();
        let channel: Option<String> = conn
            .query_row(
                "SELECT channel FROM notification_delivery_outbox WHERE event_id = ?1",
                params![event_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(channel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unique on-disk path per test; the temp directory is pre-approved for
    /// external writes in this environment.
    struct TempDb {
        path: PathBuf,
    }

    impl TempDb {
        fn new(tag: &str) -> Self {
            let mut path = std::env::temp_dir();
            path.push(format!(
                "mesh-notifications-test-{}-{}-{}.sqlite",
                tag,
                std::process::id(),
                now_ms()
            ));
            let _ = std::fs::remove_file(&path);
            Self { path }
        }
    }

    impl Drop for TempDb {
        fn drop(&mut self) {
            // SQLite leaves -wal/-shm siblings behind; remove all three.
            for suffix in ["", "-wal", "-shm"] {
                let mut candidate = self.path.clone().into_os_string();
                candidate.push(suffix);
                let _ = std::fs::remove_file(PathBuf::from(candidate));
            }
        }
    }

    fn sample(kind: NotificationKind, task: &str, created_ms: i64) -> NotificationEvent {
        let mut event = NotificationEvent::new(
            Some(task.to_string()),
            kind,
            "Task finished on studio-pc",
            "Output returned to your machine",
            created_ms,
        );
        event.device = Some("studio-pc".into());
        event.strategy = Some("remote".into());
        event.reason = Some("local queue estimated 4x slower".into());
        event.progress = Some(1.0);
        event.bytes_in = 4096;
        event.bytes_out = 8192;
        event.latency_ms = 1234;
        event
    }

    #[test]
    fn enqueue_dedupes_same_event_id() {
        let db = TempDb::new("dedupe");
        let outbox = Outbox::open(&db.path).unwrap();
        let event = sample(NotificationKind::Completed, "task-1", 10);

        assert!(outbox.enqueue(&event).unwrap());
        assert!(!outbox.enqueue(&event).unwrap());
        assert_eq!(outbox.pending_count().unwrap(), 1);
        assert!(outbox.is_known(&event.event_id).unwrap());
        assert_eq!(
            outbox.state_of(&event.event_id).unwrap(),
            Some(OutboxState::Pending)
        );
    }

    #[test]
    fn enqueue_dedupes_different_payload_same_id() {
        let db = TempDb::new("dedupe-payload");
        let outbox = Outbox::open(&db.path).unwrap();
        let mut first = sample(NotificationKind::Offloaded, "task-2", 10);
        assert!(outbox.enqueue(&first).unwrap());

        // A replay that recomputed the text must not create a second row.
        first.title = "Reworded title after restart".into();
        first.bytes_out = 1;
        assert!(!outbox.enqueue(&first).unwrap());
        assert_eq!(outbox.pending_count().unwrap(), 1);

        let due = outbox.due(1_000, 10).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].title, "Task finished on studio-pc");
    }

    #[test]
    fn dedupe_survives_reopen() {
        let db = TempDb::new("restart");
        let event = sample(NotificationKind::Completed, "task-3", 10);
        {
            let outbox = Outbox::open(&db.path).unwrap();
            assert!(outbox.enqueue(&event).unwrap());
            outbox
                .mark_delivered(&event.event_id, "windows-toast", 20)
                .unwrap();
        }

        // Same file, brand new connection: the row is still known.
        let reopened = Outbox::open(&db.path).unwrap();
        assert!(reopened.is_known(&event.event_id).unwrap());
        assert!(!reopened.enqueue(&event).unwrap());
        assert_eq!(reopened.pending_count().unwrap(), 0);
        assert_eq!(
            reopened.state_of(&event.event_id).unwrap(),
            Some(OutboxState::Delivered)
        );
    }

    #[test]
    fn due_orders_by_next_attempt_and_respects_limit() {
        let db = TempDb::new("due-order");
        let outbox = Outbox::open(&db.path).unwrap();

        // Stamp each row with a distinct next_attempt_ms via a failed attempt.
        for (task, next) in [("late", 300_i64), ("early", 100), ("middle", 200)] {
            let event = sample(NotificationKind::Completed, task, 10);
            outbox.enqueue(&event).unwrap();
            outbox
                .mark_failed(&event.event_id, "channel busy", 1, next)
                .unwrap();
        }

        let all = outbox.due(1_000, 10).unwrap();
        let tasks: Vec<_> = all.iter().map(|e| e.task_id.clone().unwrap()).collect();
        assert_eq!(tasks, vec!["early", "middle", "late"]);

        let limited = outbox.due(1_000, 2).unwrap();
        assert_eq!(limited.len(), 2);
        assert_eq!(limited[0].task_id.as_deref(), Some("early"));
        assert_eq!(limited[1].task_id.as_deref(), Some("middle"));
    }

    #[test]
    fn due_excludes_future_delivered_and_failed() {
        let db = TempDb::new("due-filter");
        let outbox = Outbox::open(&db.path).unwrap();

        let ready = sample(NotificationKind::Completed, "ready", 10);
        let future = sample(NotificationKind::Completed, "future", 10);
        let delivered = sample(NotificationKind::Offloaded, "delivered", 10);
        for event in [&ready, &future, &delivered] {
            outbox.enqueue(event).unwrap();
        }
        outbox
            .mark_failed(&future.event_id, "retry later", 1, 5_000)
            .unwrap();
        outbox
            .mark_delivered(&delivered.event_id, "console", 20)
            .unwrap();

        let due = outbox.due(1_000, 10).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].task_id.as_deref(), Some("ready"));

        // Before the retry deadline only the fresh row is due.
        let due_now = outbox.due(0, 10).unwrap();
        assert_eq!(due_now.len(), 1);
        assert_eq!(due_now[0].task_id.as_deref(), Some("ready"));
    }

    #[test]
    fn mark_failed_retries_then_parks_forever() {
        let db = TempDb::new("retry-cap");
        let outbox = Outbox::open(&db.path).unwrap();
        let event = sample(NotificationKind::Failed, "task-9", 10);
        outbox.enqueue(&event).unwrap();

        for attempt in 1..MAX_ATTEMPTS {
            let next = 1_000 + backoff_ms(attempt);
            outbox
                .mark_failed(&event.event_id, "powershell exited 1", attempt, next)
                .unwrap();
            assert_eq!(
                outbox.state_of(&event.event_id).unwrap(),
                Some(OutboxState::Pending),
                "attempt {attempt} must still be retryable"
            );
            assert_eq!(outbox.due(next, 10).unwrap().len(), 1);
        }

        // The last allowed attempt parks the row.
        outbox
            .mark_failed(&event.event_id, "powershell exited 1", MAX_ATTEMPTS, 9_999)
            .unwrap();
        assert_eq!(
            outbox.state_of(&event.event_id).unwrap(),
            Some(OutboxState::Failed)
        );
        assert!(outbox.due(i64::MAX, 10).unwrap().is_empty());
        assert_eq!(outbox.pending_count().unwrap(), 0);
        // Still known, so a replay cannot resurrect it.
        assert!(outbox.is_known(&event.event_id).unwrap());
        assert!(!outbox.enqueue(&event).unwrap());
    }

    #[test]
    fn attempts_are_readable_so_a_retry_loop_keeps_its_backoff() {
        let db = TempDb::new("attempts");
        let outbox = Outbox::open(&db.path).unwrap();
        let event = sample(NotificationKind::Restored, "task-44", 10);

        // Never queued: zero attempts, not an error.
        assert_eq!(outbox.attempts_of(&event.event_id).unwrap(), 0);

        outbox.enqueue(&event).unwrap();
        assert_eq!(outbox.attempts_of(&event.event_id).unwrap(), 0);

        outbox
            .mark_failed(&event.event_id, "no channel", 3, 12_000)
            .unwrap();
        assert_eq!(outbox.attempts_of(&event.event_id).unwrap(), 3);

        outbox
            .mark_delivered(&event.event_id, "console", 20)
            .unwrap();
        // Delivery does not rewrite the counter: the history stays visible.
        assert_eq!(outbox.attempts_of(&event.event_id).unwrap(), 3);
    }

    #[test]
    fn backoff_sequence_matches_documentation_and_is_monotonic() {
        assert_eq!(backoff_ms(0), 5_000);
        assert_eq!(backoff_ms(1), 5_000);
        assert_eq!(backoff_ms(2), 15_000);
        assert_eq!(backoff_ms(3), 60_000);
        assert_eq!(backoff_ms(4), 300_000);
        assert_eq!(backoff_ms(5), 900_000);
        assert_eq!(backoff_ms(6), 900_000);
        assert_eq!(backoff_ms(u32::MAX), 900_000);

        let mut previous = 0;
        for attempt in 0..20 {
            let delay = backoff_ms(attempt);
            assert!(delay >= previous, "backoff must never shrink");
            previous = delay;
        }
    }

    #[test]
    fn mark_delivered_records_channel_and_clock() {
        let db = TempDb::new("delivered");
        let outbox = Outbox::open(&db.path).unwrap();
        let event = sample(NotificationKind::Paired, "node-7", 10);
        outbox.enqueue(&event).unwrap();

        outbox
            .mark_delivered(&event.event_id, "windows-toast", 1_700_000_000_000)
            .unwrap();
        assert_eq!(
            outbox.delivered_channel(&event.event_id).unwrap().as_deref(),
            Some("windows-toast")
        );
        assert_eq!(outbox.pending_count().unwrap(), 0);
        assert!(outbox.mark_delivered("missing", "console", 1).is_err());
    }

    #[test]
    fn payload_roundtrips_every_reported_field() {
        let db = TempDb::new("payload");
        let outbox = Outbox::open(&db.path).unwrap();
        let mut event = sample(NotificationKind::Offloaded, "task-42", 1_234);
        event.reason = Some("queued 3 jobs, picked the idle one".into());
        outbox.enqueue(&event).unwrap();

        let due = outbox.due(0, 1).unwrap();
        assert_eq!(due.len(), 1);
        let got = &due[0];
        assert_eq!(got, &event);
        assert_eq!(got.device.as_deref(), Some("studio-pc"));
        assert_eq!(got.strategy.as_deref(), Some("remote"));
        assert_eq!(got.progress, Some(1.0));
        assert_eq!(got.bytes_in, 4096);
        assert_eq!(got.bytes_out, 8192);
        assert_eq!(got.latency_ms, 1234);
    }

    #[test]
    fn stable_id_is_the_dedupe_key() {
        assert_eq!(
            NotificationEvent::stable_id("task-1", NotificationKind::Offloaded),
            "offloaded:task-1"
        );
        assert_eq!(
            NotificationEvent::stable_id("task-1", NotificationKind::Completed),
            "completed:task-1"
        );
        // Different transitions of the same task are distinct notifications.
        assert_ne!(
            NotificationEvent::stable_id("task-1", NotificationKind::Offloaded),
            NotificationEvent::stable_id("task-1", NotificationKind::Completed)
        );

        let event = NotificationEvent::new(
            Some("task-1".into()),
            NotificationKind::AdmissionRefused,
            "Refused",
            "Device is busy",
            5,
        );
        assert_eq!(event.event_id, "admission_refused:task-1");

        // Kind strings survive a JSON round trip unchanged.
        assert_eq!(
            serde_json::to_string(&NotificationKind::AdmissionRefused).unwrap(),
            "\"admission_refused\""
        );
        assert_eq!(
            NotificationKind::parse("admission_refused"),
            Some(NotificationKind::AdmissionRefused)
        );
        assert_eq!(NotificationKind::parse("offload"), None);
    }

    #[test]
    fn empty_event_id_is_rejected() {
        let db = TempDb::new("empty-id");
        let outbox = Outbox::open(&db.path).unwrap();
        let mut event = sample(NotificationKind::Completed, "task-1", 10);
        event.event_id = "   ".into();
        assert!(outbox.enqueue(&event).is_err());
        assert_eq!(outbox.pending_count().unwrap(), 0);
    }
}
