//! Duration-balanced test-sharding adapter (`pytest`, `cargo test`).
//!
//! Uses LPT bin-packing across historical test durations while ensuring each
//! shard meets `max(10s, 30 * per_chunk_overhead_ms)`.

use std::collections::BTreeMap;

use mesh_types::v2::{CommandSpec, PlannerKind, TaskSpec};
use serde::{Deserialize, Serialize};

use crate::{
    min_allowed_chunk_wall_ms, parse_percent_in_line, sort_lpt, AdapterError, AdapterProgress,
    ChunkAdapter, ChunkPlan, ChunkResult, ChunkSpec, MergePlan, PlanContext,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TestRunnerKind {
    #[default]
    Pytest,
    CargoTest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestUnitSpec {
    pub test_id: String,
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestShardContext {
    pub runner: TestRunnerKind,
    pub tests: Vec<TestUnitSpec>,
    pub desired_shards: usize,
    pub default_test_ms: u64,
}

impl Default for TestShardContext {
    fn default() -> Self {
        Self {
            runner: TestRunnerKind::Pytest,
            tests: Vec::new(),
            desired_shards: 4,
            default_test_ms: 2_000,
        }
    }
}

pub struct TestShardAdapter;

impl ChunkAdapter for TestShardAdapter {
    fn kind(&self) -> PlannerKind {
        PlannerKind::TestShard
    }

    fn plan(&self, task: &TaskSpec, ctx: &PlanContext) -> Result<ChunkPlan, AdapterError> {
        let tctx = &ctx.test_shard;
        if tctx.tests.is_empty() {
            return Err(AdapterError::InvalidInput(
                "test_shard requires at least one test entry".into(),
            ));
        }

        let min_chunk_ms = min_allowed_chunk_wall_ms(ctx.per_chunk_overhead_ms);
        let mut items: Vec<(&TestUnitSpec, u64)> = tctx
            .tests
            .iter()
            .map(|t| (t, t.duration_ms.unwrap_or(tctx.default_test_ms).max(1)))
            .collect();
        // Sort longest tests first for balanced LPT bin-packing.
        items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.test_id.cmp(&b.0.test_id)));

        let total_ms: u64 = items.iter().map(|(_, d)| *d).sum();
        let max_shards_by_rule = ((total_ms / min_chunk_ms).max(1)) as usize;
        let num_shards = tctx.desired_shards.max(1).min(max_shards_by_rule).min(items.len());

        let mut bins: Vec<(Vec<String>, u64)> = vec![(Vec::new(), 0); num_shards];
        for (test, dur) in items {
            if let Some(min_bin) = bins.iter_mut().min_by_key(|b| b.1) {
                min_bin.0.push(test.test_id.clone());
                min_bin.1 = min_bin.1.saturating_add(dur);
            }
        }
        bins.retain(|b| !b.0.is_empty());

        // Repair pass: merge any under-sized shard into the smallest valid shard.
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
        for (idx, (test_ids, est_ms)) in bins.into_iter().enumerate() {
            let chunk_id = format!("{}-shard-{idx:04}", task.task_id.0);
            if ctx.completed_chunks.contains(&chunk_id) {
                resumed_completed.push(chunk_id);
                continue;
            }
            let report = format!("report_shard_{idx:04}.xml");
            let argv = match tctx.runner {
                TestRunnerKind::Pytest => {
                    let mut v = vec!["pytest".into(), format!("--junitxml={report}")];
                    v.extend(test_ids.iter().cloned());
                    v
                }
                TestRunnerKind::CargoTest => {
                    let mut v = vec!["cargo".into(), "test".into(), "--".into()];
                    v.extend(test_ids.iter().cloned());
                    v
                }
            };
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
                inputs: vec![],
                expected_outputs: vec![report],
                action_cache_key: None,
                range_label: format!("shard:{idx} ({} tests)", test_ids.len()),
            });
        }

        sort_lpt(&mut chunks);

        let mut metadata = BTreeMap::new();
        metadata.insert(
            "runner".into(),
            match tctx.runner {
                TestRunnerKind::Pytest => "pytest",
                TestRunnerKind::CargoTest => "cargo_test",
            }
            .into(),
        );

        Ok(ChunkPlan {
            task_id: task.task_id.clone(),
            planner: PlannerKind::TestShard,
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
                "cannot merge empty test_shard results".into(),
            ));
        }
        let mut sorted: Vec<&ChunkResult> = results.iter().collect();
        sorted.sort_by_key(|r| r.index);

        let mut inputs = Vec::new();
        for r in sorted {
            inputs.extend(r.outputs.iter().cloned());
        }
        let out = "merged_test_report.xml".to_string();
        let mut argv = vec![
            "python".into(),
            "-m".into(),
            "mesh_merge_test_reports".into(),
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
            verification_checks: vec!["verify_all_shard_reports_present".into()],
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
    fn test_shard_balances_durations_and_enforces_min_chunk() {
        let adapter = TestShardAdapter;
        let task = TaskSpec {
            task_id: TaskId("tests-1".into()),
            ..Default::default()
        };
        let tests = vec![
            TestUnitSpec {
                test_id: "test_heavy_a".into(),
                duration_ms: Some(15_000),
            },
            TestUnitSpec {
                test_id: "test_heavy_b".into(),
                duration_ms: Some(14_000),
            },
            TestUnitSpec {
                test_id: "test_med_c".into(),
                duration_ms: Some(6_000),
            },
            TestUnitSpec {
                test_id: "test_med_d".into(),
                duration_ms: Some(5_000),
            },
        ];
        let ctx = PlanContext {
            per_chunk_overhead_ms: 200,
            test_shard: TestShardContext {
                runner: TestRunnerKind::CargoTest,
                tests,
                desired_shards: 4,
                default_test_ms: 2_000,
            },
            ..Default::default()
        };
        let plan = adapter.plan(&task, &ctx).unwrap();
        assert_eq!(plan.chunks.len(), 3);
        for c in &plan.chunks {
            assert!(c.estimated_wall_ms >= 10_000);
        }
        assert!(plan.chunks[0].estimated_wall_ms >= plan.chunks[1].estimated_wall_ms);
        assert!(plan.chunks[1].estimated_wall_ms >= plan.chunks[2].estimated_wall_ms);
    }
}
