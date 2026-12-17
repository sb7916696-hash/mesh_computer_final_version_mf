use mesh_types::{ExecutionMode, ExecutionPlan};

#[derive(Debug, Default, Clone)]
pub struct PlacementEngine {
    pub min_expected_gain_percent: f32,
}

impl PlacementEngine {
    pub fn new(min_gain: f32) -> Self {
        Self {
            min_expected_gain_percent: min_gain,
        }
    }

    /// Decide single-worker vs local. Returns whether remote is justified.
    pub fn remote_justified(&self, local_ms: u64, remote_ms: u64) -> bool {
        if local_ms == 0 {
            return true;
        }
        let gain = ((local_ms as f64 - remote_ms as f64) / local_ms as f64) * 100.0;
        gain >= self.min_expected_gain_percent as f64
    }
}

// Re-export a simple plan builder used by scheduler
pub fn build_plan(
    strategy: ExecutionMode,
    node: Option<mesh_types::NodeId>,
    estimated_ms: u64,
    confidence: f32,
    reason: String,
    scores: Vec<(mesh_types::NodeId, u64)>,
) -> ExecutionPlan {
    ExecutionPlan {
        strategy,
        selected_node: node,
        estimated_completion_ms: estimated_ms,
        confidence,
        reason,
        candidate_scores: scores,
    }
}
