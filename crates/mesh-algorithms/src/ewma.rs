//! Exponentially weighted moving averages.
//!
//! Two flavours live here:
//!
//! * [`EwmaEstimator`] — a single scalar series, unchanged from the original
//!   scheduler.
//! * [`RuntimeHistory`] — the same arithmetic keyed by
//!   `(workload_type, node_class)`, which is what the completion estimator and
//!   the daemon use to learn how long work really takes.
//!
//! The store holds numbers only: no clocks, no files, no network. The caller
//! decides when an observation happened and which class a node belongs to.

use std::collections::HashMap;

/// Default smoothing factor, shared by both estimators.
const DEFAULT_ALPHA: f32 = 0.3;

#[derive(Debug, Clone)]
pub struct EwmaEstimator {
    pub alpha: f64,
    value: Option<f64>,
    samples: u64,
}

impl Default for EwmaEstimator {
    fn default() -> Self {
        Self {
            alpha: 0.3,
            value: None,
            samples: 0,
        }
    }
}

impl EwmaEstimator {
    pub fn new(alpha: f64) -> Self {
        Self {
            alpha,
            value: None,
            samples: 0,
        }
    }

    pub fn observe(&mut self, observation: f64) {
        self.samples += 1;
        self.value = Some(match self.value {
            Some(prev) => self.alpha * observation + (1.0 - self.alpha) * prev,
            None => observation,
        });
    }

    pub fn estimate(&self) -> Option<f64> {
        self.value
    }

    pub fn sample_count(&self) -> u64 {
        self.samples
    }

    pub fn confidence(&self) -> f32 {
        // Confidence grows with sample count, capped at 0.95
        (self.samples as f32 / 20.0).min(0.95)
    }
}

#[derive(Debug, Clone, Copy)]
struct RuntimeEntry {
    ewma_ms: f32,
    samples: u32,
}

/// Observed runtimes per `(workload_type, node_class)` pair.
///
/// `node_class` is a caller-provided label such as `"linux/x86_64/16c"`, so the
/// store stays pure and the daemon can persist the same keys.
#[derive(Debug, Clone, Default)]
pub struct RuntimeHistory {
    alpha: f32,
    entries: HashMap<(String, String), RuntimeEntry>,
}

impl RuntimeHistory {
    pub fn new(alpha: f32) -> Self {
        Self {
            alpha: sanitize_alpha(alpha),
            entries: HashMap::new(),
        }
    }

    pub fn default_alpha() -> f32 {
        DEFAULT_ALPHA
    }

    /// Fold one completed run into the average for its class.
    pub fn observe(&mut self, workload: &str, node_class: &str, duration_ms: u64) {
        let observation = duration_ms as f32;
        let entry = self
            .entries
            .entry((workload.to_string(), node_class.to_string()))
            .or_insert(RuntimeEntry {
                ewma_ms: observation,
                samples: 0,
            });
        if entry.samples > 0 {
            entry.ewma_ms = self.alpha * observation + (1.0 - self.alpha) * entry.ewma_ms;
        } else {
            // First sample seeds the series; no smoothing against nothing.
            entry.ewma_ms = observation;
        }
        entry.samples = entry.samples.saturating_add(1);
    }

    /// `(ewma_ms, samples)` for a class, or `None` when nothing was observed.
    pub fn estimate(&self, workload: &str, node_class: &str) -> Option<(u64, u32)> {
        let key = (workload.to_string(), node_class.to_string());
        self.entries.get(&key).map(|e| {
            let ms = if e.ewma_ms.is_finite() && e.ewma_ms > 0.0 {
                e.ewma_ms.round() as u64
            } else {
                0
            };
            (ms, e.samples)
        })
    }

    /// Number of `(workload, class)` pairs currently tracked.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn sanitize_alpha(alpha: f32) -> f32 {
    if alpha.is_finite() && alpha > 0.0 && alpha <= 1.0 {
        alpha
    } else {
        DEFAULT_ALPHA
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ewma_converges() {
        let mut e = EwmaEstimator::new(0.3);
        for _ in 0..50 {
            e.observe(100.0);
        }
        assert!((e.estimate().unwrap() - 100.0).abs() < 1.0);
    }

    #[test]
    fn ewma_empty() {
        let e = EwmaEstimator::default();
        assert!(e.estimate().is_none());
    }

    #[test]
    fn runtime_history_converges_and_counts_samples() {
        let mut h = RuntimeHistory::new(RuntimeHistory::default_alpha());
        for _ in 0..50 {
            h.observe("native", "linux/x86_64/16c", 1_000);
        }
        let (ms, samples) = h.estimate("native", "linux/x86_64/16c").unwrap();
        assert!((ms as i64 - 1_000).abs() <= 1, "ewma was {ms}");
        assert_eq!(samples, 50);
    }

    #[test]
    fn runtime_history_moves_towards_new_observations() {
        let mut h = RuntimeHistory::new(0.5);
        h.observe("python", "linux/x86_64/16c", 1_000);
        h.observe("python", "linux/x86_64/16c", 3_000);
        // alpha 0.5: (0.5 * 3000) + (0.5 * 1000) = 2000
        assert_eq!(h.estimate("python", "linux/x86_64/16c"), Some((2_000, 2)));
    }

    #[test]
    fn runtime_history_is_keyed_by_workload_and_class() {
        let mut h = RuntimeHistory::new(0.3);
        h.observe("native", "linux/x86_64/8c", 500);
        assert!(h.estimate("native", "linux/x86_64/16c").is_none());
        assert!(h.estimate("python", "linux/x86_64/8c").is_none());
        assert_eq!(h.len(), 1);
        assert!(!h.is_empty());
    }

    #[test]
    fn runtime_history_rejects_a_nonsense_alpha() {
        let h = RuntimeHistory::new(f32::NAN);
        assert_eq!(h.alpha, RuntimeHistory::default_alpha());
    }
}
