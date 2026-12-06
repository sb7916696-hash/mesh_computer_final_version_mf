use mesh_types::{PriorityClass, TaskProfile};
use std::cmp::Ordering;

#[derive(Debug, Clone)]
pub struct QueuedTask {
    pub task: TaskProfile,
    pub enqueued_at_ms: i64,
    pub effective_priority: i64,
}

impl PartialEq for QueuedTask {
    fn eq(&self, other: &Self) -> bool {
        self.effective_priority == other.effective_priority
            && self.task.task_id == other.task.task_id
    }
}

impl Eq for QueuedTask {}

impl PartialOrd for QueuedTask {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for QueuedTask {
    fn cmp(&self, other: &Self) -> Ordering {
        // Higher effective priority first; tie-break by task id for determinism
        other
            .effective_priority
            .cmp(&self.effective_priority)
            .then_with(|| self.task.task_id.0.cmp(&other.task.task_id.0))
    }
}

#[derive(Debug, Default, Clone)]
pub struct PriorityAgingQueue {
    pub aging_rate: i64,
    pub max_aging_bonus: i64,
}

impl PriorityAgingQueue {
    pub fn new(aging_rate: i64, max_aging_bonus: i64) -> Self {
        Self {
            aging_rate,
            max_aging_bonus,
        }
    }

    pub fn effective_priority(&self, task: &TaskProfile, now_ms: i64) -> i64 {
        let base = task.priority as i64 * 1000;
        let waited = (now_ms - task.created_at_ms).max(0);
        let bonus = ((waited / 1000) * self.aging_rate).min(self.max_aging_bonus);
        base + bonus
    }

    pub fn select_next(&self, queue: &[QueuedTask], now_ms: i64) -> Option<usize> {
        if queue.is_empty() {
            return None;
        }
        let mut best_idx = 0;
        let mut best_key = (queue[0].effective_priority, queue[0].task.task_id.0.clone());
        for (i, q) in queue.iter().enumerate().skip(1) {
            let ep = self.effective_priority(&q.task, now_ms);
            let key = (ep, q.task.task_id.0.clone());
            if key > best_key {
                best_key = key;
                best_idx = i;
            }
        }
        Some(best_idx)
    }
}

// Re-export for convenience
pub fn priority_value(p: PriorityClass) -> i64 {
    p as i64
}
