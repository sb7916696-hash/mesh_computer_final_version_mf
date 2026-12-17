//! Online node speed factor calibration per `(NodeId, TaskClass)`.
//!
//! Formula (Section 8.3):
//! `speed <- 0.8 * speed + 0.2 * (ref_time / actual_time)`

use std::collections::BTreeMap;

use mesh_types::v2::{SpeedFactors, TaskClass};
use mesh_types::NodeId;
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::ProfileError;

const PRIOR_WEIGHT: f64 = 0.8;
const OBSERVATION_WEIGHT: f64 = 0.2;
const MIN_SPEED_FACTOR: f32 = 0.05;
const MAX_SPEED_FACTOR: f32 = 20.0;

/// Calibration state for one `(NodeId, TaskClass)` pair.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CalibrationEntry {
    pub speed: f32,
    pub observations: u64,
}

impl Default for CalibrationEntry {
    fn default() -> Self {
        Self {
            speed: 1.0,
            observations: 0,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct NodeClassEntries {
    a1: CalibrationEntry,
    a2: CalibrationEntry,
    b: CalibrationEntry,
    c: CalibrationEntry,
    d: CalibrationEntry,
}

impl NodeClassEntries {
    fn get(&self, class: TaskClass) -> &CalibrationEntry {
        match class {
            TaskClass::A1 => &self.a1,
            TaskClass::A2 => &self.a2,
            TaskClass::B => &self.b,
            TaskClass::C => &self.c,
            TaskClass::D => &self.d,
        }
    }

    fn get_mut(&mut self, class: TaskClass) -> &mut CalibrationEntry {
        match class {
            TaskClass::A1 => &mut self.a1,
            TaskClass::A2 => &mut self.a2,
            TaskClass::B => &mut self.b,
            TaskClass::C => &mut self.c,
            TaskClass::D => &mut self.d,
        }
    }
}

/// Online speed factor store across nodes and task classes.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NodeCalibrationStore {
    entries: BTreeMap<String, NodeClassEntries>,
}

impl NodeCalibrationStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Seed an initial speed factor from a micro-benchmark.
    pub fn seed_benchmark(
        &mut self,
        node_id: &NodeId,
        class: TaskClass,
        speed: f32,
    ) -> Result<(), ProfileError> {
        if !speed.is_finite() || speed <= 0.0 {
            return Err(ProfileError::InvalidTiming(format!(
                "invalid benchmark speed factor: {speed}"
            )));
        }
        let clamped = speed.clamp(MIN_SPEED_FACTOR, MAX_SPEED_FACTOR);
        let node_entries = self.entries.entry(node_id.0.clone()).or_default();
        *node_entries.get_mut(class) = CalibrationEntry {
            speed: clamped,
            observations: 0,
        };
        Ok(())
    }

    /// Record a completed task's reference time vs actual time and update speed:
    /// `speed <- 0.8 * speed + 0.2 * (ref_time / actual_time)`.
    pub fn record_observation(
        &mut self,
        node_id: &NodeId,
        class: TaskClass,
        ref_time_ms: f64,
        actual_time_ms: f64,
    ) -> Result<f32, ProfileError> {
        if !ref_time_ms.is_finite() || ref_time_ms <= 0.0 {
            return Err(ProfileError::InvalidTiming(format!(
                "ref_time_ms must be positive and finite, got {ref_time_ms}"
            )));
        }
        if !actual_time_ms.is_finite() || actual_time_ms <= 0.0 {
            return Err(ProfileError::InvalidTiming(format!(
                "actual_time_ms must be positive and finite, got {actual_time_ms}"
            )));
        }

        let node_entries = self.entries.entry(node_id.0.clone()).or_default();
        let entry = node_entries.get_mut(class);

        let ratio = (ref_time_ms / actual_time_ms)
            .clamp(f64::from(MIN_SPEED_FACTOR), f64::from(MAX_SPEED_FACTOR));
        let updated = PRIOR_WEIGHT * f64::from(entry.speed) + OBSERVATION_WEIGHT * ratio;
        entry.speed = (updated as f32).clamp(MIN_SPEED_FACTOR, MAX_SPEED_FACTOR);
        entry.observations = entry.observations.saturating_add(1);

        debug!(
            node = %node_id.0,
            ?class,
            new_speed = entry.speed,
            observations = entry.observations,
            "calibrated node speed factor"
        );
        Ok(entry.speed)
    }

    /// Current calibrated speed factor for `(node_id, class)` (defaults to `1.0`).
    pub fn speed_for(&self, node_id: &NodeId, class: TaskClass) -> f32 {
        self.entries
            .get(&node_id.0)
            .map(|e| e.get(class).speed)
            .unwrap_or(1.0)
    }

    /// Full entry including observation count, if present.
    pub fn entry_for(&self, node_id: &NodeId, class: TaskClass) -> Option<CalibrationEntry> {
        self.entries.get(&node_id.0).map(|e| *e.get(class))
    }

    /// Export `SpeedFactors` struct compatible with `mesh_types::v2::NodeAd`.
    pub fn speed_factors_for(&self, node_id: &NodeId) -> SpeedFactors {
        SpeedFactors {
            a1: self.speed_for(node_id, TaskClass::A1),
            a2: self.speed_for(node_id, TaskClass::A2),
            b: self.speed_for(node_id, TaskClass::B),
            c: self.speed_for(node_id, TaskClass::C),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn online_calibration_applies_0_8_and_0_2_weights() {
        let mut store = NodeCalibrationStore::new();
        let node = NodeId("worker-1".into());
        assert_eq!(store.speed_for(&node, TaskClass::A1), 1.0);

        // ref=10s, actual=5s => ratio=2.0 => 0.8*1.0 + 0.2*2.0 = 1.2
        let s1 = store
            .record_observation(&node, TaskClass::A1, 10_000.0, 5_000.0)
            .unwrap();
        assert!((s1 - 1.2).abs() < 1e-5, "s1={s1}");

        // Second step: 0.8*1.2 + 0.2*2.0 = 1.36
        let s2 = store
            .record_observation(&node, TaskClass::A1, 10_000.0, 5_000.0)
            .unwrap();
        assert!((s2 - 1.36).abs() < 1e-5, "s2={s2}");

        let factors = store.speed_factors_for(&node);
        assert!((factors.a1 - 1.36).abs() < 1e-5);
        assert_eq!(factors.a2, 1.0);
    }

    #[test]
    fn rejects_zero_or_nan_timings() {
        let mut store = NodeCalibrationStore::new();
        let node = NodeId("n1".into());
        assert!(store
            .record_observation(&node, TaskClass::B, 100.0, 0.0)
            .is_err());
        assert!(store
            .record_observation(&node, TaskClass::B, f64::NAN, 100.0)
            .is_err());
    }
}
