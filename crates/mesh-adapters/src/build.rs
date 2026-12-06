//! Build chunkable adapter (`cl.exe`, `rustc`, `clang`):
//! - Per-translation-unit / per-crate splitting (coalesced to satisfy `max(10s, 30*overhead)`)
//! - Deterministic BLAKE3 action cache keys per unit/batch
//! - Linker stays local (`merge_cmd` runs local link step)

use std::collections::{BTreeMap, BTreeSet};

use mesh_types::v2::{CommandSpec, DigestHex, PlannerKind, TaskSpec};
use serde::{Deserialize, Serialize};

use crate::{
    coalesce_sequential_units, min_allowed_chunk_wall_ms, parse_percent_in_line, sort_lpt,
    AdapterError, AdapterProgress, ChunkAdapter, ChunkPlan, ChunkResult, ChunkSpec, MergePlan,
    PlanContext,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BuildCompiler {
    #[default]
    Cl,
    Rustc,
    Clang,
}

impl BuildCompiler {
    pub fn binary_name(self) -> &'static str {
        match self {
            Self::Cl => "cl.exe",
            Self::Rustc => "rustc",
            Self::Clang => "clang",
        }
    }
}

/// One compilation unit (translation unit for C/C++ or crate for rustc).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompileUnitSpec {
    pub unit_id: String,
    pub source_path: String,
    pub output_object: String,
    pub source_digest: DigestHex,
    pub flags: Vec<String>,
    pub estimated_ms: u64,
}

/// Build planning context.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BuildContext {
    pub compiler: BuildCompiler,
    pub units: Vec<CompileUnitSpec>,
    pub linker_cmd: Option<CommandSpec>,
    /// Action cache hits known to already exist in CAS (skip compilation).
    pub cached_action_keys: BTreeSet<DigestHex>,
}

pub struct BuildAdapter;

impl BuildAdapter {
    /// Compute a deterministic BLAKE3 action cache key for a compiler invocation batch.
    pub fn compute_action_key(
        compiler: BuildCompiler,
        units: &[&CompileUnitSpec],
        input_root: &str,
    ) -> DigestHex {
        let mut hasher = blake3::Hasher::new();
        hasher.update(compiler.binary_name().as_bytes());
        hasher.update(b"|");
        hasher.update(input_root.as_bytes());
        for u in units {
            hasher.update(b"|");
            hasher.update(u.unit_id.as_bytes());
            hasher.update(b":");
            hasher.update(u.source_digest.as_bytes());
            for f in &u.flags {
                hasher.update(b";");
                hasher.update(f.as_bytes());
            }
        }
        hasher.finalize().to_hex().to_string()
    }
}

impl ChunkAdapter for BuildAdapter {
    fn kind(&self) -> PlannerKind {
        PlannerKind::Build
    }

    fn plan(&self, task: &TaskSpec, ctx: &PlanContext) -> Result<ChunkPlan, AdapterError> {
        let bctx = &ctx.build;
        if bctx.units.is_empty() {
            return Err(AdapterError::InvalidInput(
                "build context requires at least one compilation unit".into(),
            ));
        }

        let min_chunk_ms = min_allowed_chunk_wall_ms(ctx.per_chunk_overhead_ms);
        let items: Vec<(&CompileUnitSpec, u64)> = bctx
            .units
            .iter()
            .map(|u| (u, u.estimated_ms.max(1)))
            .collect();
        let batches = coalesce_sequential_units(items, min_chunk_ms, None);

        let mut chunks = Vec::with_capacity(batches.len());
        let mut cache_hits = Vec::new();
        let mut resumed_completed = Vec::new();

        for (idx, (units, est_ms)) in batches.into_iter().enumerate() {
            let chunk_id = format!("{}-tu-{idx:04}", task.task_id.0);
            if ctx.completed_chunks.contains(&chunk_id) {
                resumed_completed.push(chunk_id);
                continue;
            }
            let action_key = Self::compute_action_key(bctx.compiler, &units, &task.input_root);
            if task.action_cache_opt_in && bctx.cached_action_keys.contains(&action_key) {
                cache_hits.push(chunk_id);
                continue;
            }

            let inputs: Vec<String> = units.iter().map(|u| u.source_path.clone()).collect();
            let outputs: Vec<String> = units.iter().map(|u| u.output_object.clone()).collect();
            let command = build_batch_command(bctx.compiler, &units, task);

            let label = if units.len() == 1 {
                units[0].unit_id.clone()
            } else {
                format!("batch:{}-{}", units[0].unit_id, units[units.len() - 1].unit_id)
            };

            chunks.push(ChunkSpec {
                chunk_id,
                index: idx,
                command,
                estimated_wall_ms: est_ms,
                inputs,
                expected_outputs: outputs,
                action_cache_key: Some(action_key),
                range_label: label,
            });
        }

        sort_lpt(&mut chunks);

        let mut metadata = BTreeMap::new();
        metadata.insert("compiler".into(), bctx.compiler.binary_name().into());
        metadata.insert("linker_locality".into(), "local_only".into());

        Ok(ChunkPlan {
            task_id: task.task_id.clone(),
            planner: PlannerKind::Build,
            chunks,
            side_pass: None,
            resumed_completed,
            cache_hits,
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
                "cannot link empty build chunk results".into(),
            ));
        }
        let mut sorted: Vec<&ChunkResult> = results.iter().collect();
        sorted.sort_by_key(|r| r.index);

        let mut objs = Vec::new();
        for r in sorted {
            if r.exit_code != 0 {
                return Err(AdapterError::MergeError(format!(
                    "compilation unit '{}' failed with exit code {}",
                    r.chunk_id, r.exit_code
                )));
            }
            objs.extend(r.outputs.iter().cloned());
        }

        let mut argv = vec!["link.exe".to_string(), "/OUT:target_bin.exe".to_string()];
        argv.extend(objs.iter().cloned());

        Ok(MergePlan {
            command: CommandSpec {
                argv,
                env: task.command.env.clone(),
                cwd: task.command.cwd.clone(),
                path_map: task.command.path_map.clone(),
            },
            input_files: objs,
            output_files: vec!["target_bin.exe".into()],
            verification_checks: vec!["verify_all_object_files_linked_locally".into()],
            notes: Some("Linker step stays strictly local on the initiator.".into()),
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
        if let Some(start) = line.find('[') {
            if let Some(end) = line[start + 1..].find(']') {
                let inner = &line[start + 1..start + 1 + end];
                if let Some((a, b)) = inner.split_once('/') {
                    if let (Ok(done), Ok(tot)) = (a.trim().parse::<u64>(), b.trim().parse::<u64>()) {
                        if tot > 0 {
                            return Some(AdapterProgress {
                                fraction: (done as f64 / tot as f64).clamp(0.0, 1.0) as f32,
                                completed_units: Some(done),
                                total_units: Some(tot),
                                message: line.trim().to_string(),
                            });
                        }
                    }
                }
            }
        }
        None
    }
}

fn build_batch_command(
    compiler: BuildCompiler,
    units: &[&CompileUnitSpec],
    task: &TaskSpec,
) -> CommandSpec {
    let mut argv = Vec::new();
    match compiler {
        BuildCompiler::Cl => {
            argv.push("cl.exe".into());
            argv.push("/c".into());
            for f in &units[0].flags {
                argv.push(f.clone());
            }
            for u in units {
                argv.push(u.source_path.clone());
            }
        }
        BuildCompiler::Clang => {
            argv.push("clang".into());
            argv.push("-c".into());
            for f in &units[0].flags {
                argv.push(f.clone());
            }
            for u in units {
                argv.push(u.source_path.clone());
            }
        }
        BuildCompiler::Rustc => {
            argv.push("rustc".into());
            for f in &units[0].flags {
                argv.push(f.clone());
            }
            if units.len() == 1 {
                argv.push(units[0].source_path.clone());
                argv.push("-o".into());
                argv.push(units[0].output_object.clone());
            } else {
                for u in units {
                    argv.push(u.source_path.clone());
                }
            }
        }
    }

    CommandSpec {
        argv,
        env: task.command.env.clone(),
        cwd: task.command.cwd.clone(),
        path_map: task.command.path_map.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mesh_types::TaskId;

    #[test]
    fn build_adapter_splits_computes_blake3_cache_keys_and_keeps_linker_local() {
        let adapter = BuildAdapter;
        let task = TaskSpec {
            task_id: TaskId("build-1".into()),
            input_root: "root-digest".into(),
            action_cache_opt_in: true,
            ..Default::default()
        };

        let units = vec![
            CompileUnitSpec {
                unit_id: "u1".into(),
                source_path: "src/a.cpp".into(),
                output_object: "obj/a.obj".into(),
                source_digest: "h1".into(),
                flags: vec!["/O2".into()],
                estimated_ms: 12_000,
            },
            CompileUnitSpec {
                unit_id: "u2".into(),
                source_path: "src/b.cpp".into(),
                output_object: "obj/b.obj".into(),
                source_digest: "h2".into(),
                flags: vec!["/O2".into()],
                estimated_ms: 25_000,
            },
        ];

        let cached_key = BuildAdapter::compute_action_key(BuildCompiler::Cl, &[&units[0]], "root-digest");
        let mut cached = BTreeSet::new();
        cached.insert(cached_key);

        let ctx = PlanContext {
            per_chunk_overhead_ms: 200,
            build: BuildContext {
                compiler: BuildCompiler::Cl,
                units,
                linker_cmd: None,
                cached_action_keys: cached,
            },
            ..Default::default()
        };

        let plan = adapter.plan(&task, &ctx).unwrap();
        assert_eq!(plan.cache_hits.len(), 1);
        assert_eq!(plan.chunks.len(), 1);
        assert_eq!(plan.chunks[0].range_label, "u2");
        assert!(plan.chunks[0].action_cache_key.is_some());
        assert_eq!(
            plan.metadata.get("linker_locality").map(String::as_str),
            Some("local_only")
        );

        let merge = adapter
            .merge_cmd(
                &task,
                &[ChunkResult {
                    chunk_id: "c1".into(),
                    index: 0,
                    exit_code: 0,
                    outputs: vec!["obj/a.obj".into(), "obj/b.obj".into()],
                    wall_ms: 20_000,
                    from_cache: false,
                }],
            )
            .unwrap();
        assert_eq!(merge.command.argv[0], "link.exe");
    }
}
