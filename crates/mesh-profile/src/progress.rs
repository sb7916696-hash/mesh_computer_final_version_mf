//! Progress extractors (`ffmpeg -progress`, stdout percentages, file growth)
//! and Freeze-Decide-Resume restart-vs-continue calculation (Section 8.5 & 9).

use serde::{Deserialize, Serialize};

/// Origin of a progress measurement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgressSource {
    FfmpegProgress,
    StdoutPercent,
    FileGrowth,
    Unknown,
}

/// Normalized progress reading (`0.0..=1.0`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgressUpdate {
    pub fraction: f32,
    pub source: ProgressSource,
    pub detail: Option<String>,
}

/// Common trait for line-oriented or state-based progress extractors.
pub trait ProgressExtractor: Send + Sync {
    fn feed_line(&mut self, line: &str) -> Option<ProgressUpdate>;
    fn current_fraction(&self) -> f32;
}

/// Extractor for `ffmpeg -progress pipe:1` key-value output.
#[derive(Debug, Clone, Default)]
pub struct FfmpegProgressExtractor {
    total_duration_us: u64,
    total_frames: Option<u64>,
    last_out_time_us: u64,
    last_frame: u64,
    last_fraction: f32,
}

impl FfmpegProgressExtractor {
    pub fn new(total_duration_us: u64, total_frames: Option<u64>) -> Self {
        Self {
            total_duration_us,
            total_frames,
            last_out_time_us: 0,
            last_frame: 0,
            last_fraction: 0.0,
        }
    }
}

impl ProgressExtractor for FfmpegProgressExtractor {
    fn feed_line(&mut self, line: &str) -> Option<ProgressUpdate> {
        let trimmed = line.trim();
        let (key, val) = trimmed.split_once('=')?;
        match key.trim() {
            "out_time_us" => {
                if let Ok(us) = val.trim().parse::<u64>() {
                    self.last_out_time_us = us;
                    if self.total_duration_us > 0 {
                        self.last_fraction =
                            (us as f64 / self.total_duration_us as f64).clamp(0.0, 1.0) as f32;
                        return Some(ProgressUpdate {
                            fraction: self.last_fraction,
                            source: ProgressSource::FfmpegProgress,
                            detail: Some(format!("out_time_us={us}")),
                        });
                    }
                }
                None
            }
            "out_time_ms" => {
                // Note: ffmpeg `-progress` historically reports microseconds in `out_time_ms` too,
                // unless clearly millisecond-scaled; treat same as out_time_us if `out_time_us` absent.
                if let Ok(raw) = val.trim().parse::<u64>() {
                    if self.total_duration_us > 0 && raw <= self.total_duration_us * 2 {
                        self.last_out_time_us = raw;
                        self.last_fraction =
                            (raw as f64 / self.total_duration_us as f64).clamp(0.0, 1.0) as f32;
                        return Some(ProgressUpdate {
                            fraction: self.last_fraction,
                            source: ProgressSource::FfmpegProgress,
                            detail: Some(format!("out_time_ms={raw}")),
                        });
                    }
                }
                None
            }
            "out_time" => {
                if let Some(us) = parse_hhmmss_to_us(val.trim()) {
                    self.last_out_time_us = us;
                    if self.total_duration_us > 0 {
                        self.last_fraction =
                            (us as f64 / self.total_duration_us as f64).clamp(0.0, 1.0) as f32;
                        return Some(ProgressUpdate {
                            fraction: self.last_fraction,
                            source: ProgressSource::FfmpegProgress,
                            detail: Some(format!("out_time={}", val.trim())),
                        });
                    }
                }
                None
            }
            "frame" => {
                if let Ok(frame) = val.trim().parse::<u64>() {
                    self.last_frame = frame;
                    if let Some(total) = self.total_frames.filter(|&t| t > 0) {
                        self.last_fraction = (frame as f64 / total as f64).clamp(0.0, 1.0) as f32;
                        return Some(ProgressUpdate {
                            fraction: self.last_fraction,
                            source: ProgressSource::FfmpegProgress,
                            detail: Some(format!("frame={frame}/{total}")),
                        });
                    }
                }
                None
            }
            "progress" if val.trim() == "end" => {
                self.last_fraction = 1.0;
                Some(ProgressUpdate {
                    fraction: 1.0,
                    source: ProgressSource::FfmpegProgress,
                    detail: Some("progress=end".into()),
                })
            }
            _ => None,
        }
    }

    fn current_fraction(&self) -> f32 {
        self.last_fraction
    }
}

fn parse_hhmmss_to_us(s: &str) -> Option<u64> {
    let mut parts = s.split(':');
    let h: u64 = parts.next()?.parse().ok()?;
    let m: u64 = parts.next()?.parse().ok()?;
    let sec_str = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let (sec, frac_us) = if let Some((whole, frac)) = sec_str.split_once('.') {
        let s_val: u64 = whole.parse().ok()?;
        let padded = format!("{frac:0<6}");
        let f_val: u64 = padded.get(..6)?.parse().ok()?;
        (s_val, f_val)
    } else {
        (sec_str.parse().ok()?, 0)
    };
    Some(((h * 3600 + m * 60 + sec) * 1_000_000) + frac_us)
}

/// Pure-Rust extractor matching stdout percentage indicators such as
/// `"42%"`, `"Progress: 67.5%"`, `"[ 80%]"`, or `"12/40"` when enabled.
#[derive(Debug, Clone, Default)]
pub struct StdoutPercentExtractor {
    required_prefix: Option<String>,
    allow_ratio: bool,
    last_fraction: f32,
}

impl StdoutPercentExtractor {
    pub fn new(required_prefix: Option<String>, allow_ratio: bool) -> Self {
        Self {
            required_prefix,
            allow_ratio,
            last_fraction: 0.0,
        }
    }

    fn extract_percent(line: &str) -> Option<f32> {
        let bytes = line.as_bytes();
        for (idx, &b) in bytes.iter().enumerate() {
            if b == b'%' {
                // Walk backwards across optional space and numeric characters.
                let mut start = idx;
                while start > 0 && bytes[start - 1] == b' ' {
                    start -= 1;
                }
                let num_end = start;
                while start > 0 && (bytes[start - 1].is_ascii_digit() || bytes[start - 1] == b'.')
                {
                    start -= 1;
                }
                if start < num_end {
                    if let Ok(pct) = line[start..num_end].parse::<f32>() {
                        if pct.is_finite() && (0.0..=100.0).contains(&pct) {
                            return Some((pct / 100.0).clamp(0.0, 1.0));
                        }
                    }
                }
            }
        }
        None
    }

    fn extract_ratio(line: &str) -> Option<f32> {
        for token in line.split_whitespace() {
            let clean = token.trim_matches(|c: char| !c.is_ascii_digit() && c != '/');
            if let Some((num, den)) = clean.split_once('/') {
                if let (Ok(n), Ok(d)) = (num.parse::<u64>(), den.parse::<u64>()) {
                    if d > 0 && n <= d {
                        return Some((n as f64 / d as f64).clamp(0.0, 1.0) as f32);
                    }
                }
            }
        }
        None
    }
}

impl ProgressExtractor for StdoutPercentExtractor {
    fn feed_line(&mut self, line: &str) -> Option<ProgressUpdate> {
        if let Some(prefix) = &self.required_prefix {
            if !line.contains(prefix) {
                return None;
            }
        }
        let frac = Self::extract_percent(line)
            .or_else(|| self.allow_ratio.then(|| Self::extract_ratio(line)).flatten())?;
        self.last_fraction = frac.max(self.last_fraction);
        Some(ProgressUpdate {
            fraction: self.last_fraction,
            source: ProgressSource::StdoutPercent,
            detail: Some(line.trim().to_string()),
        })
    }

    fn current_fraction(&self) -> f32 {
        self.last_fraction
    }
}

/// File-growth heuristic progress tracker.
///
/// Compares current output bytes against `expected_bytes` (capped at `0.99` until
/// explicit completion, or estimates progress from asymptotic rate when expected
/// size is unknown).
#[derive(Debug, Clone)]
pub struct FileGrowthExtractor {
    expected_bytes: Option<u64>,
    observed_bytes: u64,
    last_fraction: f32,
}

impl FileGrowthExtractor {
    pub fn new(expected_bytes: Option<u64>) -> Self {
        Self {
            expected_bytes,
            observed_bytes: 0,
            last_fraction: 0.0,
        }
    }

    pub fn observe_bytes(&mut self, current_bytes: u64) -> ProgressUpdate {
        self.observed_bytes = self.observed_bytes.max(current_bytes);
        let frac = match self.expected_bytes {
            Some(exp) if exp > 0 => (self.observed_bytes as f64 / exp as f64).clamp(0.0, 0.99) as f32,
            _ => {
                // Without an expected size, conservatively assume monotonic bounded growth
                // that never tricks the decider into thinking the job is almost finished.
                if self.observed_bytes == 0 {
                    0.0
                } else {
                    ((self.observed_bytes as f64) / (self.observed_bytes as f64 + 64.0 * 1024.0 * 1024.0))
                        .clamp(0.0, 0.5) as f32
                }
            }
        };
        self.last_fraction = frac.max(self.last_fraction);
        ProgressUpdate {
            fraction: self.last_fraction,
            source: ProgressSource::FileGrowth,
            detail: Some(format!("bytes={}", self.observed_bytes)),
        }
    }

    pub fn current_fraction(&self) -> f32 {
        self.last_fraction
    }
}

/// Inputs to the Freeze-Decide-Resume restart-vs-continue formula (Section 8.5).
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct RestartDecisionInput {
    /// Observed completion fraction in `[0.0, 1.0]` (`0.0` if unknown).
    pub progress: f32,
    /// Predicted total local compute time in milliseconds under normal conditions.
    pub t_compute_local_ms: f64,
    /// Pressure slowdown factor locally (`>= 1.0`).
    pub pressure_factor: f64,
    /// Predicted remote total completion time (`stage + compute + return + wait`).
    pub t_remote_total_ms: f64,
    /// Restart penalty in milliseconds (e.g. startup/freeze overhead).
    pub restart_penalty_ms: f64,
    /// Current committed memory of the process/node.
    pub commit_used_bytes: u64,
    /// Commit limit (95% threshold triggers immediate remote restart).
    pub commit_limit_bytes: u64,
}

/// Outcome of the Freeze-Decide-Resume restart-vs-continue test.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RestartDecisionOutcome {
    pub should_restart_remotely: bool,
    pub imminent_oom: bool,
    pub local_remaining_ms: f64,
    pub remote_with_penalty_ms: f64,
    pub reason: String,
}

/// Evaluate whether a frozen restartable task should restart remotely or continue locally.
///
/// Formula:
/// - If `commit_limit > 0` and `commit_used / commit_limit > 0.95`: imminent OOM -> restart remotely.
/// - Otherwise: `T_local_remaining = (1 - progress) * T_compute_local * pressure_factor`.
///   Restart remotely iff `T_remote_total + restart_penalty < T_local_remaining`.
pub fn evaluate_restart_vs_continue(input: &RestartDecisionInput) -> RestartDecisionOutcome {
    let progress = input.progress.clamp(0.0, 1.0) as f64;
    let pressure_factor = if input.pressure_factor.is_finite() && input.pressure_factor >= 1.0 {
        input.pressure_factor
    } else {
        1.0
    };
    let local_remaining_ms =
        ((1.0 - progress) * input.t_compute_local_ms.max(0.0) * pressure_factor).max(0.0);
    let remote_with_penalty_ms =
        (input.t_remote_total_ms.max(0.0) + input.restart_penalty_ms.max(0.0)).max(0.0);

    let imminent_oom = input.commit_limit_bytes > 0
        && (input.commit_used_bytes as f64 / input.commit_limit_bytes as f64) > 0.95;

    if imminent_oom {
        return RestartDecisionOutcome {
            should_restart_remotely: true,
            imminent_oom: true,
            local_remaining_ms,
            remote_with_penalty_ms,
            reason: "memory commit exceeds 95% of limit (imminent OOM); restarting remotely"
                .to_string(),
        };
    }

    let should_restart = remote_with_penalty_ms < local_remaining_ms;
    let reason = if should_restart {
        format!(
            "remote ({remote_with_penalty_ms:.0} ms) beats local remaining ({local_remaining_ms:.0} ms at {:.0}% progress)",
            progress * 100.0
        )
    } else {
        format!(
            "continuing locally ({local_remaining_ms:.0} ms remaining at {:.0}% progress) beats remote ({remote_with_penalty_ms:.0} ms)",
            progress * 100.0
        )
    };

    RestartDecisionOutcome {
        should_restart_remotely: should_restart,
        imminent_oom: false,
        local_remaining_ms,
        remote_with_penalty_ms,
        reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ffmpeg_progress_extractor_parses_time_and_end() {
        let mut ext = FfmpegProgressExtractor::new(60_000_000, Some(1800));
        assert!(ext.feed_line("frame=450").is_some());
        assert!((ext.current_fraction() - 0.25).abs() < 1e-3);

        let u2 = ext.feed_line("out_time_us=30000000").unwrap();
        assert!((u2.fraction - 0.5).abs() < 1e-3);

        let u3 = ext.feed_line("out_time=00:00:45.000000").unwrap();
        assert!((u3.fraction - 0.75).abs() < 1e-3);

        let end = ext.feed_line("progress=end").unwrap();
        assert_eq!(end.fraction, 1.0);
    }

    #[test]
    fn stdout_percent_extractor_parses_common_patterns() {
        let mut ext = StdoutPercentExtractor::new(None, true);
        assert!((ext.feed_line("Rendering [ 42.5%]").unwrap().fraction - 0.425).abs() < 1e-4);
        assert!((ext.feed_line("step 3/4 done").unwrap().fraction - 0.75).abs() < 1e-4);
        // Monotonic guard
        assert!((ext.feed_line("10%").unwrap().fraction - 0.75).abs() < 1e-4);
    }

    #[test]
    fn file_growth_extractor_caps_before_completion() {
        let mut ext = FileGrowthExtractor::new(Some(1_000));
        assert!((ext.observe_bytes(500).fraction - 0.5).abs() < 1e-4);
        assert!((ext.observe_bytes(1_200).fraction - 0.99).abs() < 1e-4);
    }

    #[test]
    fn freeze_decide_resume_restart_vs_continue() {
        // Early in task (10% done), local remaining = 0.9 * 100s * 2.0 = 180s > remote 40s => restart
        let early = evaluate_restart_vs_continue(&RestartDecisionInput {
            progress: 0.10,
            t_compute_local_ms: 100_000.0,
            pressure_factor: 2.0,
            t_remote_total_ms: 35_000.0,
            restart_penalty_ms: 5_000.0,
            commit_used_bytes: 500,
            commit_limit_bytes: 1_000,
        });
        assert!(early.should_restart_remotely);
        assert!(!early.imminent_oom);

        // Late in task (90% done), local remaining = 0.1 * 100s * 2.0 = 20s < remote 40s => continue
        let late = evaluate_restart_vs_continue(&RestartDecisionInput {
            progress: 0.90,
            t_compute_local_ms: 100_000.0,
            pressure_factor: 2.0,
            t_remote_total_ms: 35_000.0,
            restart_penalty_ms: 5_000.0,
            commit_used_bytes: 500,
            commit_limit_bytes: 1_000,
        });
        assert!(!late.should_restart_remotely);

        // Imminent OOM (> 95% commit) overrides progress and forces restart
        let oom = evaluate_restart_vs_continue(&RestartDecisionInput {
            progress: 0.95,
            t_compute_local_ms: 100_000.0,
            pressure_factor: 1.0,
            t_remote_total_ms: 50_000.0,
            restart_penalty_ms: 5_000.0,
            commit_used_bytes: 960,
            commit_limit_bytes: 1_000,
        });
        assert!(oom.should_restart_remotely);
        assert!(oom.imminent_oom);
    }
}
