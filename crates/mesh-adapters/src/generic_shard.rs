//! Generic shard adapter: even input splitting by byte size + user-supplied merge command.

use std::collections::BTreeMap;

use mesh_types::v2::{CommandSpec, PlannerKind, TaskSpec};
use serde::{Deserialize, Serialize};

use crate::{
    min_allowed_chunk_wall_ms, parse_percent_in_line, sort_lpt, AdapterError, AdapterProgress,
    ChunkAdapter, ChunkPlan, ChunkResult, ChunkSpec, MergePlan, PlanContext,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GenericInputFile {
    pub path: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GenericShardContext {
    pub inputs: Vec<GenericInputFile>,
    pub desired_shards: usize,
    pub estimated_ms_per_mb: f64,
    pub merge_command: Option<CommandSpec>,
}

impl Default for GenericShardContext {
    fn default() -> Self {
        Self {
            inputs: Vec::new(),
            desired_shards: 4,
            estimated_ms_per_mb: 1_000.0,
            merge_command: None,
        }
    }
}

pub struct GenericShardAdapter;

impl ChunkAdapter for GenericShardAdapter {
    fn kind(&self) -> PlannerKind {
        PlannerKind::GenericShard
    }

    fn plan(&self, task: &TaskSpec, ctx: &PlanContext) -> Result<ChunkPlan, AdapterError> {
        let gctx = &ctx.generic_shard;
        if gctx.inputs.is_empty() {
            return Err(AdapterError::InvalidInput(
                "generic_shard requires at least one input file".into(),
            ));
        }

        let min_chunk_ms = min_allowed_chunk_wall_ms(ctx.per_chunk_overhead_ms);
        let rate = if gctx.estimated_ms_per_mb.is_finite() && gctx.estimated_ms_per_mb > 0.0 {
            gctx.estimated_ms_per_mb
        } else {
            1_000.0
        };

        let mut items: Vec<(&GenericInputFile, u64)> = gctx
            .inputs
            .iter()
            .map(|f| {
                let mb = f.size_bytes as f64 / (1024.0 * 1024.0);
                let ms = (mb * rate).round().max(1.0) as u64;
                (f, ms)
            })
            .collect();
        items.sort_by_key(|a| std::cmp::Reverse(a.0.size_bytes));

        let total_ms: u64 = items.iter().map(|(_, m)| *m).sum();
        let max_shards = ((total_ms / min_chunk_ms).max(1)) as usize;
        let num_shards = gctx.desired_shards.max(1).min(max_shards).min(items.len());

        let mut bins: Vec<(Vec<String>, u64)> = vec![(Vec::new(), 0); num_shards];
        for (file, est_ms) in items {
            if let Some(target) = bins.iter_mut().min_by_key(|b| b.1) {
                target.0.push(file.path.clone());
                target.1 = target.1.saturating_add(est_ms);
            }
        }
        bins.retain(|b| !b.0.is_empty());

        while bins.len() > 1 {
            if let Some(small_idx) = bins.iter().position(|b| b.1 < min_chunk_ms) {
                let small = bins.remove(small_idx);
                if let Some(target) = bins.iter_mut().min_by_key(|b| b.1) {
                    target.0.extend(small.0);
                    target.1 = target.1.saturating_add(small.1);
                }
            } else {
                break;
            }
        }

        let mut chunks = Vec::with_capacity(bins.len());
        let mut resumed_completed = Vec::new();
        for (idx, (files, est_ms)) in bins.into_iter().enumerate() {
            let chunk_id = format!("{}-gen-{idx:04}", task.task_id.0);
            if ctx.completed_chunks.contains(&chunk_id) {
                resumed_completed.push(chunk_id);
                continue;
            }
            let out = format!("shard_out_{idx:04}.dat");
            let mut argv = task.command.argv.clone();
            argv.push("--shard-out".into());
            argv.push(out.clone());
            argv.extend(files.iter().cloned());

            chunks.push(ChunkSpec {
                chunk_id,
                index: idx,
                command: CommandSpec {
                    argv,
                    env: task.command.env.clone(),
                    cwd: task.command.cwd.clone(),
                    path_map: task.command.path_map.clone(),
                },
                estimated_wall_ms: est_ms,
                inputs: files.clone(),
                expected_outputs: vec![out],
                action_cache_key: None,
                range_label: format!("files:{}", files.len()),
            });
        }

        sort_lpt(&mut chunks);

        Ok(ChunkPlan {
            task_id: task.task_id.clone(),
            planner: PlannerKind::GenericShard,
            chunks,
            side_pass: None,
            resumed_completed,
            cache_hits: Vec::new(),
            per_chunk_overhead_ms: ctx.per_chunk_overhead_ms,
            min_chunk_wall_ms: min_chunk_ms,
            metadata: BTreeMap::new(),
        })
    }

    fn run_chunk_cmd(&self, chunk: &ChunkSpec) -> CommandSpec {
        chunk.command.clone()
    }

    fn merge_cmd(&self, task: &TaskSpec, results: &[ChunkResult]) -> Result<MergePlan, AdapterError> {
        if results.is_empty() {
            return Err(AdapterError::MergeError(
                "cannot merge empty generic_shard results".into(),
            ));
        }
        let mut sorted: Vec<&ChunkResult> = results.iter().collect();
        sorted.sort_by_key(|r| r.index);
        let mut inputs = Vec::new();
        for r in sorted {
            if r.exit_code != 0 {
                return Err(AdapterError::MergeError(format!(
                    "generic shard '{}' failed with exit code {}",
                    r.chunk_id, r.exit_code
                )));
            }
            inputs.extend(r.outputs.iter().cloned());
        }

        let mut argv = if task.command.argv.is_empty() {
            vec!["mesh-merge".into()]
        } else {
            vec![task.command.argv[0].clone(), "--merge".into()]
        };
        argv.extend(inputs.iter().cloned());

        Ok(MergePlan {
            command: CommandSpec {
                argv,
                env: task.command.env.clone(),
                cwd: task.command.cwd.clone(),
                path_map: task.command.path_map.clone(),
            },
            input_files: inputs,
            output_files: vec!["merged_output.dat".into()],
            verification_checks: vec!["verify_all_shards_completed".into()],
            notes: None,
        })
    }

    fn extract_progress(&self, line: &str, _chunk: Option<&ChunkSpec>) -> Option<AdapterProgress> {
        parse_percent_in_line(line).map(|fraction| AdapterProgress {
            fraction,
            completed_units: None,
            total_units: None,
            message: line.trim().to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mesh_types::TaskId;

    #[test]
    fn generic_shard_splits_by_size_and_respects_minimum() {
        let adapter = GenericShardAdapter;
        let task = TaskSpec {
            task_id: TaskId("gen-1".into()),
            command: CommandSpec {
                argv: vec!["processor.exe".into()],
                ..Default::default()
            },
            ..Default::default()
        };
        let mib = 1024 * 1024;
        let ctx = PlanContext {
            per_chunk_overhead_ms: 200,
            generic_shard: GenericShardContext {
                inputs: vec![
                    GenericInputFile {
                        path: "a.bin".into(),
                        size_bytes: 20 * mib,
                    },
                    GenericInputFile {
                        path: "b.bin".into(),
                        size_bytes: 15 * mib,
                    },
                    GenericInputFile {
                        path: "c.bin".into(),
                        size_bytes: 12 * mib,
                    },
                ],
                desired_shards: 3,
                estimated_ms_per_mb: 1_000.0,
                merge_command: None,
            },
            ..Default::default()
        };
        let plan = adapter.plan(&task, &ctx).unwrap();
        assert_eq!(plan.chunks.len(), 3);
        for c in &plan.chunks {
            assert!(c.estimated_wall_ms >= 10_000);
        }
        assert!(plan.chunks[0].estimated_wall_ms >= plan.chunks[1].estimated_wall_ms);
    }
}
