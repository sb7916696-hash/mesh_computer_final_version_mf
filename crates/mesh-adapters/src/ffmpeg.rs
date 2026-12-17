//! FFmpeg chunkable adapter:
//! - Keyframe/scene aligned segments targeting 30–120 s (minimum `max(10s, 30 * overhead)`)
//! - Single audio pass handled once (`-vn -c:a copy` or audio flags)
//! - Concat demuxer merge with frame-count & timestamp verification notes
//! - Resume from completed chunks + LPT ordering

use std::collections::BTreeMap;

use mesh_types::v2::{CommandSpec, PlannerKind, TaskSpec};
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::{
    min_allowed_chunk_wall_ms, sort_lpt, AdapterError, AdapterProgress, ChunkAdapter, ChunkPlan,
    ChunkResult, ChunkSpec, MergePlan, PlanContext,
};

pub const FFMPEG_TARGET_MIN_SEC: f64 = 30.0;
pub const FFMPEG_TARGET_MAX_SEC: f64 = 120.0;

/// FFmpeg-specific planning parameters.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FfmpegContext {
    pub input_path: String,
    pub output_path: String,
    pub total_duration_sec: f64,
    /// Optional keyframe or scene-cut timestamps in seconds.
    pub keyframes_sec: Vec<f64>,
    /// Desired segment length in seconds (clamped to 30..=120s).
    pub target_segment_sec: f64,
    /// Estimated transcode rate relative to real-time (`1.0` = 1x, `0.5` = 2x slower than realtime).
    pub encode_speed_x: f64,
    pub has_audio: bool,
    pub video_codec_args: Vec<String>,
    pub audio_codec_args: Vec<String>,
}

impl Default for FfmpegContext {
    fn default() -> Self {
        Self {
            input_path: "input.mp4".to_string(),
            output_path: "output.mp4".to_string(),
            total_duration_sec: 0.0,
            keyframes_sec: Vec::new(),
            target_segment_sec: 60.0,
            encode_speed_x: 1.0,
            has_audio: true,
            video_codec_args: vec!["-c:v".into(), "libx264".into()],
            audio_codec_args: vec!["-c:a".into(), "aac".into()],
        }
    }
}

pub struct FfmpegAdapter;

impl FfmpegAdapter {
    fn compute_boundaries(ctx: &FfmpegContext, min_seg_sec: f64) -> Vec<(f64, f64)> {
        let total = ctx.total_duration_sec;
        if total <= 0.0 {
            return Vec::new();
        }
        let min_sec = min_seg_sec.max(10.0);
        let target_sec = ctx
            .target_segment_sec
            .clamp(FFMPEG_TARGET_MIN_SEC, FFMPEG_TARGET_MAX_SEC)
            .max(min_sec);
        let max_sec = FFMPEG_TARGET_MAX_SEC.max(min_sec);

        if total < min_sec * 1.5 {
            return vec![(0.0, total)];
        }

        let mut boundaries = Vec::new();
        let mut cursor = 0.0;

        if !ctx.keyframes_sec.is_empty() {
            let mut kfs: Vec<f64> = ctx
                .keyframes_sec
                .iter()
                .copied()
                .filter(|&k| k > 0.0 && k < total)
                .collect();
            kfs.sort_by(|a, b| a.total_cmp(b));
            kfs.dedup();

            while cursor < total {
                let remaining = total - cursor;
                if remaining <= max_sec && remaining >= min_sec {
                    boundaries.push((cursor, total));
                    break;
                }
                if remaining < min_sec {
                    if let Some(last) = boundaries.last_mut() {
                        last.1 = total;
                    } else {
                        boundaries.push((0.0, total));
                    }
                    break;
                }
                let ideal = cursor + target_sec;
                // Pick the keyframe closest to `ideal` that keeps segment >= min_sec and leaves
                // remaining >= min_sec (or reaches end).
                let chosen = kfs
                    .iter()
                    .copied()
                    .filter(|&k| k - cursor >= min_sec && k - cursor <= max_sec)
                    .min_by(|a, b| (a - ideal).abs().total_cmp(&(b - ideal).abs()))
                    .unwrap_or_else(|| (cursor + target_sec).min(total));

                if chosen <= cursor {
                    boundaries.push((cursor, total));
                    break;
                }
                boundaries.push((cursor, chosen));
                cursor = chosen;
            }
        } else {
            while cursor < total {
                let remaining = total - cursor;
                if remaining <= max_sec {
                    if remaining < min_sec && !boundaries.is_empty() {
                        if let Some(last) = boundaries.last_mut() {
                            last.1 = total;
                        }
                    } else {
                        boundaries.push((cursor, total));
                    }
                    break;
                }
                let next = (cursor + target_sec).min(total);
                boundaries.push((cursor, next));
                cursor = next;
            }
        }
        boundaries
    }
}

impl ChunkAdapter for FfmpegAdapter {
    fn kind(&self) -> PlannerKind {
        PlannerKind::Ffmpeg
    }

    fn plan(&self, task: &TaskSpec, ctx: &PlanContext) -> Result<ChunkPlan, AdapterError> {
        let ff = &ctx.ffmpeg;
        if ff.total_duration_sec <= 0.0 {
            return Err(AdapterError::InvalidInput(
                "ffmpeg total_duration_sec must be positive".into(),
            ));
        }

        let min_chunk_ms = min_allowed_chunk_wall_ms(ctx.per_chunk_overhead_ms);
        let speed = if ff.encode_speed_x.is_finite() && ff.encode_speed_x > 0.0 {
            ff.encode_speed_x
        } else {
            1.0
        };
        // Required segment media duration so compute wall time >= min_chunk_ms.
        let min_media_sec_for_wall = ((min_chunk_ms as f64 / 1000.0) * speed).max(10.0);
        let segments = Self::compute_boundaries(ff, min_media_sec_for_wall);
        if segments.is_empty() {
            return Err(AdapterError::EmptyPlan(
                "no ffmpeg segments generated".into(),
            ));
        }

        let mut chunks = Vec::with_capacity(segments.len());
        let mut resumed_completed = Vec::new();

        for (idx, (start_s, end_s)) in segments.iter().copied().enumerate() {
            let chunk_id = format!("{}-seg-{idx:04}", task.task_id.0);
            if ctx.completed_chunks.contains(&chunk_id) {
                resumed_completed.push(chunk_id);
                continue;
            }

            let dur_s = (end_s - start_s).max(0.001);
            let est_wall_ms = ((dur_s / speed) * 1000.0).round().max(1.0) as u64;
            let seg_out = format!("chunk_{idx:04}.mkv");

            let mut argv = vec![
                "ffmpeg".to_string(),
                "-y".to_string(),
                "-ss".to_string(),
                format!("{start_s:.3}"),
                "-to".to_string(),
                format!("{end_s:.3}"),
                "-i".to_string(),
                ff.input_path.clone(),
                "-an".to_string(), // Audio handled once in `side_pass`
            ];
            argv.extend(ff.video_codec_args.iter().cloned());
            argv.extend(["-progress".into(), "pipe:1".into(), seg_out.clone()]);

            let command = CommandSpec {
                argv,
                env: task.command.env.clone(),
                cwd: task.command.cwd.clone(),
                path_map: task.command.path_map.clone(),
            };

            chunks.push(ChunkSpec {
                chunk_id,
                index: idx,
                command,
                estimated_wall_ms: est_wall_ms,
                inputs: vec![ff.input_path.clone()],
                expected_outputs: vec![seg_out],
                action_cache_key: None,
                range_label: format!("{start_s:.3}-{end_s:.3}s"),
            });
        }

        // LPT: longest chunks scheduled first
        sort_lpt(&mut chunks);

        let side_pass = if ff.has_audio {
            let mut argv = vec![
                "ffmpeg".into(),
                "-y".into(),
                "-i".into(),
                ff.input_path.clone(),
                "-vn".into(),
            ];
            argv.extend(ff.audio_codec_args.iter().cloned());
            argv.push("audio_pass.mka".into());
            Some(CommandSpec {
                argv,
                env: task.command.env.clone(),
                cwd: task.command.cwd.clone(),
                path_map: task.command.path_map.clone(),
            })
        } else {
            None
        };

        let mut metadata = BTreeMap::new();
        metadata.insert("output_path".into(), ff.output_path.clone());
        metadata.insert("segment_count".into(), segments.len().to_string());
        metadata.insert("has_audio".into(), ff.has_audio.to_string());

        debug!(
            task_id = %task.task_id.0,
            pending_chunks = chunks.len(),
            resumed = resumed_completed.len(),
            "planned ffmpeg chunks"
        );

        Ok(ChunkPlan {
            task_id: task.task_id.clone(),
            planner: PlannerKind::Ffmpeg,
            chunks,
            side_pass,
            resumed_completed,
            cache_hits: Vec::new(),
            per_chunk_overhead_ms: ctx.per_chunk_overhead_ms,
            min_chunk_wall_ms: min_chunk_ms,
            metadata,
        })
    }

    fn run_chunk_cmd(&self, chunk: &ChunkSpec) -> CommandSpec {
        chunk.command.clone()
    }

    fn merge_cmd(&self, task: &TaskSpec, results: &[ChunkResult]) -> Result<MergePlan, AdapterError> {
        if results.is_empty() {
            return Err(AdapterError::MergeError(
                "cannot merge empty ffmpeg chunk results".into(),
            ));
        }
        let mut sorted: Vec<&ChunkResult> = results.iter().collect();
        sorted.sort_by_key(|r| r.index);

        let mut input_files = Vec::with_capacity(sorted.len());
        for r in &sorted {
            if r.exit_code != 0 {
                return Err(AdapterError::MergeError(format!(
                    "chunk '{}' failed with exit code {}",
                    r.chunk_id, r.exit_code
                )));
            }
            if let Some(first_out) = r.outputs.first() {
                input_files.push(first_out.clone());
            }
        }

        let output_path = task
            .command
            .argv
            .last()
            .filter(|a| !a.starts_with('-'))
            .cloned()
            .unwrap_or_else(|| "output.mp4".to_string());

        let argv = vec![
            "ffmpeg".into(),
            "-y".into(),
            "-f".into(),
            "concat".into(),
            "-safe".into(),
            "0".into(),
            "-i".into(),
            "concat_list.txt".into(),
            "-c".into(),
            "copy".into(),
            output_path.clone(),
        ];

        Ok(MergePlan {
            command: CommandSpec {
                argv,
                env: task.command.env.clone(),
                cwd: task.command.cwd.clone(),
                path_map: task.command.path_map.clone(),
            },
            input_files,
            output_files: vec![output_path],
            verification_checks: vec![
                "verify_frame_count_matches_source".into(),
                "verify_monotonic_pts_timestamps".into(),
            ],
            notes: Some(
                "Chunked GOP encodes are concatenated via concat demuxer; output is not guaranteed bit-identical to single-pass two-pass VBR/lookahead.".into(),
            ),
        })
    }

    fn extract_progress(&self, line: &str, chunk: Option<&ChunkSpec>) -> Option<AdapterProgress> {
        let trimmed = line.trim();
        let (key, val) = trimmed.split_once('=')?;
        if key.trim() == "out_time_us" {
            let us: u64 = val.trim().parse().ok()?;
            let total_us = chunk
                .map(|c| c.estimated_wall_ms.max(1) * 1000)
                .unwrap_or(60_000_000);
            let frac = (us as f64 / total_us as f64).clamp(0.0, 1.0) as f32;
            return Some(AdapterProgress {
                fraction: frac,
                completed_units: Some(us / 1_000),
                total_units: Some(total_us / 1_000),
                message: format!("out_time_us={us}"),
            });
        }
        if key.trim() == "progress" && val.trim() == "end" {
            return Some(AdapterProgress {
                fraction: 1.0,
                completed_units: Some(1),
                total_units: Some(1),
                message: "chunk complete".into(),
            });
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mesh_types::TaskId;

    #[test]
    fn ffmpeg_splits_keyframes_respects_30x_and_10s_lpt_and_resumes() {
        let adapter = FfmpegAdapter;
        let task = TaskSpec {
            task_id: TaskId("vid-1".into()),
            ..Default::default()
        };
        let mut ctx = PlanContext {
            per_chunk_overhead_ms: 500, // 30x = 15s (> 10s min)
            ffmpeg: FfmpegContext {
                input_path: "movie.mp4".into(),
                output_path: "out.mp4".into(),
                total_duration_sec: 200.0,
                keyframes_sec: vec![45.0, 95.0, 140.0, 185.0],
                target_segment_sec: 50.0,
                encode_speed_x: 1.0,
                has_audio: true,
                ..Default::default()
            },
            ..Default::default()
        };

        let plan = adapter.plan(&task, &ctx).unwrap();
        assert_eq!(plan.min_chunk_wall_ms, 15_000);
        assert!(plan.side_pass.is_some());
        assert!(plan.chunks.len() >= 3);

        // Enforce rule & LPT descending order
        for w in plan.chunks.windows(2) {
            assert!(w[0].estimated_wall_ms >= w[1].estimated_wall_ms);
        }
        for c in &plan.chunks {
            assert!(c.estimated_wall_ms >= 15_000);
            assert!(c.command.argv.contains(&"-an".to_string()));
        }

        // Resume with first chunk already completed
        let first_id = plan.chunks[0].chunk_id.clone();
        ctx.completed_chunks.insert(first_id.clone());
        let resumed = adapter.plan(&task, &ctx).unwrap();
        assert_eq!(resumed.resumed_completed, vec![first_id]);
        assert_eq!(resumed.chunks.len(), plan.chunks.len() - 1);

        // Merge command uses concat demuxer
        let results: Vec<ChunkResult> = plan
            .chunks
            .iter()
            .map(|c| ChunkResult {
                chunk_id: c.chunk_id.clone(),
                index: c.index,
                exit_code: 0,
                outputs: c.expected_outputs.clone(),
                wall_ms: c.estimated_wall_ms,
                from_cache: false,
            })
            .collect();
        let merge = adapter.merge_cmd(&task, &results).unwrap();
        assert!(merge.command.argv.contains(&"concat".to_string()));
        assert!(!merge.verification_checks.is_empty());
    }
}
