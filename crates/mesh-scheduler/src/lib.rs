//! Mesh-Compute scheduler engine.
//!
//! Wraps `mesh_algorithms::Scheduler` with an in-memory task store and
//! exposes a small task submission / lifecycle API.

use mesh_algorithms::Scheduler as AlgorithmScheduler;
use mesh_types::{
    ExecutionPlan, NodeCandidate, SchedulingContext, SchedulingError, TaskId, TaskProfile,
    TaskState,
};
use std::collections::HashMap;
use thiserror::Error;
use tracing::{debug, info};

/// Errors produced by the scheduler engine.
#[derive(Debug, Error)]
pub enum SchedulerError {
    #[error("task not found: {0}")]
    TaskNotFound(String),
    #[error("task already cancelled: {0}")]
    AlreadyCancelled(String),
    #[error("scheduling failed: {0}")]
    Scheduling(#[from] SchedulingError),
}

/// In-memory scheduler engine wrapping the algorithm crate.
pub struct SchedulerEngine {
    algorithm: AlgorithmScheduler,
    tasks: HashMap<TaskId, TaskProfile>,
    statuses: HashMap<TaskId, TaskState>,
    plans: HashMap<TaskId, ExecutionPlan>,
}

impl SchedulerEngine {
    pub fn new() -> Self {
        Self {
            algorithm: AlgorithmScheduler::new(),
            tasks: HashMap::new(),
            statuses: HashMap::new(),
            plans: HashMap::new(),
        }
    }

    /// Submit a task into the in-memory store. Returns its id.
    pub fn submit_task(&mut self, task: TaskProfile) -> TaskId {
        let id = task.task_id.clone();
        info!(task_id = %id, "submitting task");
        self.statuses.insert(id.clone(), TaskState::Pending);
        self.tasks.insert(id.clone(), task);
        id
    }

    /// Cancel a previously submitted task.
    pub fn cancel_task(&mut self, task_id: &TaskId) -> Result<(), SchedulerError> {
        if !self.tasks.contains_key(task_id) {
            return Err(SchedulerError::TaskNotFound(task_id.to_string()));
        }
        if self.statuses.get(task_id) == Some(&TaskState::Cancelled) {
            return Err(SchedulerError::AlreadyCancelled(task_id.to_string()));
        }
        self.statuses.insert(task_id.clone(), TaskState::Cancelled);
        debug!(task_id = %task_id, "task cancelled");
        Ok(())
    }

    /// Get the current status of a task.
    pub fn get_task_status(&self, task_id: &TaskId) -> Option<TaskState> {
        self.statuses.get(task_id).copied()
    }

    /// List all submitted task profiles.
    pub fn list_tasks(&self) -> Vec<TaskProfile> {
        self.tasks.values().cloned().collect()
    }

    /// Fetch a stored task profile.
    pub fn get_task(&self, task_id: &TaskId) -> Option<&TaskProfile> {
        self.tasks.get(task_id)
    }

    /// Fetch the execution plan produced for a task, if any.
    pub fn get_plan(&self, task_id: &TaskId) -> Option<&ExecutionPlan> {
        self.plans.get(task_id)
    }

    /// Run placement for a stored task using the algorithm crate.
    pub fn schedule_task(
        &mut self,
        task_id: &TaskId,
        candidates: &[NodeCandidate],
        context: &SchedulingContext,
    ) -> Result<ExecutionPlan, SchedulerError> {
        let task = self
            .tasks
            .get(task_id)
            .cloned()
            .ok_or_else(|| SchedulerError::TaskNotFound(task_id.to_string()))?;

        let plan = self.algorithm.schedule(&task, candidates, context)?;
        self.statuses.insert(task_id.clone(), TaskState::Assigned);
        self.plans.insert(task_id.clone(), plan.clone());
        Ok(plan)
    }

    /// Convenience: submit and immediately schedule a task.
    pub fn submit_and_schedule(
        &mut self,
        task: TaskProfile,
        candidates: &[NodeCandidate],
        context: &SchedulingContext,
    ) -> Result<(TaskId, ExecutionPlan), SchedulerError> {
        let id = self.submit_task(task);
        let plan = self.schedule_task(&id, candidates, context)?;
        Ok((id, plan))
    }
}

impl Default for SchedulerEngine {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mesh_types::{ClusterId, NodeId, PriorityClass, TaskRequirements, WorkloadType};

    fn make_task(id: &str) -> TaskProfile {
        TaskProfile {
            task_id: TaskId(id.into()),
            cluster_id: ClusterId("cluster-1".into()),
            submitter_node_id: NodeId("node-1".into()),
            workload_type: WorkloadType::Native,
            priority: PriorityClass::Normal,
            requirements: TaskRequirements::default(),
            estimated_local_ms: Some(100),
            estimated_remote_ms: Some(200),
            deadline_ms: None,
            max_retries: 3,
            idempotency_key: None,
            created_at_ms: 0,
        }
    }

    #[test]
    fn submit_and_list() {
        let mut engine = SchedulerEngine::new();
        let id = engine.submit_task(make_task("t1"));
        assert_eq!(engine.get_task_status(&id), Some(TaskState::Pending));
        assert_eq!(engine.list_tasks().len(), 1);
    }

    #[test]
    fn cancel_task() {
        let mut engine = SchedulerEngine::new();
        let id = engine.submit_task(make_task("t2"));
        engine.cancel_task(&id).unwrap();
        assert_eq!(engine.get_task_status(&id), Some(TaskState::Cancelled));
        // cancelling again errors
        assert!(engine.cancel_task(&id).is_err());
    }

    #[test]
    fn cancel_unknown_errors() {
        let mut engine = SchedulerEngine::new();
        let res = engine.cancel_task(&TaskId("nope".into()));
        assert!(res.is_err());
    }

    #[test]
    fn schedule_no_candidates_errors() {
        let mut engine = SchedulerEngine::new();
        let id = engine.submit_task(make_task("t3"));
        let ctx = SchedulingContext::default();
        let res = engine.schedule_task(&id, &[], &ctx);
        assert!(res.is_err());
    }

    #[test]
    fn submit_and_schedule_with_candidate() {
        let mut engine = SchedulerEngine::new();
        let task = make_task("t4");
        let cand = NodeCandidate {
            node_id: NodeId("w1".into()),
            capabilities: Default::default(),
            available: mesh_types::ResourceVector {
                cpu_millis: 4000,
                memory_bytes: 8 * 1024 * 1024 * 1024,
                vram_bytes: 0,
                storage_bytes: 0,
            },
            queue_depth: 0,
            rtt_ms: 5.0,
            throughput_mbps: 100.0,
            trust_state: mesh_types::TrustState::Trusted,
            status: mesh_types::NodeStatus::Online,
        };
        let ctx = SchedulingContext::default();
        let (id, plan) = engine
            .submit_and_schedule(task, &[cand], &ctx)
            .unwrap();
        assert_eq!(engine.get_task_status(&id), Some(TaskState::Assigned));
        assert!(engine.get_plan(&id).is_some());
        assert_eq!(plan.selected_node.as_ref().unwrap().0, "w1");
    }
}
