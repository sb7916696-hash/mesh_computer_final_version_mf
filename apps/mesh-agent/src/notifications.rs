//! Durable notification delivery for the origin agent.
//!
//! The origin owns the notification: a task that left this device is announced
//! here, not on the coordinator, and not only while the coordinator happens to
//! be reachable. [`mesh_notifications::Outbox`] stores the event first; this
//! module turns a queued event into an OS notification and records what the
//! channel actually did.
//!
//! Delivery is best effort and retried with [`mesh_notifications::backoff_ms`].
//! A notification that cannot be drawn is never silently dropped and never
//! reported as delivered: the row keeps its failure and moves to `failed` after
//! the outbox's retry cap.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use mesh_notifications::{backoff_ms, now_ms, NotificationEvent, Outbox, OutboxState};
use mesh_platform::notify::{self, Notification};
use tokio::sync::watch;

/// Open (or create) the durable outbox at `path`.
///
/// The parent directory is created first: the outbox is the record of what was
/// already announced, so a missing directory is a first run, not an error.
pub fn open_outbox(path: &Path) -> Result<Outbox> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    Outbox::open(path).with_context(|| format!("opening the outbox at {}", path.display()))
}

/// How often the retry loop looks for events whose backoff has elapsed. The
/// outbox decides *which* events are due; this is only the wake-up cadence.
pub const RETRY_INTERVAL: Duration = Duration::from_secs(30);

/// Events handled per wake-up. A backlog is drained over several ticks instead
/// of blocking the loop on a long list of failing channels.
pub const RETRY_BATCH: usize = 16;

/// The shape `mesh-platform` draws. The event id is the dedupe key it uses too.
pub fn to_notification(event: &NotificationEvent) -> Notification {
    Notification {
        event_key: event.event_id.clone(),
        kind: event.kind.as_str().to_string(),
        title: short(&event.title, 80),
        body: short(&event.body, 240),
    }
}

/// Windows refuses to draw a notification whose text is very long, and a long
/// error would then never be seen at all.
fn short(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    text.chars().take(limit - 1).chain(Some('…')).collect()
}

/// When a failed attempt should be retried. `attempts` counts failures so far
/// (1 after the first), so the first retry waits the first backoff step.
pub fn next_attempt_ms(now: i64, attempts: u32) -> i64 {
    now.saturating_add(backoff_ms(attempts))
}

/// Enqueue one event and try to draw it immediately.
///
/// Returns the channel that delivered it, or `None` when the event is already
/// known to have been delivered, or is queued for the retry loop. An event is
/// never drawn twice: a duplicate id with a known row is not re-delivered.
pub async fn deliver_now(outbox: &Outbox, event: &NotificationEvent) -> Option<String> {
    let queued = match outbox.enqueue(event) {
        Ok(queued) => queued,
        Err(error) => {
            // The outbox is the replay guard. Without it the event can still be
            // drawn once, but the failure must be visible.
            tracing::error!(event_id = %event.event_id, %error, "could not queue the notification; delivering without a durable record");
            return draw(outbox, event).await;
        }
    };

    if !queued {
        let state = outbox.state_of(&event.event_id).ok().flatten();
        let attempts = outbox.attempts_of(&event.event_id).unwrap_or(0);
        if state != Some(OutboxState::Pending) || attempts > 0 {
            tracing::debug!(
                event_id = %event.event_id,
                state = ?state,
                attempts,
                "notification already handled; not drawing it again"
            );
            return None;
        }
    }

    draw(outbox, event).await
}

/// Draw one event and record the outcome against its outbox row.
async fn draw(outbox: &Outbox, event: &NotificationEvent) -> Option<String> {
    let report = notify::deliver(&to_notification(event)).await;
    let now = now_ms();

    if report.delivered {
        if let Err(error) = outbox.mark_delivered(&event.event_id, &report.channel, now) {
            tracing::warn!(event_id = %event.event_id, %error, "notification delivered but not recorded");
        }
        if let Some(note) = &report.error {
            tracing::info!(
                event_id = %event.event_id,
                channel = %report.channel,
                note,
                "notification delivered with a caveat"
            );
        } else {
            tracing::info!(
                event_id = %event.event_id,
                channel = %report.channel,
                "notification delivered"
            );
        }
        return Some(report.channel);
    }

    let attempts = outbox.attempts_of(&event.event_id).unwrap_or(0) + 1;
    let retry_at = next_attempt_ms(now, attempts);
    let message = report
        .error
        .clone()
        .unwrap_or_else(|| "the platform channel could not draw the notification".to_string());
    if let Err(error) = outbox.mark_failed(&event.event_id, &message, attempts, retry_at) {
        tracing::warn!(event_id = %event.event_id, %error, "failed delivery not recorded");
    }
    tracing::warn!(
        event_id = %event.event_id,
        channel = %report.channel,
        attempts,
        retry_in_ms = retry_at.saturating_sub(now),
        %message,
        "notification delivery failed; queued for retry"
    );
    None
}

/// Deliver everything whose backoff has elapsed. Returns how many were drawn.
///
/// The outbox is SQLite behind a mutex, so this call does a small amount of
/// blocking work on the async runtime. It is bounded by [`RETRY_BATCH`] and by
/// the platform channel's own timeout.
pub async fn deliver_due(outbox: &Outbox, limit: usize) -> usize {
    let due = match outbox.due(now_ms(), limit) {
        Ok(due) => due,
        Err(error) => {
            tracing::warn!(%error, "could not read due notifications");
            return 0;
        }
    };
    let mut delivered = 0;
    for event in due {
        if draw(outbox, &event).await.is_some() {
            delivered += 1;
        }
    }
    delivered
}

/// Drain the outbox forever, one batch per [`RETRY_INTERVAL`].
///
/// The first tick is immediate, so events left pending by a previous run are
/// retried at start-up instead of after the first interval.
pub async fn run_retry_loop(outbox: Arc<Outbox>, mut shutdown: watch::Receiver<bool>) {
    let mut ticker = tokio::time::interval(RETRY_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                let pending = outbox.pending_count().unwrap_or(0);
                if pending == 0 {
                    continue;
                }
                let delivered = deliver_due(&outbox, RETRY_BATCH).await;
                if delivered > 0 {
                    tracing::info!(delivered, "retried queued notifications");
                }
            }
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    tracing::info!("notification retry loop stopped");
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mesh_notifications::NotificationKind;

    fn event(kind: NotificationKind) -> NotificationEvent {
        let mut event = NotificationEvent::new(
            Some("task-7".into()),
            kind,
            "Restored on Studio-PC",
            "3 files, 12.4 MiB in 1.8 s",
            1_700_000_000_000,
        );
        event.device = Some("Studio-PC".into());
        event
    }

    #[test]
    fn the_platform_notification_carries_the_dedupe_key() {
        let event = event(NotificationKind::Restored);
        let notification = to_notification(&event);
        assert_eq!(notification.event_key, "restored:task-7");
        assert_eq!(notification.kind, "restored");
        assert_eq!(notification.title, "Restored on Studio-PC");
        assert_eq!(notification.body, "3 files, 12.4 MiB in 1.8 s");
    }

    #[test]
    fn retries_use_the_documented_backoff_ladder() {
        let now = 1_000_000;
        assert_eq!(next_attempt_ms(now, 1), now + 5_000);
        assert_eq!(next_attempt_ms(now, 2), now + 15_000);
        assert_eq!(next_attempt_ms(now, 3), now + 60_000);
        assert_eq!(next_attempt_ms(now, 4), now + 300_000);
        assert_eq!(next_attempt_ms(now, 5), now + 900_000);
        // The ladder is capped, and a clock value near the end of the range must
        // not wrap into an immediate retry.
        assert_eq!(next_attempt_ms(now, 99), now + 900_000);
        assert_eq!(next_attempt_ms(i64::MAX, 1), i64::MAX);
    }

    #[tokio::test]
    async fn an_empty_outbox_draws_nothing() {
        let outbox = Outbox::open_in_memory().unwrap();
        assert_eq!(deliver_due(&outbox, RETRY_BATCH).await, 0);
        assert_eq!(outbox.pending_count().unwrap(), 0);
    }

    #[tokio::test]
    async fn a_future_event_is_not_drawn_early() {
        let outbox = Outbox::open_in_memory().unwrap();
        let event = event(NotificationKind::Failed);
        outbox.enqueue(&event).unwrap();
        // Park it far in the future: the retry loop must respect the schedule.
        outbox
            .mark_failed(&event.event_id, "no channel", 1, i64::MAX)
            .unwrap();
        assert_eq!(deliver_due(&outbox, RETRY_BATCH).await, 0);
        assert_eq!(
            outbox.state_of(&event.event_id).unwrap(),
            Some(OutboxState::Pending)
        );
    }
}
