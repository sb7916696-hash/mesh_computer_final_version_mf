//! Python map/parameter-sweep chunkable adapter.

use std::collections::BTreeMap;

use mesh_types::v2::{CommandSpec, PlannerKind, TaskSpec};
use serde::{Deserialize, Serialize};

use crate::{
    coalesce_sequential_units, min_allowed_chunk_wall_ms, parse_percent_in_line, sort_lpt,
    AdapterError, AdapterProgress, ChunkAdapter, ChunkPlan, ChunkResult, ChunkSpec, MergePlan,
    PlanContext,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PythonWorkItem {
    pub id: String,
    pub payload: String,
    pub estimated_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PythonMapContext {
    pub script_path: String,
    pub items: Vec<PythonWorkItem>,
    pub default_item_ms: u64,
    pub requirements_hash: Option<String>,
}

impl Default for PythonMapContext {
    fn default() -> Self {
        Self {
            script_path: "map_job.py".into(),
            items: Vec::new(),
            default_item_ms: 1_000,
            requirements_hash: None,
        }
    }
}

pub struct PythonMapAdapter;

impl ChunkAdapter for PythonMapAdapter {
    fn kind(&self) -> PlannerKind {
        PlannerKind::PythonMap
    }

    fn plan(&self, task: &TaskSpec, ctx: &PlanContext) -> Result<ChunkPlan, AdapterError> {
        let pctx = &ctx.python_map;
        if pctx.items.is_empty() {
            return Err(AdapterError::InvalidInput(
                "python_map requires at least one work item".into(),
            ));
        }

        let min_chunk_ms = min_allowed_chunk_wall_ms(ctx.per_chunk_overhead_ms);
        let units: Vec<(&PythonWorkItem, u64)> = pctx
            .items
            .iter()
            .map(|it| (it, it.estimated_ms.unwrap_or(pctx.default_item_ms).max(1)))
            .collect();

        let shards = coalesce_sequential_units(units, min_chunk_ms, None);
        let total_shards = shards.len();
        let mut chunks = Vec::with_capacity(total_shards);
        let mut resumed_completed = Vec::new();

        for (idx, (items, est_ms)) in shards.into_iter().enumerate() {
            let chunk_id = format!("{}-py-{idx:04}", task.task_id.0);
            if ctx.completed_chunks.contains(&chunk_id) {
                resumed_completed.push(chunk_id);
                continue;
            }
            let out_file = format!("shard_{idx:04}.json");
            let mut argv = vec![
                "python".into(),
                pctx.script_path.clone(),
                "--shard-index".into(),
                idx.to_string(),
                "--shard-count".into(),
                total_shards.to_string(),
                "--output".into(),
                out_file.clone(),
            ];
            for item in &items {
                argv.push("--item".into());
                argv.push(item.payload.clone());
            }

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
                inputs: vec![pctx.script_path.clone()],
                expected_outputs: vec![out_file],
                action_cache_key: None,
                range_label: format!("items:{}..{}", items[0].id, items[items.len() - 1].id),
            });
        }

        sort_lpt(&mut chunks);

        let mut metadata = BTreeMap::new();
        if let Some(req) = &pctx.requirements_hash {
            metadata.insert("requirements_hash".into(), req.clone());
        }

        Ok(ChunkPlan {
            task_id: task.task_id.clone(),
            planner: PlannerKind::PythonMap,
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
                "cannot gather empty python_map results".into(),
            ));
        }
        let mut sorted: Vec<&ChunkResult> = results.iter().collect();
        sorted.sort_by_key(|r| r.index);

        let mut inputs = Vec::new();
        for r in sorted {
            if r.exit_code != 0 {
                return Err(AdapterError::MergeError(format!(
                    "python shard '{}' failed with exit code {}",
                    r.chunk_id, r.exit_code
                )));
            }
            inputs.extend(r.outputs.iter().cloned());
        }

        let out = "gathered_results.json".to_string();
        let mut argv = vec![
            "python".into(),
            "-m".into(),
            "mesh_python_gather".into(),
            "--output".into(),
            out.clone(),
            "--inputs".into(),
        ];
        argv.extend(inputs.iter().cloned());

        Ok(MergePlan {
            command: CommandSpec {
                argv,
                env: task.command.env.clone(),
                cwd: task.command.cwd.clone(),
                path_map: task.command.path_map.clone(),
            },
            input_files: inputs,
            output_files: vec![out],
            verification_checks: vec!["verify_all_shard_outputs_present".into()],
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
    fn python_map_coalesces_sweep_items_to_satisfy_minimum_and_sorts_lpt() {
        let adapter = PythonMapAdapter;
        let task = TaskSpec {
            task_id: TaskId("py-1".into()),
            ..Default::default()
        };
        let items = (0..10)
            .map(|i| PythonWorkItem {
                id: format!("p{i}"),
                payload: format!("param={i}"),
                estimated_ms: Some(if i >= 7 { 6_000 } else { 3_000 }),
            })
            .collect();
        let ctx = PlanContext {
            per_chunk_overhead_ms: 200,
            python_map: PythonMapContext {
                script_path: "sweep.py".into(),
                items,
                default_item_ms: 3_000,
                requirements_hash: Some("req-abc".into()),
            },
            ..Default::default()
        };
        let plan = adapter.plan(&task, &ctx).unwrap();
        assert!(!plan.chunks.is_empty());
        for c in &plan.chunks {
            assert!(c.estimated_wall_ms >= 10_000);
        }
        for w in plan.chunks.windows(2) {
            assert!(w[0].estimated_wall_ms >= w[1].estimated_wall_ms);
        }
    }
}
