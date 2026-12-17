//! Phi-Accrual Failure Detector (Section 10.10).
//!
//! Tracks heartbeat inter-arrival times per node using a bounded sliding window
//! and outputs a continuous suspicion level `phi` (suspect at `phi >= 8.0`,
//! dead at `phi >= 12.0`). Pure, deterministic, zero clock syscalls.

use std::collections::{BTreeMap, VecDeque};

use mesh_types::NodeId;
use serde::{Deserialize, Serialize};

/// Default phi threshold for `Suspect` (Section 10.10 & Appendix A).
pub const DEFAULT_SUSPECT_PHI: f64 = 8.0;

/// Default phi threshold for `Dead` (Section 10.10 & Appendix A).
pub const DEFAULT_DEAD_PHI: f64 = 12.0;

/// Default sliding-window size for heartbeat inter-arrival samples.
pub const DEFAULT_WINDOW_SIZE: usize = 100;

/// Default minimum standard deviation floor (ms) to prevent zero-variance spikes.
pub const DEFAULT_MIN_STD_DEV_MS: f64 = 150.0;

/// Default initial heartbeat interval prior (ms) before 2 samples arrive.
pub const DEFAULT_INITIAL_INTERVAL_MS: f64 = 2_000.0;

/// Health classification derived from `phi`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PhiNodeState {
    Unknown,
    Healthy,
    Suspect,
    Dead,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct NodeArrivalHistory {
    last_heartbeat_ms: u64,
    intervals_ms: VecDeque<f64>,
}

/// Configuration for [`PhiAccrualDetector`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhiAccrualConfig {
    pub suspect_threshold: f64,
    pub dead_threshold: f64,
    pub window_size: usize,
    pub min_std_dev_ms: f64,
    pub initial_interval_ms: f64,
}

impl Default for PhiAccrualConfig {
    fn default() -> Self {
        Self {
            suspect_threshold: DEFAULT_SUSPECT_PHI,
            dead_threshold: DEFAULT_DEAD_PHI,
            window_size: DEFAULT_WINDOW_SIZE,
            min_std_dev_ms: DEFAULT_MIN_STD_DEV_MS,
            initial_interval_ms: DEFAULT_INITIAL_INTERVAL_MS,
        }
    }
}

/// Deterministic Phi-Accrual failure detector.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PhiAccrualDetector {
    pub config: PhiAccrualConfig,
    nodes: BTreeMap<String, NodeArrivalHistory>,
}

impl PhiAccrualDetector {
    pub fn new(config: PhiAccrualConfig) -> Self {
        Self {
            config,
            nodes: BTreeMap::new(),
        }
    }

    /// Record a heartbeat arrival from `node_id` at monotonic timestamp `now_ms`.
    pub fn heartbeat(&mut self, node_id: &NodeId, now_ms: u64) {
        let entry = self
            .nodes
            .entry(node_id.0.clone())
            .or_insert_with(|| NodeArrivalHistory {
                last_heartbeat_ms: now_ms,
                intervals_ms: VecDeque::with_capacity(self.config.window_size.max(1)),
            });

        if now_ms > entry.last_heartbeat_ms {
            let delta = (now_ms - entry.last_heartbeat_ms) as f64;
            if entry.intervals_ms.len() >= self.config.window_size.max(1) {
                entry.intervals_ms.pop_front();
            }
            entry.intervals_ms.push_back(delta);
            entry.last_heartbeat_ms = now_ms;
        } else if entry.intervals_ms.is_empty() {
            entry.last_heartbeat_ms = now_ms;
        }
    }

    /// Remove tracking state for a node (e.g., node permanently removed).
    pub fn remove_node(&mut self, node_id: &NodeId) {
        self.nodes.remove(&node_id.0);
    }

    /// Compute the current `phi` suspicion value at `now_ms`.
    /// Returns `None` if no heartbeat has ever been observed for `node_id`.
    pub fn phi(&self, node_id: &NodeId, now_ms: u64) -> Option<f64> {
        let history = self.nodes.get(&node_id.0)?;
        let elapsed_ms = now_ms.saturating_sub(history.last_heartbeat_ms) as f64;

        let (mean, std_dev) = if history.intervals_ms.is_empty() {
            (
                self.config.initial_interval_ms,
                self.config.min_std_dev_ms.max(1.0),
            )
        } else {
            let n = history.intervals_ms.len() as f64;
            let sum: f64 = history.intervals_ms.iter().sum();
            let mean = (sum / n).max(1.0);
            let var = if history.intervals_ms.len() >= 2 {
                history
                    .intervals_ms
                    .iter()
                    .map(|x| {
                        let d = x - mean;
                        d * d
                    })
                    .sum::<f64>()
                    / n
            } else {
                0.0
            };
            let sd = var.sqrt().max(self.config.min_std_dev_ms).max(1.0);
            (mean, sd)
        };

        let p_later = normal_tail_probability(elapsed_ms, mean, std_dev);
        let phi = if p_later <= 1e-16 {
            16.0
        } else {
            (-p_later.log10()).clamp(0.0, 16.0)
        };
        Some(phi)
    }

    /// Classify a node as `Unknown`, `Healthy`, `Suspect`, or `Dead` at `now_ms`.
    pub fn state(&self, node_id: &NodeId, now_ms: u64) -> PhiNodeState {
        let Some(phi_val) = self.phi(node_id, now_ms) else {
            return PhiNodeState::Unknown;
        };
        if phi_val >= self.config.dead_threshold {
            PhiNodeState::Dead
        } else if phi_val >= self.config.suspect_threshold {
            PhiNodeState::Suspect
        } else {
            PhiNodeState::Healthy
        }
    }

    /// Convenience check for §10.3 Filter #1: heartbeat fresh (`phi < suspect_threshold`).
    pub fn is_healthy(&self, node_id: &NodeId, now_ms: u64) -> bool {
        matches!(self.state(node_id, now_ms), PhiNodeState::Healthy)
    }
}

/// Tail probability `P(X >= x)` for `X ~ N(mean, std_dev^2)`.
fn normal_tail_probability(x: f64, mean: f64, std_dev: f64) -> f64 {
    let z = (x - mean) / (std_dev * std::f64::consts::SQRT_2);
    0.5 * erfc_approx(z)
}

/// Complementary error function `erfc(x)` using Abramowitz & Stegun 7.1.26
/// plus an asymptotic guard for large positive `x` so `phi` scales smoothly
/// well past `phi = 12.0`.
fn erfc_approx(x: f64) -> f64 {
    if x < 0.0 {
        return 2.0 - erfc_approx(-x);
    }
    if x > 6.5 {
        // Asymptotic expansion: erfc(x) ~ exp(-x^2) / (x * sqrt(pi))
        let denom = x * std::f64::consts::PI.sqrt();
        return ((-x * x).exp() / denom).max(0.0);
    }
    let p = 0.3275911;
    let t = 1.0 / (1.0 + p * x);
    let a1 = 0.254829592;
    let a2 = -0.284496736;
    let a3 = 1.421413741;
    let a4 = -1.453152027;
    let a5 = 1.061405429;
    let poly = t * (a1 + t * (a2 + t * (a3 + t * (a4 + t * a5))));
    (poly * (-x * x).exp()).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn periodic_heartbeats_stay_healthy_and_silence_triggers_suspect_then_dead() {
        let mut det = PhiAccrualDetector::default();
        let n1 = NodeId("worker-1".into());
        assert_eq!(det.state(&n1, 1000), PhiNodeState::Unknown);

        // 10 heartbeats every 2000ms with small jitter
        let mut t = 0u64;
        for i in 0..10 {
            t += 2_000 + ((i % 3) * 40);
            det.heartbeat(&n1, t);
            assert_eq!(det.state(&n1, t + 100), PhiNodeState::Healthy);
        }

        // After 1 heartbeat period -> still healthy
        assert_eq!(det.state(&n1, t + 2_050), PhiNodeState::Healthy);

        // After long silence -> Suspect (phi >= 8), then Dead (phi >= 12)
        let mut saw_suspect = false;
        let mut saw_dead = false;
        for dt in (2_500..=15_000).step_by(100) {
            match det.state(&n1, t + dt) {
                PhiNodeState::Suspect => saw_suspect = true,
                PhiNodeState::Dead => {
                    saw_dead = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(saw_suspect, "expected node to pass through Suspect");
        assert!(saw_dead, "expected node to become Dead");

        // A new heartbeat recovers the node immediately
        det.heartbeat(&n1, t + 20_000);
        assert_eq!(det.state(&n1, t + 20_100), PhiNodeState::Healthy);
    }
}
