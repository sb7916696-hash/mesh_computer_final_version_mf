//! Resource profile store with EWMA + t-digest quantiles, P95 * 1.15 admission,
//! cold-start class priors, and anonymized cluster sharing.

use std::collections::BTreeMap;
use std::path::Path;

use mesh_types::v2::{ResourceRequest, TaskClass};
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::ProfileError;

/// Admission safety multiplier applied to P95 historical usage (`P95 * 1.15`).
pub const ADMISSION_SAFETY_MULTIPLIER: f64 = 1.15;

/// Default EWMA smoothing factor for profile metrics.
pub const DEFAULT_PROFILE_EWMA_ALPHA: f64 = 0.3;

/// Maximum number of progress curves retained per profile key.
const MAX_PROGRESS_CURVES: usize = 16;

/// Default t-digest compression factor.
const DEFAULT_TDIGEST_DELTA: f64 = 100.0;

/// Canonical profile key: `(exe_hash_or_path, norm_args, size_bucket_log2)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ProfileKey(pub String, pub String, pub u8);

impl ProfileKey {
    /// Construct a `ProfileKey` from explicit components.
    pub fn new(
        exe_hash_or_path: impl Into<String>,
        norm_args: impl Into<String>,
        size_bucket_log2: u8,
    ) -> Self {
        Self(
            exe_hash_or_path.into(),
            norm_args.into(),
            size_bucket_log2,
        )
    }

    /// Construct a `ProfileKey` from an executable identifier, raw argv, and input byte size.
    pub fn from_command(
        exe_hash_or_path: impl Into<String>,
        argv: &[String],
        input_bytes: u64,
    ) -> Self {
        Self(
            exe_hash_or_path.into(),
            normalize_args(argv),
            size_bucket_log2(input_bytes),
        )
    }

    pub fn exe_hash_or_path(&self) -> &str {
        &self.0
    }

    pub fn norm_args(&self) -> &str {
        &self.1
    }

    pub fn size_bucket_log2(&self) -> u8 {
        self.2
    }

    /// Convert to an anonymized key by hashing the executable path and normalized
    /// arguments with BLAKE3 so local paths/usernames never leave the node.
    pub fn anonymize(&self, salt: Option<&str>) -> ProfileKey {
        ProfileKey(
            anonymize_token(&self.0, salt),
            anonymize_token(&self.1, salt),
            self.2,
        )
    }
}

/// Compute `floor(log2(bytes))` bucket (0 for 0 bytes).
pub fn size_bucket_log2(bytes: u64) -> u8 {
    if bytes == 0 {
        0
    } else {
        bytes.ilog2() as u8
    }
}

/// Normalize an argument vector into a canonical signature string.
///
/// Flags are preserved, while file paths and pure numeric values are
/// collapsed into placeholders (`<path>`, `<num>`) so different runs of the
/// same invocation pattern map to the same profile key.
pub fn normalize_args(argv: &[String]) -> String {
    let mut parts = Vec::with_capacity(argv.len());
    for arg in argv {
        if arg.starts_with('-') {
            if let Some((flag, val)) = arg.split_once('=') {
                parts.push(format!("{flag}={}", normalize_value(val)));
            } else {
                parts.push(arg.clone());
            }
        } else {
            parts.push(normalize_value(arg).to_string());
        }
    }
    parts.join(" ")
}

fn normalize_value(val: &str) -> &'static str {
    if val.is_empty() {
        ""
    } else if val.parse::<f64>().is_ok() {
        "<num>"
    } else if val.contains('/') || val.contains('\\') || val.contains(':') {
        "<path>"
    } else if val.len() >= 16 && val.bytes().all(|b| b.is_ascii_hexdigit()) {
        "<hex>"
    } else {
        "<arg>"
    }
}

/// Anonymize a string token deterministically using BLAKE3.
pub fn anonymize_token(raw: &str, salt: Option<&str>) -> String {
    let mut hasher = blake3::Hasher::new();
    if let Some(s) = salt {
        hasher.update(s.as_bytes());
        hasher.update(b"|");
    }
    hasher.update(raw.as_bytes());
    hasher.finalize().to_hex().to_string()
}

/// A centroid inside a merging 1D t-digest.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
struct Centroid {
    mean: f64,
    weight: f64,
}

/// Streaming merging t-digest quantile estimator.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TDigest {
    delta: f64,
    centroids: Vec<Centroid>,
    total_weight: f64,
    min: f64,
    max: f64,
}

impl Default for TDigest {
    fn default() -> Self {
        Self::new(DEFAULT_TDIGEST_DELTA)
    }
}

impl TDigest {
    /// Create a new empty t-digest with compression parameter `delta`.
    pub fn new(delta: f64) -> Self {
        let delta = if delta.is_finite() && delta >= 10.0 {
            delta
        } else {
            DEFAULT_TDIGEST_DELTA
        };
        Self {
            delta,
            centroids: Vec::new(),
            total_weight: 0.0,
            min: f64::INFINITY,
            max: f64::NEG_INFINITY,
        }
    }

    /// Observe a single finite sample with weight 1.0.
    pub fn observe(&mut self, value: f64) {
        if !value.is_finite() {
            return;
        }
        self.observe_weighted(value, 1.0);
    }

    fn observe_weighted(&mut self, value: f64, weight: f64) {
        if !value.is_finite() || !weight.is_finite() || weight <= 0.0 {
            return;
        }
        if value < self.min {
            self.min = value;
        }
        if value > self.max {
            self.max = value;
        }
        self.centroids.push(Centroid {
            mean: value,
            weight,
        });
        self.total_weight += weight;
        if self.centroids.len() > (self.delta as usize) * 4 {
            self.compress();
        }
    }

    /// Merge another t-digest into this one.
    pub fn merge(&mut self, other: &TDigest) {
        if other.total_weight <= 0.0 {
            return;
        }
        if other.min < self.min {
            self.min = other.min;
        }
        if other.max > self.max {
            self.max = other.max;
        }
        self.centroids.extend_from_slice(&other.centroids);
        self.total_weight += other.total_weight;
        self.compress();
    }

    /// Number of samples observed.
    pub fn count(&self) -> f64 {
        self.total_weight
    }

    /// Minimum observed value, if any.
    pub fn min(&self) -> Option<f64> {
        (self.total_weight > 0.0).then_some(self.min)
    }

    /// Maximum observed value, if any.
    pub fn max(&self) -> Option<f64> {
        (self.total_weight > 0.0).then_some(self.max)
    }

    /// Estimate the `q`-th quantile (`0.0 <= q <= 1.0`).
    pub fn quantile(&mut self, q: f64) -> Option<f64> {
        if self.total_weight <= 0.0 || self.centroids.is_empty() {
            return None;
        }
        self.compress();
        let q = q.clamp(0.0, 1.0);
        if q == 0.0 {
            return Some(self.min);
        }
        if q == 1.0 {
            return Some(self.max);
        }
        if self.centroids.len() == 1 {
            return Some(self.centroids[0].mean);
        }

        let target = q * self.total_weight;
        let mut cumulative = 0.0;
        let n = self.centroids.len();

        for i in 0..n {
            let c = self.centroids[i];
            let mid = cumulative + c.weight * 0.5;
            if i == 0 && target < mid {
                let frac = target / (c.weight * 0.5).max(f64::EPSILON);
                return Some(self.min + frac * (c.mean - self.min));
            }
            if i + 1 < n {
                let next = self.centroids[i + 1];
                let next_mid = cumulative + c.weight + next.weight * 0.5;
                if target <= next_mid {
                    let span = (next_mid - mid).max(f64::EPSILON);
                    let frac = (target - mid) / span;
                    return Some(c.mean + frac * (next.mean - c.mean));
                }
            } else {
                let tail = (self.total_weight - mid).max(f64::EPSILON);
                let frac = ((target - mid) / tail).clamp(0.0, 1.0);
                return Some(c.mean + frac * (self.max - c.mean));
            }
            cumulative += c.weight;
        }

        Some(self.max)
    }

    /// Median (P50) estimate.
    pub fn p50(&mut self) -> Option<f64> {
        self.quantile(0.50)
    }

    /// 95th percentile (P95) estimate.
    pub fn p95(&mut self) -> Option<f64> {
        self.quantile(0.95)
    }

    fn compress(&mut self) {
        if self.centroids.len() <= 1 || self.total_weight <= 0.0 {
            return;
        }
        self.centroids
            .sort_by(|a, b| a.mean.total_cmp(&b.mean));

        let mut merged: Vec<Centroid> = Vec::with_capacity(self.centroids.len().min(self.delta as usize + 2));
        let mut current = self.centroids[0];
        let mut weight_so_far = 0.0;
        let total = self.total_weight;

        for &next in &self.centroids[1..] {
            let q0 = (weight_so_far / total).clamp(0.0, 1.0);
            let q1 = ((weight_so_far + current.weight + next.weight) / total).clamp(0.0, 1.0);
            // Scale-function k_1(q) maximum centroid weight limit.
            let q_mid = 0.5 * (q0 + q1);
            let max_weight = (4.0 * total * q_mid * (1.0 - q_mid) / self.delta).max(1.0);
            if current.weight + next.weight <= max_weight {
                let combined_w = current.weight + next.weight;
                current.mean =
                    (current.mean * current.weight + next.mean * next.weight) / combined_w;
                current.weight = combined_w;
            } else {
                weight_so_far += current.weight;
                merged.push(current);
                current = next;
            }
        }
        merged.push(current);
        self.centroids = merged;
    }
}

/// EWMA + t-digest statistics for a single resource dimension.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetricSummary {
    pub ewma: Option<f64>,
    pub alpha: f64,
    pub digest: TDigest,
}

impl Default for MetricSummary {
    fn default() -> Self {
        Self::new(DEFAULT_PROFILE_EWMA_ALPHA)
    }
}

impl MetricSummary {
    pub fn new(alpha: f64) -> Self {
        let alpha = if alpha.is_finite() && alpha > 0.0 && alpha <= 1.0 {
            alpha
        } else {
            DEFAULT_PROFILE_EWMA_ALPHA
        };
        Self {
            ewma: None,
            alpha,
            digest: TDigest::default(),
        }
    }

    pub fn observe(&mut self, value: f64) {
        if !value.is_finite() || value < 0.0 {
            return;
        }
        self.ewma = Some(match self.ewma {
            Some(prev) => self.alpha * value + (1.0 - self.alpha) * prev,
            None => value,
        });
        self.digest.observe(value);
    }

    pub fn merge(&mut self, other: &MetricSummary) {
        self.digest.merge(&other.digest);
        self.ewma = match (self.ewma, other.ewma) {
            (Some(a), Some(b)) => Some(0.5 * (a + b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
    }

    pub fn p50(&mut self) -> Option<f64> {
        self.digest.p50()
    }

    pub fn p95(&mut self) -> Option<f64> {
        self.digest.p95()
    }
}

/// A single sample along a task's progress curve.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ProgressSample {
    pub elapsed_ms: u64,
    pub progress: f32,
}

/// Observed progress trajectory for one run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ProgressCurve {
    pub total_wall_ms: u64,
    pub samples: Vec<ProgressSample>,
}

/// Observation recorded after a task run finishes (or aborts).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RunObservation {
    pub peak_working_set_bytes: u64,
    pub peak_commit_bytes: u64,
    pub peak_vram_bytes: u64,
    pub cpu_seconds: f64,
    pub wall_time_ms: u64,
    pub bytes_read: u64,
    pub bytes_written: u64,
    pub child_process_count: u32,
    pub progress_curve: Option<ProgressCurve>,
}

/// Stored resource profile for one `ProfileKey`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceProfile {
    pub key: ProfileKey,
    pub class: TaskClass,
    pub run_count: u64,
    pub peak_working_set_bytes: MetricSummary,
    pub peak_commit_bytes: MetricSummary,
    pub peak_vram_bytes: MetricSummary,
    pub cpu_seconds: MetricSummary,
    pub wall_time_ms: MetricSummary,
    pub bytes_read: MetricSummary,
    pub bytes_written: MetricSummary,
    pub child_process_count: MetricSummary,
    pub progress_curves: Vec<ProgressCurve>,
}

impl ResourceProfile {
    pub fn new(key: ProfileKey, class: TaskClass) -> Self {
        Self {
            key,
            class,
            run_count: 0,
            peak_working_set_bytes: MetricSummary::default(),
            peak_commit_bytes: MetricSummary::default(),
            peak_vram_bytes: MetricSummary::default(),
            cpu_seconds: MetricSummary::default(),
            wall_time_ms: MetricSummary::default(),
            bytes_read: MetricSummary::default(),
            bytes_written: MetricSummary::default(),
            child_process_count: MetricSummary::default(),
            progress_curves: Vec::new(),
        }
    }

    /// Record a completed run into every metric tracker.
    pub fn record(&mut self, obs: &RunObservation) {
        self.run_count = self.run_count.saturating_add(1);
        self.peak_working_set_bytes
            .observe(obs.peak_working_set_bytes as f64);
        self.peak_commit_bytes.observe(obs.peak_commit_bytes as f64);
        self.peak_vram_bytes.observe(obs.peak_vram_bytes as f64);
        self.cpu_seconds.observe(obs.cpu_seconds.max(0.0));
        self.wall_time_ms.observe(obs.wall_time_ms as f64);
        self.bytes_read.observe(obs.bytes_read as f64);
        self.bytes_written.observe(obs.bytes_written as f64);
        self.child_process_count
            .observe(obs.child_process_count as f64);
        if let Some(curve) = &obs.progress_curve {
            if self.progress_curves.len() >= MAX_PROGRESS_CURVES {
                self.progress_curves.remove(0);
            }
            self.progress_curves.push(curve.clone());
        }
    }

    /// Merge another profile's statistical summaries into this profile.
    pub fn merge(&mut self, other: &ResourceProfile) {
        self.run_count = self.run_count.saturating_add(other.run_count);
        self.peak_working_set_bytes
            .merge(&other.peak_working_set_bytes);
        self.peak_commit_bytes.merge(&other.peak_commit_bytes);
        self.peak_vram_bytes.merge(&other.peak_vram_bytes);
        self.cpu_seconds.merge(&other.cpu_seconds);
        self.wall_time_ms.merge(&other.wall_time_ms);
        self.bytes_read.merge(&other.bytes_read);
        self.bytes_written.merge(&other.bytes_written);
        self.child_process_count.merge(&other.child_process_count);
    }

    /// Compute the admission `ResourceRequest` using `P95 * 1.15`.
    pub fn admission_request(&mut self) -> ResourceRequest {
        let scale_u64 = |val: Option<f64>| -> u64 {
            match val {
                Some(v) if v.is_finite() && v > 0.0 => {
                    (v * ADMISSION_SAFETY_MULTIPLIER).ceil() as u64
                }
                _ => 0,
            }
        };

        let mem_bytes = scale_u64(self.peak_working_set_bytes.p95());
        let commit_bytes = scale_u64(self.peak_commit_bytes.p95()).max(mem_bytes);
        let vram_bytes = scale_u64(self.peak_vram_bytes.p95());
        let disk_bytes = scale_u64(self.bytes_written.p95());
        let wall_hint_ms = scale_u64(self.wall_time_ms.p95());

        let cpu_p95 = self.cpu_seconds.p95().unwrap_or(0.0);
        let wall_s = (self.wall_time_ms.p95().unwrap_or(1_000.0) / 1_000.0).max(0.001);
        let cpu_cores = if cpu_p95 > 0.0 {
            ((cpu_p95 / wall_s) * ADMISSION_SAFETY_MULTIPLIER)
                .clamp(0.25, 128.0) as f32
        } else {
            1.0
        };

        ResourceRequest {
            cpu_cores,
            mem_bytes,
            commit_bytes,
            vram_bytes,
            gpu_time_share: if vram_bytes > 0 { 1.0 } else { 0.0 },
            disk_bytes,
            net_bps: 0,
            wall_hint_ms,
        }
    }
}

/// Anonymized profile exported for cluster sharing across nodes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnonymizedProfile {
    pub key: ProfileKey,
    pub class: TaskClass,
    pub run_count: u64,
    pub peak_working_set_bytes: MetricSummary,
    pub peak_commit_bytes: MetricSummary,
    pub peak_vram_bytes: MetricSummary,
    pub cpu_seconds: MetricSummary,
    pub wall_time_ms: MetricSummary,
    pub bytes_read: MetricSummary,
    pub bytes_written: MetricSummary,
    pub child_process_count: MetricSummary,
}

/// Cold-start class priors per Section 9 when no historical profile exists.
pub fn cold_start_prior(class: TaskClass, model_weights_bytes: Option<u64>) -> ResourceRequest {
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;
    match class {
        TaskClass::A1 => ResourceRequest {
            cpu_cores: 1.0,
            mem_bytes: 512 * MIB,
            commit_bytes: 512 * MIB,
            vram_bytes: 0,
            gpu_time_share: 0.0,
            disk_bytes: 256 * MIB,
            net_bps: 0,
            wall_hint_ms: 10_000,
        },
        TaskClass::A2 => ResourceRequest {
            cpu_cores: 2.0,
            mem_bytes: GIB,
            commit_bytes: GIB,
            vram_bytes: 0,
            gpu_time_share: 0.0,
            disk_bytes: GIB,
            net_bps: 0,
            wall_hint_ms: 30_000,
        },
        TaskClass::B => {
            let weights = model_weights_bytes.unwrap_or(4 * GIB);
            let overhead = GIB;
            let total_vram = weights.saturating_add(overhead);
            ResourceRequest {
                cpu_cores: 2.0,
                mem_bytes: (weights / 2).max(GIB),
                commit_bytes: (weights / 2).max(GIB),
                vram_bytes: total_vram,
                gpu_time_share: 1.0,
                disk_bytes: weights,
                net_bps: 0,
                wall_hint_ms: 5_000,
            }
        }
        TaskClass::C => ResourceRequest {
            cpu_cores: 4.0,
            mem_bytes: 4 * GIB,
            commit_bytes: 4 * GIB,
            vram_bytes: 4 * GIB,
            gpu_time_share: 1.0,
            disk_bytes: 512 * MIB,
            net_bps: 30_000_000,
            wall_hint_ms: 60_000,
        },
        TaskClass::D => ResourceRequest {
            cpu_cores: 1.0,
            mem_bytes: 256 * MIB,
            commit_bytes: 256 * MIB,
            vram_bytes: 0,
            gpu_time_share: 0.0,
            disk_bytes: 0,
            net_bps: 0,
            wall_hint_ms: 1_000,
        },
    }
}

/// Probe-window stop criteria for cold-start tasks (up to 3 s or 256 MiB commit growth).
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ProbeWindow {
    pub max_duration_ms: u64,
    pub max_commit_growth_bytes: u64,
}

impl Default for ProbeWindow {
    fn default() -> Self {
        Self {
            max_duration_ms: 3_000,
            max_commit_growth_bytes: 256 * 1024 * 1024,
        }
    }
}

impl ProbeWindow {
    /// Returns `true` when the cold-start probe window should end and trigger a decision.
    pub fn should_stop_probe(&self, elapsed_ms: u64, commit_growth_bytes: u64) -> bool {
        elapsed_ms >= self.max_duration_ms || commit_growth_bytes >= self.max_commit_growth_bytes
    }
}

/// In-memory and JSON-persistable resource profile store.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProfileStore {
    #[serde(with = "profile_map_serde")]
    profiles: BTreeMap<ProfileKey, ResourceProfile>,
    #[serde(with = "profile_map_serde")]
    anonymized_priors: BTreeMap<ProfileKey, ResourceProfile>,
}

mod profile_map_serde {
    use super::*;
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        map: &BTreeMap<ProfileKey, ResourceProfile>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let list: Vec<&ResourceProfile> = map.values().collect();
        list.serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<BTreeMap<ProfileKey, ResourceProfile>, D::Error> {
        let list = Vec::<ResourceProfile>::deserialize(deserializer)?;
        Ok(list.into_iter().map(|p| (p.key.clone(), p)).collect())
    }
}

impl ProfileStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a completed run under `key`.
    pub fn record_run(&mut self, key: ProfileKey, class: TaskClass, obs: &RunObservation) {
        let entry = self
            .profiles
            .entry(key.clone())
            .or_insert_with(|| ResourceProfile::new(key, class));
        entry.class = class;
        entry.record(obs);
    }

    /// Look up an exact local profile.
    pub fn get(&self, key: &ProfileKey) -> Option<&ResourceProfile> {
        self.profiles.get(key)
    }

    /// Number of local profile keys stored.
    pub fn len(&self) -> usize {
        self.profiles.len()
    }

    pub fn is_empty(&self) -> bool {
        self.profiles.is_empty()
    }

    /// Predict the admission `ResourceRequest` for `key`:
    /// 1. Local profile (`P95 * 1.15`) if present.
    /// 2. Imported anonymized cluster prior (`P95 * 1.15`) matching `key.anonymize(salt)`.
    /// 3. Cold-start prior for `class`.
    pub fn predict_admission_request(
        &mut self,
        key: &ProfileKey,
        class: TaskClass,
        model_weights_bytes: Option<u64>,
        anonymize_salt: Option<&str>,
    ) -> ResourceRequest {
        if let Some(profile) = self.profiles.get_mut(key) {
            if profile.run_count > 0 {
                return profile.admission_request();
            }
        }
        let anon_key = key.anonymize(anonymize_salt);
        if let Some(prior) = self.anonymized_priors.get_mut(&anon_key) {
            if prior.run_count > 0 {
                return prior.admission_request();
            }
        }
        cold_start_prior(class, model_weights_bytes)
    }

    /// Export all local profiles with anonymized keys (no raw local paths/args).
    pub fn export_anonymized(&self, salt: Option<&str>) -> Vec<AnonymizedProfile> {
        self.profiles
            .values()
            .map(|p| AnonymizedProfile {
                key: p.key.anonymize(salt),
                class: p.class,
                run_count: p.run_count,
                peak_working_set_bytes: p.peak_working_set_bytes.clone(),
                peak_commit_bytes: p.peak_commit_bytes.clone(),
                peak_vram_bytes: p.peak_vram_bytes.clone(),
                cpu_seconds: p.cpu_seconds.clone(),
                wall_time_ms: p.wall_time_ms.clone(),
                bytes_read: p.bytes_read.clone(),
                bytes_written: p.bytes_written.clone(),
                child_process_count: p.child_process_count.clone(),
            })
            .collect()
    }

    /// Import anonymized profiles shared by peer nodes / coordinator.
    pub fn import_anonymized(&mut self, profiles: &[AnonymizedProfile]) -> usize {
        let mut imported = 0;
        for item in profiles {
            if item.run_count == 0 {
                continue;
            }
            let incoming = ResourceProfile {
                key: item.key.clone(),
                class: item.class,
                run_count: item.run_count,
                peak_working_set_bytes: item.peak_working_set_bytes.clone(),
                peak_commit_bytes: item.peak_commit_bytes.clone(),
                peak_vram_bytes: item.peak_vram_bytes.clone(),
                cpu_seconds: item.cpu_seconds.clone(),
                wall_time_ms: item.wall_time_ms.clone(),
                bytes_read: item.bytes_read.clone(),
                bytes_written: item.bytes_written.clone(),
                child_process_count: item.child_process_count.clone(),
                progress_curves: Vec::new(),
            };
            self.anonymized_priors
                .entry(item.key.clone())
                .and_modify(|existing| existing.merge(&incoming))
                .or_insert(incoming);
            imported += 1;
        }
        debug!(imported, "imported anonymized profiles into store");
        imported
    }

    /// Persist the profile store to disk atomically via a temporary sibling file.
    pub fn save_to_file(&self, path: &Path) -> Result<(), ProfileError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp_path = path.with_extension("json.tmp");
        let payload = serde_json::to_vec_pretty(self)?;
        std::fs::write(&tmp_path, payload)?;
        std::fs::rename(&tmp_path, path)?;
        Ok(())
    }

    /// Load a profile store from disk.
    pub fn load_from_file(path: &Path) -> Result<Self, ProfileError> {
        let bytes = std::fs::read(path)?;
        Ok(serde_json::from_slice(&bytes)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tdigest_p50_and_p95_are_accurate() {
        let mut td = TDigest::default();
        for i in 1..=1000 {
            td.observe(i as f64);
        }
        let p50 = td.p50().unwrap();
        let p95 = td.p95().unwrap();
        assert!((p50 - 500.5).abs() < 15.0, "p50={p50}");
        assert!((p95 - 950.0).abs() < 15.0, "p95={p95}");
    }

    #[test]
    fn admission_formula_is_p95_times_1_15() {
        let mut store = ProfileStore::new();
        let key = ProfileKey::from_command(
            "ffmpeg.exe",
            &["-i".into(), "C:\\Users\\alice\\video.mp4".into(), "-crf".into(), "23".into()],
            64 * 1024 * 1024,
        );
        assert_eq!(key.size_bucket_log2(), 26);
        assert_eq!(key.norm_args(), "-i <path> -crf <num>");

        for i in 1..=100 {
            store.record_run(
                key.clone(),
                TaskClass::A2,
                &RunObservation {
                    peak_working_set_bytes: i * 10 * 1024 * 1024,
                    peak_commit_bytes: i * 12 * 1024 * 1024,
                    peak_vram_bytes: 0,
                    cpu_seconds: 20.0,
                    wall_time_ms: 10_000,
                    bytes_read: 64 * 1024 * 1024,
                    bytes_written: 10 * 1024 * 1024,
                    child_process_count: 1,
                    progress_curve: None,
                },
            );
        }

        let req = store.predict_admission_request(&key, TaskClass::A2, None, None);
        // P95 of 1..=100 * 10 MiB is ~950 MiB -> * 1.15 ~= 1092.5 MiB
        let expected_low = (900.0 * 1024.0 * 1024.0 * 1.15) as u64;
        let expected_high = (1000.0 * 1024.0 * 1024.0 * 1.15) as u64;
        assert!(
            req.mem_bytes >= expected_low && req.mem_bytes <= expected_high,
            "mem_bytes={}",
            req.mem_bytes
        );
    }

    #[test]
    fn anonymized_export_hides_paths_and_transfers_priors() {
        let mut node_a = ProfileStore::new();
        let key = ProfileKey::from_command(
            "C:\\Users\\Alice\\tools\\render.exe",
            &["--input".into(), "C:\\Users\\Alice\\secret\\scene.blend".into()],
            1024 * 1024,
        );
        for _ in 0..10 {
            node_a.record_run(
                key.clone(),
                TaskClass::A2,
                &RunObservation {
                    peak_working_set_bytes: 2 * 1024 * 1024 * 1024,
                    peak_commit_bytes: 2 * 1024 * 1024 * 1024,
                    peak_vram_bytes: 1024 * 1024 * 1024,
                    cpu_seconds: 15.0,
                    wall_time_ms: 5_000,
                    ..Default::default()
                },
            );
        }

        let exported = node_a.export_anonymized(Some("room-salt"));
        assert_eq!(exported.len(), 1);
        assert!(!exported[0].key.0.contains("Alice"));
        assert!(!exported[0].key.1.contains("Alice"));

        let mut node_b = ProfileStore::new();
        assert_eq!(node_b.import_anonymized(&exported), 1);

        let pred = node_b.predict_admission_request(&key, TaskClass::A2, None, Some("room-salt"));
        assert!(pred.vram_bytes >= 1024 * 1024 * 1024);
        assert!(pred.mem_bytes >= 2 * 1024 * 1024 * 1024);
    }

    #[test]
    fn cold_start_priors_and_persistence_roundtrip() {
        let mut store = ProfileStore::new();
        let unknown = ProfileKey::new("unknown.exe", "", 0);
        let a1 = store.predict_admission_request(&unknown, TaskClass::A1, None, None);
        assert_eq!(a1.mem_bytes, 512 * 1024 * 1024);
        assert_eq!(a1.cpu_cores, 1.0);

        let probe = ProbeWindow::default();
        assert!(!probe.should_stop_probe(1000, 64 * 1024 * 1024));
        assert!(probe.should_stop_probe(3000, 0));
        assert!(probe.should_stop_probe(500, 256 * 1024 * 1024));

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profiles.json");
        store.record_run(
            unknown.clone(),
            TaskClass::A1,
            &RunObservation {
                peak_working_set_bytes: 128 * 1024 * 1024,
                ..Default::default()
            },
        );
        store.save_to_file(&path).unwrap();
        let loaded = ProfileStore::load_from_file(&path).unwrap();
        assert_eq!(loaded.len(), 1);
    }
}
