//! Blender chunkable adapter:
//! - Frame-range splitter (`-s start -e end -a`) OR single-frame tile splitter
//! - Coalesces frames/tiles to satisfy `max(10s, 30 * per_chunk_overhead_ms)`
//! - Longest-chunk-first (LPT) ordering + stitch/sequence merge command

use std::collections::BTreeMap;

use mesh_types::v2::{CommandSpec, PlannerKind, TaskSpec};
use serde::{Deserialize, Serialize};

use crate::{
    coalesce_sequential_units, min_allowed_chunk_wall_ms, parse_percent_in_line, sort_lpt,
    AdapterError, AdapterProgress, ChunkAdapter, ChunkPlan, ChunkResult, ChunkSpec, MergePlan,
    PlanContext,
};

/// Blender-specific planning parameters.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlenderContext {
    pub blend_file: String,
    pub output_pattern: String,
    pub start_frame: u32,
    pub end_frame: u32,
    pub est_ms_per_frame: u64,
    /// Optional per-frame estimated render time overrides (for LPT ordering).
    pub frame_weights_ms: BTreeMap<u32, u64>,
    /// Optional `(cols, rows)` tile grid when rendering a single heavy frame.
    pub tile_grid: Option<(u32, u32)>,
    pub blender_version: Option<String>,
}

impl Default for BlenderContext {
    fn default() -> Self {
        Self {
            blend_file: "scene.blend".to_string(),
            output_pattern: "frame_####.png".to_string(),
            start_frame: 1,
            end_frame: 1,
            est_ms_per_frame: 10_000,
            frame_weights_ms: BTreeMap::new(),
            tile_grid: None,
            blender_version: None,
        }
    }
}

pub struct BlenderAdapter;

impl ChunkAdapter for BlenderAdapter {
    fn kind(&self) -> PlannerKind {
        PlannerKind::Blender
    }

    fn plan(&self, task: &TaskSpec, ctx: &PlanContext) -> Result<ChunkPlan, AdapterError> {
        let bl = &ctx.blender;
        if bl.end_frame < bl.start_frame {
            return Err(AdapterError::InvalidInput(
                "blender end_frame must be >= start_frame".into(),
            ));
        }

        let min_chunk_ms = min_allowed_chunk_wall_ms(ctx.per_chunk_overhead_ms);
        let mut chunks = Vec::new();
        let mut resumed_completed = Vec::new();

        if bl.start_frame == bl.end_frame {
            if let Some((cols, rows)) = bl.tile_grid.filter(|&(c, r)| c > 0 && r > 0) {
                let total_tiles = cols * rows;
                let frame_ms = bl
                    .frame_weights_ms
                    .get(&bl.start_frame)
                    .copied()
                    .unwrap_or(bl.est_ms_per_frame.max(min_chunk_ms));
                let per_tile_ms = (frame_ms / u64::from(total_tiles)).max(1);
                let mut tile_units = Vec::with_capacity(total_tiles as usize);
                for r in 0..rows {
                    for c in 0..cols {
                        tile_units.push(((c, r), per_tile_ms));
                    }
                }
                let groups = coalesce_sequential_units(tile_units, min_chunk_ms, None);
                for (idx, (tiles, est_ms)) in groups.into_iter().enumerate() {
                    let chunk_id = format!("{}-tile-{idx:04}", task.task_id.0);
                    if ctx.completed_chunks.contains(&chunk_id) {
                        resumed_completed.push(chunk_id);
                        continue;
                    }
                    let (first_c, first_r) = tiles[0];
                    let (last_c, last_r) = tiles[tiles.len() - 1];
                    let xmin = first_c as f64 / f64::from(cols);
                    let xmax = (last_c + 1) as f64 / f64::from(cols);
                    let ymin = first_r as f64 / f64::from(rows);
                    let ymax = (last_r + 1) as f64 / f64::from(rows);
                    let out_tile = format!("tile_{idx:04}.png");
                    let py_expr = format!(
                        "import bpy; s=bpy.context.scene; s.render.use_border=True; s.render.use_crop_to_border=True; s.render.border_min_x={xmin:.6}; s.render.border_max_x={xmax:.6}; s.render.border_min_y={ymin:.6}; s.render.border_max_y={ymax:.6}"
                    );
                    let command = CommandSpec {
                        argv: vec![
                            "blender".into(),
                            "-b".into(),
                            bl.blend_file.clone(),
                            "--python-expr".into(),
                            py_expr,
                            "-o".into(),
                            out_tile.clone(),
                            "-f".into(),
                            bl.start_frame.to_string(),
                        ],
                        env: task.command.env.clone(),
                        cwd: task.command.cwd.clone(),
                        path_map: task.command.path_map.clone(),
                    };
                    chunks.push(ChunkSpec {
                        chunk_id,
                        index: idx,
                        command,
                        estimated_wall_ms: est_ms,
                        inputs: vec![bl.blend_file.clone()],
                        expected_outputs: vec![out_tile],
                        action_cache_key: None,
                        range_label: format!("frame {} tiles {}-{}", bl.start_frame, 0, tiles.len()),
                    });
                }
            }
        }

        if chunks.is_empty() && resumed_completed.is_empty() {
            let mut frame_units = Vec::new();
            for f in bl.start_frame..=bl.end_frame {
                let w = bl
                    .frame_weights_ms
                    .get(&f)
                    .copied()
                    .unwrap_or(bl.est_ms_per_frame.max(1));
                frame_units.push((f, w));
            }
            let groups = coalesce_sequential_units(frame_units, min_chunk_ms, None);
            for (idx, (frames, est_ms)) in groups.into_iter().enumerate() {
                let chunk_id = format!("{}-frames-{idx:04}", task.task_id.0);
                if ctx.completed_chunks.contains(&chunk_id) {
                    resumed_completed.push(chunk_id);
                    continue;
                }
                let s = frames[0];
                let e = frames[frames.len() - 1];
                let outputs: Vec<String> =
                    frames.iter().map(|f| format!("frame_{f:04}.png")).collect();
                let command = CommandSpec {
                    argv: vec![
                        "blender".into(),
                        "-b".into(),
                        bl.blend_file.clone(),
                        "-o".into(),
                        bl.output_pattern.clone(),
                        "-s".into(),
                        s.to_string(),
                        "-e".into(),
                        e.to_string(),
                        "-a".into(),
                    ],
                    env: task.command.env.clone(),
                    cwd: task.command.cwd.clone(),
                    path_map: task.command.path_map.clone(),
                };
                chunks.push(ChunkSpec {
                    chunk_id,
                    index: idx,
                    command,
                    estimated_wall_ms: est_ms,
                    inputs: vec![bl.blend_file.clone()],
                    expected_outputs: outputs,
                    action_cache_key: None,
                    range_label: format!("frames:{s}-{e}"),
                });
            }
        }

        sort_lpt(&mut chunks);

        let mut metadata = BTreeMap::new();
        if let Some(ver) = &bl.blender_version {
            metadata.insert("blender_version".into(), ver.clone());
        }
        metadata.insert("blend_file".into(), bl.blend_file.clone());

        Ok(ChunkPlan {
            task_id: task.task_id.clone(),
            planner: PlannerKind::Blender,
            chunks,
            side_pass: None,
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
                "cannot stitch empty blender chunk results".into(),
            ));
        }
        let mut sorted: Vec<&ChunkResult> = results.iter().collect();
        sorted.sort_by_key(|r| r.index);
        let mut input_files = Vec::new();
        for r in sorted {
            if r.exit_code != 0 {
                return Err(AdapterError::MergeError(format!(
                    "blender chunk '{}' failed with exit code {}",
                    r.chunk_id, r.exit_code
                )));
            }
            input_files.extend(r.outputs.iter().cloned());
        }

        let is_tiles = input_files.iter().any(|f| f.starts_with("tile_"));
        let (argv, output_files) = if is_tiles {
            let out = "stitched_frame.png".to_string();
            let mut cmd = vec![
                "python".into(),
                "-m".into(),
                "mesh_blender_stitch".into(),
                "--output".into(),
                out.clone(),
                "--inputs".into(),
            ];
            cmd.extend(input_files.iter().cloned());
            (cmd, vec![out])
        } else {
            let out = "render_output.mp4".to_string();
            (
                vec![
                    "ffmpeg".into(),
                    "-y".into(),
                    "-i".into(),
                    "frame_%04d.png".into(),
                    "-c:v".into(),
                    "libx264".into(),
                    out.clone(),
                ],
                vec![out],
            )
        };

        Ok(MergePlan {
            command: CommandSpec {
                argv,
                env: task.command.env.clone(),
                cwd: task.command.cwd.clone(),
                path_map: task.command.path_map.clone(),
            },
            input_files,
            output_files,
            verification_checks: vec!["verify_all_frames_or_tiles_present".into()],
            notes: Some("Requires matching Blender version across participating workers.".into()),
        })
    }

    fn extract_progress(&self, line: &str, _chunk: Option<&ChunkSpec>) -> Option<AdapterProgress> {
        if let Some(frac) = parse_percent_in_line(line) {
            return Some(AdapterProgress {
                fraction: frac,
                completed_units: None,
                total_units: None,
                message: line.trim().to_string(),
            });
        }
        if let Some(pos) = line.find("Sample ") {
            let rest = &line[pos + "Sample ".len()..];
            let token = rest.split_whitespace().next()?;
            let (cur, tot) = token.split_once('/')?;
            let c: u64 = cur.parse().ok()?;
            let t: u64 = tot.parse().ok()?;
            if t > 0 {
                return Some(AdapterProgress {
                    fraction: (c as f64 / t as f64).clamp(0.0, 1.0) as f32,
                    completed_units: Some(c),
                    total_units: Some(t),
                    message: line.trim().to_string(),
                });
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mesh_types::TaskId;

    #[test]
    fn blender_frame_range_coalesces_and_orders_lpt() {
        let adapter = BlenderAdapter;
        let task = TaskSpec {
            task_id: TaskId("blend-1".into()),
            ..Default::default()
        };
        let mut weights = BTreeMap::new();
        weights.insert(5, 25_000);
        weights.insert(6, 25_000);

        let ctx = PlanContext {
            per_chunk_overhead_ms: 200, // min = 10_000 ms
            blender: BlenderContext {
                blend_file: "hero.blend".into(),
                output_pattern: "frame_####.png".into(),
                start_frame: 1,
                end_frame: 6,
                est_ms_per_frame: 5_000,
                frame_weights_ms: weights,
                tile_grid: None,
                blender_version: Some("4.2.0".into()),
            },
            ..Default::default()
        };

        let plan = adapter.plan(&task, &ctx).unwrap();
        assert_eq!(plan.chunks.len(), 4);
        for c in &plan.chunks {
            assert!(c.estimated_wall_ms >= 10_000);
        }
        // Heavy frames (5 and 6 at 25s each) come first in LPT order, ahead of coalesced 1-2 and 3-4.
        assert_eq!(plan.chunks[0].range_label, "frames:5-5");
        assert_eq!(plan.chunks[1].range_label, "frames:6-6");
        assert!(plan.chunks[0].estimated_wall_ms >= plan.chunks[2].estimated_wall_ms);
    }

    #[test]
    fn blender_tile_splitter_for_single_heavy_frame() {
        let adapter = BlenderAdapter;
        let task = TaskSpec {
            task_id: TaskId("blend-tile".into()),
            ..Default::default()
        };
        let mut weights = BTreeMap::new();
        weights.insert(1, 120_000);
        let ctx = PlanContext {
            per_chunk_overhead_ms: 200,
            blender: BlenderContext {
                blend_file: "still.blend".into(),
                output_pattern: "still.png".into(),
                start_frame: 1,
                end_frame: 1,
                est_ms_per_frame: 120_000,
                frame_weights_ms: weights,
                tile_grid: Some((2, 2)),
                blender_version: None,
            },
            ..Default::default()
        };
        let plan = adapter.plan(&task, &ctx).unwrap();
        assert_eq!(plan.chunks.len(), 4);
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
        assert!(merge.command.argv.contains(&"mesh_blender_stitch".to_string()));
    }
}
