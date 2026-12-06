//! HTCondor-inspired Owner-First Preemption State Machine (Section 10.8).
//!
//! Defaults:
//! - `START`: owner idle >= 60 s, or task is `Interactive` and owner allows it.
//! - `SUSPEND`: owner active and task is `Scavenger` or `Batch`.
//! - `PREEMPT` (vacate): suspended > 5 min (`300_000` ms), or worker under
//!   memory pressure, or a higher-priority task needs the resources.
//! - `KILL`: 30 s (`30_000` ms) after graceful close request.
//! - Anti-loop: preempted tasks requeue with `attempt + 1`, retain queue age,
//!   and are never preempted twice in a row for the same cause.

use mesh_types::{NodeAd, TaskId, TaskPriorityTier};
use serde::{Deserialize, Serialize};

/// Owner idle threshold before background/remote tasks may `START` (60 s).
pub const DEFAULT_START_IDLE_SECS: u64 = 60;

/// Suspended duration threshold before escalating to `PREEMPT` (5 min).
pub const DEFAULT_PREEMPT_AFTER_SUSPEND_MS: u64 = 300_000;

/// Grace period after vacate/close request before hard `KILL` (30 s).
pub const DEFAULT_KILL_GRACE_MS: u64 = 30_000;

/// Reason a running task was suspended or preempted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PreemptCause {
    OwnerActive,
    MemoryPressure,
    HigherPriorityTask,
    SuspendTimeout,
}

/// HTCondor-inspired per-task worker lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TaskExecutionState {
    Running,
    Suspended {
        since_ms: u64,
        cause: PreemptCause,
    },
    Preempting {
        grace_started_ms: u64,
        cause: PreemptCause,
    },
    Preempted {
        cause: PreemptCause,
        requeue_attempt: u32,
    },
    Killed,
}

/// Configurable per-node preemption policy (Section 10.8).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreemptionPolicy {
    pub start_idle_secs: u64,
    pub preempt_after_suspend_ms: u64,
    pub kill_grace_ms: u64,
    pub allow_interactive_while_owner_active: bool,
}

impl Default for PreemptionPolicy {
    fn default() -> Self {
        Self {
            start_idle_secs: DEFAULT_START_IDLE_SECS,
            preempt_after_suspend_ms: DEFAULT_PREEMPT_AFTER_SUSPEND_MS,
            kill_grace_ms: DEFAULT_KILL_GRACE_MS,
            allow_interactive_while_owner_active: true,
        }
    }
}

/// Snapshot of a task monitored for owner-first preemption.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreemptibleTask {
    pub task_id: TaskId,
    pub priority: TaskPriorityTier,
    pub attempt: u32,
    pub original_enqueued_at_ms: u64,
    pub state: TaskExecutionState,
    pub last_preempt_cause: Option<PreemptCause>,
}

/// Transition action emitted by [`step_preemption`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PreemptionAction {
    NoChange,
    Suspend {
        cause: PreemptCause,
    },
    Resume,
    RequestGracefulVacate {
        cause: PreemptCause,
    },
    Requeue {
        next_attempt: u32,
        retained_enqueued_at_ms: u64,
        cause: PreemptCause,
    },
    ForceKill {
        next_attempt: u32,
        retained_enqueued_at_ms: u64,
        cause: PreemptCause,
    },
}

/// Evaluate whether a node's `START` condition allows starting a new task
/// (owner idle >= 60 s, or Interactive task when owner allows it).
pub fn can_start_on_node(
    ad: &NodeAd,
    priority: TaskPriorityTier,
    policy: &PreemptionPolicy,
) -> bool {
    if !ad.online || ad.quarantined {
        return false;
    }
    if ad.owner.idle_secs >= policy.start_idle_secs {
        return true;
    }
    priority == TaskPriorityTier::Interactive && policy.allow_interactive_while_owner_active
}

/// Advance the HTCondor-inspired owner-first state machine for one running task.
pub fn step_preemption(
    task: &mut PreemptibleTask,
    owner_idle_secs: u64,
    memory_pressure: bool,
    higher_priority_waiting: bool,
    now_ms: u64,
    policy: &PreemptionPolicy,
) -> PreemptionAction {
    let owner_active = owner_idle_secs < policy.start_idle_secs;

    match task.state {
        TaskExecutionState::Running => {
            // Immediate PREEMPT triggers: memory pressure or higher-priority contention.
            if memory_pressure && task.last_preempt_cause != Some(PreemptCause::MemoryPressure) {
                task.state = TaskExecutionState::Preempting {
                    grace_started_ms: now_ms,
                    cause: PreemptCause::MemoryPressure,
                };
                return PreemptionAction::RequestGracefulVacate {
                    cause: PreemptCause::MemoryPressure,
                };
            }
            if higher_priority_waiting
                && matches!(
                    task.priority,
                    TaskPriorityTier::Batch | TaskPriorityTier::Scavenger
                )
                && task.last_preempt_cause != Some(PreemptCause::HigherPriorityTask)
            {
                task.state = TaskExecutionState::Preempting {
                    grace_started_ms: now_ms,
                    cause: PreemptCause::HigherPriorityTask,
                };
                return PreemptionAction::RequestGracefulVacate {
                    cause: PreemptCause::HigherPriorityTask,
                };
            }

            // SUSPEND: owner active on Batch/Scavenger.
            if owner_active
                && matches!(
                    task.priority,
                    TaskPriorityTier::Batch | TaskPriorityTier::Scavenger
                )
            {
                task.state = TaskExecutionState::Suspended {
                    since_ms: now_ms,
                    cause: PreemptCause::OwnerActive,
                };
                return PreemptionAction::Suspend {
                    cause: PreemptCause::OwnerActive,
                };
            }

            PreemptionAction::NoChange
        }

        TaskExecutionState::Suspended { since_ms, cause } => {
            // Pressure or higher-priority demand escalates immediately to PREEMPT.
            let escalate_cause = if memory_pressure {
                Some(PreemptCause::MemoryPressure)
            } else if higher_priority_waiting {
                Some(PreemptCause::HigherPriorityTask)
            } else if now_ms.saturating_sub(since_ms) > policy.preempt_after_suspend_ms {
                Some(PreemptCause::SuspendTimeout)
            } else {
                None
            };

            if let Some(ec) = escalate_cause {
                if task.last_preempt_cause != Some(ec) && task.last_preempt_cause != Some(cause) {
                    task.state = TaskExecutionState::Preempting {
                        grace_started_ms: now_ms,
                        cause: ec,
                    };
                    return PreemptionAction::RequestGracefulVacate { cause: ec };
                }
            }

            // Owner went idle again -> resume!
            if !owner_active && !memory_pressure {
                task.state = TaskExecutionState::Running;
                return PreemptionAction::Resume;
            }

            PreemptionAction::NoChange
        }

        TaskExecutionState::Preempting {
            grace_started_ms,
            cause,
        } => {
            if now_ms.saturating_sub(grace_started_ms) >= policy.kill_grace_ms {
                let next_attempt = task.attempt.saturating_add(1);
                task.attempt = next_attempt;
                task.last_preempt_cause = Some(cause);
                task.state = TaskExecutionState::Killed;
                return PreemptionAction::ForceKill {
                    next_attempt,
                    retained_enqueued_at_ms: task.original_enqueued_at_ms,
                    cause,
                };
            }
            PreemptionAction::NoChange
        }

        TaskExecutionState::Preempted { .. } | TaskExecutionState::Killed => {
            PreemptionAction::NoChange
        }
    }
}

/// Complete a graceful vacate before the 30 s `KILL` deadline expires.
pub fn complete_graceful_vacate(task: &mut PreemptibleTask) -> PreemptionAction {
    if let TaskExecutionState::Preempting { cause, .. } = task.state {
        let next_attempt = task.attempt.saturating_add(1);
        task.attempt = next_attempt;
        task.last_preempt_cause = Some(cause);
        task.state = TaskExecutionState::Preempted {
            cause,
            requeue_attempt: next_attempt,
        };
        PreemptionAction::Requeue {
            next_attempt,
            retained_enqueued_at_ms: task.original_enqueued_at_ms,
            cause,
        }
    } else {
        PreemptionAction::NoChange
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn batch_task() -> PreemptibleTask {
        PreemptibleTask {
            task_id: TaskId("t-batch".into()),
            priority: TaskPriorityTier::Batch,
            attempt: 0,
            original_enqueued_at_ms: 1_000,
            state: TaskExecutionState::Running,
            last_preempt_cause: None,
        }
    }

    #[test]
    fn owner_active_suspends_then_5m_preempts_then_30s_kills() {
        let policy = PreemptionPolicy::default();
        let mut t = batch_task();

        // Owner arrives at t=10_000 -> SUSPEND
        let a1 = step_preemption(&mut t, 0, false, false, 10_000, &policy);
        assert_eq!(
            a1,
            PreemptionAction::Suspend {
                cause: PreemptCause::OwnerActive
            }
        );

        // Still suspended at +4 min
        let a2 = step_preemption(&mut t, 5, false, false, 250_000, &policy);
        assert_eq!(a2, PreemptionAction::NoChange);

        // > 5 min suspended -> PREEMPT (graceful vacate)
        let a3 = step_preemption(&mut t, 5, false, false, 310_001, &policy);
        assert_eq!(
            a3,
            PreemptionAction::RequestGracefulVacate {
                cause: PreemptCause::SuspendTimeout
            }
        );

        // 30 s grace expires -> KILL with attempt+1 and retained age
        let a4 = step_preemption(&mut t, 5, false, false, 340_001, &policy);
        assert_eq!(
            a4,
            PreemptionAction::ForceKill {
                next_attempt: 1,
                retained_enqueued_at_ms: 1_000,
                cause: PreemptCause::SuspendTimeout,
            }
        );
    }

    #[test]
    fn never_preempts_twice_in_a_row_for_same_cause() {
        let policy = PreemptionPolicy::default();
        let mut t = batch_task();
        t.last_preempt_cause = Some(PreemptCause::MemoryPressure);

        let a = step_preemption(&mut t, 120, true, false, 10_000, &policy);
        assert_eq!(a, PreemptionAction::NoChange);
    }
}
