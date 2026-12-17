//! Completion-time prediction for a candidate node.
//!
//! The model is deliberately simple and each term is traceable to either an
//! explicit estimate, observed history, or a labelled default:
//!
//! ```text
//! total = queue_wait + startup + input_transfer + compute + output_transfer
//! ```
//!
//! Confidence is never invented: it is 0.9 for an explicit estimate, between
//! 0.5 and 0.85 depending on how many EWMA samples back a history estimate, and
//! 0.0 when the compute term is the uncalibrated fallback.

use crate::ewma::RuntimeHistory;
use mesh_types::{CompletionEstimate, NodeCandidate, SchedulingContext, TaskProfile, WorkloadType};

/// Throughput assumed when a node reports none. Conservative on purpose: an
/// unmeasured link is more likely to be slow than fast.
pub const FALLBACK_THROUGHPUT_MBPS: f32 = 50.0;

/// Compute time assumed when nothing at all is known about the workload.
pub const UNCALIBRATED_COMPUTE_MS: u64 = 60_000;

/// Confidence attached to a compute time the caller supplied explicitly.
pub const EXPLICIT_CONFIDENCE: f32 = 0.9;

/// Startup cost of a runtime, by workload family.
pub fn startup_allowance_ms(workload: WorkloadType) -> u64 {
    match workload {
        WorkloadType::Native => 250,
        WorkloadType::Python => 800,
        WorkloadType::Render => 1_500,
        WorkloadType::Llm => 2_000,
        WorkloadType::DistributedLlm => 3_000,
        _ => 500,
    }
}

/// Key used for history lookups. Callers may persist and reuse these strings.
pub fn workload_key(workload: WorkloadType) -> &'static str {
    match workload {
        WorkloadType::Native => "native",
        WorkloadType::Python => "python",
        WorkloadType::Llm => "llm",
        WorkloadType::DistributedLlm => "distributed_llm",
        WorkloadType::Batch => "batch",
        WorkloadType::Compilation => "compilation",
        WorkloadType::Render => "render",
        WorkloadType::Wasm => "wasm",
        WorkloadType::RemoteSession => "remote_session",
        WorkloadType::Gaming => "gaming",
        WorkloadType::Simulation => "simulation",
        WorkloadType::Interactive3D => "interactive_3d",
        WorkloadType::FrameworkServer => "framework_server",
    }
}

/// Class label for a node, used as the second half of a history key, e.g.
/// `"windows/x86_64/16c"`. Purely descriptive: the caller decides what counts
/// as the same class of machine.
pub fn node_class(node: &NodeCandidate) -> String {
    let os = if node.capabilities.platform.os_name.is_empty() {
        "unknown"
    } else {
        &node.capabilities.platform.os_name
    };
    let arch = if node.capabilities.platform.architecture.is_empty() {
        "unknown"
    } else {
        &node.capabilities.platform.architecture
    };
    format!("{}/{}/{}c", os, arch, node.capabilities.cpu.logical_cores)
}

#[derive(Debug, Clone)]
pub struct CompletionEstimator {
    pub transfer_overhead_factor: f32,
    /// Observed runtimes, when the daemon has any. `None` means nothing has
    /// been measured yet.
    pub history: Option<RuntimeHistory>,
}

impl Default for CompletionEstimator {
    fn default() -> Self {
        Self {
            transfer_overhead_factor: 1.0,
            history: None,
        }
    }
}

impl CompletionEstimator {
    pub fn new(transfer_overhead_factor: f32) -> Self {
        Self {
            transfer_overhead_factor,
            history: None,
        }
    }

    /// Attach measured history. The estimator only reads it; the daemon owns
    /// the writes.
    pub fn with_history(mut self, history: RuntimeHistory) -> Self {
        self.history = Some(history);
        self
    }

    /// Move a payload over a link of `throughput_mbps` (megabits per second).
    ///
    /// Returns `(input_ms, output_ms)`. A throughput of zero, a negative value
    /// or a NaN falls back to [`FALLBACK_THROUGHPUT_MBPS`]. Any non-empty
    /// payload costs at least 1 ms, so a fast link never reports free transfers.
    pub fn estimate_transfer(
        &self,
        input_bytes: u64,
        output_bytes: u64,
        throughput_mbps: f32,
    ) -> (u64, u64) {
        let throughput = if throughput_mbps.is_finite() && throughput_mbps > 0.0 {
            throughput_mbps as f64
        } else {
            FALLBACK_THROUGHPUT_MBPS as f64
        };
        // 1 Mbps = 1_000_000 bits/s = 125_000 bytes/s = 125 bytes/ms.
        let bytes_per_ms = throughput * 125.0;
        let factor = if self.transfer_overhead_factor.is_finite()
            && self.transfer_overhead_factor > 0.0
        {
            self.transfer_overhead_factor as f64
        } else {
            1.0
        };
        let ms = |bytes: u64| -> u64 {
            if bytes == 0 {
                0
            } else {
                ((bytes as f64 / bytes_per_ms) * factor).ceil().max(1.0) as u64
            }
        };
        (ms(input_bytes), ms(output_bytes))
    }

    /// Estimate without knowing the payload size.
    pub fn estimate(
        &self,
        task: &TaskProfile,
        node: &NodeCandidate,
        ctx: &SchedulingContext,
    ) -> CompletionEstimate {
        self.estimate_with_bytes(task, node, ctx, 0, 0)
    }

    /// Estimate with the payload the task will move.
    pub fn estimate_with_bytes(
        &self,
        task: &TaskProfile,
        node: &NodeCandidate,
        _ctx: &SchedulingContext,
        input_bytes: u64,
        output_bytes: u64,
    ) -> CompletionEstimate {
        // A queued job waits for one startup per job ahead of it.
        let startup_ms = startup_allowance_ms(task.workload_type);
        let queue_wait_ms = (node.queue_depth as u64).saturating_mul(startup_ms);

        let (transfer_in_ms, transfer_out_ms) =
            self.estimate_transfer(input_bytes, output_bytes, node.throughput_mbps);
        // One round trip of link latency, on top of the bytes themselves.
        let latency_ms = if node.rtt_ms.is_finite() && node.rtt_ms > 0.0 {
            node.rtt_ms.ceil() as u64
        } else {
            0
        };
        let input_transfer_ms = transfer_in_ms.saturating_add(latency_ms);

        let (compute_ms, confidence) = self.compute_estimate(task, node);

        let estimate = CompletionEstimate {
            queue_wait_ms,
            startup_ms,
            input_transfer_ms,
            compute_ms,
            output_transfer_ms: transfer_out_ms,
            total_ms: 0,
            confidence,
        };
        CompletionEstimate {
            total_ms: estimate.sum(),
            ..estimate
        }
    }

    /// Compute term and the confidence that belongs to its source.
    fn compute_estimate(&self, task: &TaskProfile, node: &NodeCandidate) -> (u64, f32) {
        if let Some(ms) = task.estimated_remote_ms {
            return (ms, EXPLICIT_CONFIDENCE);
        }
        if let Some(history) = &self.history {
            if let Some((ms, samples)) = history
                .estimate(workload_key(task.workload_type), &node_class(node))
            {
                return (ms, history_confidence(samples));
            }
        }
        // Still an explicit measurement of the work itself, even though it was
        // taken on the origin, so it keeps the explicit-estimate confidence.
        if let Some(ms) = task.estimated_local_ms {
            return (ms, EXPLICIT_CONFIDENCE);
        }
        (UNCALIBRATED_COMPUTE_MS, 0.0)
    }
}

/// Confidence for a history-backed estimate: 0.5 at one sample, 0.85 at ten or
/// more. Never above 0.85 because it is still an average, not a measurement.
fn history_confidence(samples: u32) -> f32 {
    let capped = samples.min(10) as f32;
    0.5 + 0.35 * (capped / 10.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mesh_types::{
        ClusterId, CpuResources, NodeId, PlatformInfo, PriorityClass, ResourceVector,
        SchedulingContext, TaskId, TaskRequirements, TrustState,
    };

    const GB: u64 = 1024 * 1024 * 1024;

    fn task(workload: WorkloadType) -> TaskProfile {
        TaskProfile {
            task_id: TaskId("t1".into()),
            cluster_id: ClusterId("c1".into()),
            submitter_node_id: NodeId("n0".into()),
            workload_type: workload,
            priority: PriorityClass::Normal,
            requirements: TaskRequirements::default(),
            estimated_local_ms: None,
            estimated_remote_ms: None,
            deadline_ms: None,
            max_retries: 3,
            idempotency_key: None,
            created_at_ms: 0,
        }
    }

    fn node(id: &str, queue_depth: u32, rtt_ms: f32, throughput_mbps: f32) -> NodeCandidate {
        NodeCandidate {
            node_id: NodeId(id.into()),
            capabilities: mesh_types::NodeCapabilities {
                cpu: CpuResources {
                    logical_cores: 8,
                    ..Default::default()
                },
                platform: PlatformInfo {
                    os_name: "linux".into(),
                    architecture: "x86_64".into(),
                    ..Default::default()
                },
                ..Default::default()
            },
            available: ResourceVector {
                cpu_millis: 8_000,
                memory_bytes: 32 * GB,
                vram_bytes: 0,
                storage_bytes: 100 * GB,
            },
            queue_depth,
            rtt_ms,
            throughput_mbps,
            trust_state: TrustState::Trusted,
            status: mesh_types::NodeStatus::Online,
        }
    }

    fn ctx() -> SchedulingContext {
        SchedulingContext::default()
    }

    #[test]
    fn transfer_math_uses_bits_per_second() {
        let e = CompletionEstimator::default();
        // 10 MB at 100 Mbps = 10_000_000 / 12_500 bytes-per-ms = 800 ms.
        assert_eq!(e.estimate_transfer(10_000_000, 1_000_000, 100.0), (800, 80));
    }

    #[test]
    fn transfer_falls_back_to_fifty_mbps() {
        let e = CompletionEstimator::default();
        let fallback = e.estimate_transfer(10_000_000, 0, 0.0);
        assert_eq!(fallback, (1_600, 0));
        assert_eq!(e.estimate_transfer(10_000_000, 0, f32::NAN), fallback);
        assert_eq!(e.estimate_transfer(10_000_000, 0, -4.0), fallback);
    }

    #[test]
    fn transfer_applies_the_overhead_factor_and_a_one_ms_floor() {
        let slow = CompletionEstimator::new(2.0);
        assert_eq!(slow.estimate_transfer(10_000_000, 0, 100.0), (1_600, 0));
        // One byte still costs 1 ms, never zero.
        assert_eq!(slow.estimate_transfer(1, 0, 10_000.0), (1, 0));
        // A nonsense factor degrades to 1.0 rather than erasing the transfer.
        let broken = CompletionEstimator::new(f32::NAN);
        assert_eq!(broken.estimate_transfer(10_000_000, 0, 100.0), (800, 0));
    }

    #[test]
    fn queue_wait_uses_the_workload_startup_allowance() {
        let e = CompletionEstimator::default();
        let python = e.estimate(&task(WorkloadType::Python), &node("n1", 2, 0.0, 0.0), &ctx());
        assert_eq!(python.startup_ms, 800);
        assert_eq!(python.queue_wait_ms, 1_600);

        let distributed = e.estimate(
            &task(WorkloadType::DistributedLlm),
            &node("n1", 3, 0.0, 0.0),
            &ctx(),
        );
        assert_eq!(distributed.startup_ms, 3_000);
        assert_eq!(distributed.queue_wait_ms, 9_000);

        let other = e.estimate(&task(WorkloadType::Batch), &node("n1", 1, 0.0, 0.0), &ctx());
        assert_eq!(other.startup_ms, 500);
    }

    #[test]
    fn explicit_estimate_carries_full_confidence() {
        let e = CompletionEstimator::default();
        let mut t = task(WorkloadType::Native);
        t.estimated_remote_ms = Some(5_000);
        t.estimated_local_ms = Some(9_000);
        let est = e.estimate_with_bytes(&t, &node("n1", 0, 0.0, 100.0), &ctx(), 0, 0);
        assert_eq!(est.compute_ms, 5_000);
        assert!((est.confidence - 0.9).abs() < 1e-6);
        assert_eq!(est.total_ms, est.sum());
    }

    #[test]
    fn history_beats_local_estimate_and_scales_confidence_with_samples() {
        let mut history = RuntimeHistory::new(0.3);
        for _ in 0..3 {
            history.observe("native", "linux/x86_64/8c", 4_000);
        }
        let e = CompletionEstimator::new(1.0).with_history(history);
        let mut t = task(WorkloadType::Native);
        t.estimated_local_ms = Some(99_000);
        let est = e.estimate_with_bytes(&t, &node("n1", 0, 0.0, 0.0), &ctx(), 0, 0);
        assert_eq!(est.compute_ms, 4_000);
        assert!(
            est.confidence > 0.5 && est.confidence < 0.85,
            "confidence was {}",
            est.confidence
        );

        let mut many = RuntimeHistory::new(0.3);
        for _ in 0..40 {
            many.observe("native", "linux/x86_64/8c", 4_000);
        }
        let e = CompletionEstimator::new(1.0).with_history(many);
        let est = e.estimate_with_bytes(&t, &node("n1", 0, 0.0, 0.0), &ctx(), 0, 0);
        assert!(
            (est.confidence - 0.85).abs() < 1e-6,
            "confidence was {}",
            est.confidence
        );
    }

    #[test]
    fn unknown_workload_is_labelled_uncalibrated() {
        let e = CompletionEstimator::default();
        let est = e.estimate(&task(WorkloadType::Compilation), &node("n1", 0, 5.0, 100.0), &ctx());
        assert_eq!(est.compute_ms, UNCALIBRATED_COMPUTE_MS);
        assert_eq!(est.confidence, 0.0);
        assert_eq!(est.total_ms, est.sum());
        assert_eq!(est.input_transfer_ms, 5); // one round trip of latency
    }

    #[test]
    fn node_class_is_stable_and_descriptive() {
        assert_eq!(node_class(&node("n1", 0, 0.0, 0.0)), "linux/x86_64/8c");
    }
}
