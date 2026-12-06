//! Phase 4 chunkable workload adapters (`ChunkAdapter`) for Mesh-Compute v2.
//!
//! Enforces across all concrete planners:
//! - Minimum chunk wall time: `max(10_000 ms, 30 * per_chunk_overhead_ms)`
//! - Longest Processing Time first (LPT) ordering of scheduled chunks
//! - Deterministic action cache keys (BLAKE3) where applicable

pub mod blender;
pub mod build;
pub mod ffmpeg;
pub mod generic_shard;
pub mod python_map;
pub mod test_shard;

use std::collections::{BTreeMap, BTreeSet};

use mesh_types::v2::{CommandSpec, DigestHex, PlannerKind, TaskSpec};
use mesh_types::TaskId;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use blender::{BlenderAdapter, BlenderContext};
pub use build::{BuildAdapter, BuildCompiler, BuildContext, CompileUnitSpec};
pub use ffmpeg::{FfmpegAdapter, FfmpegContext};
pub use generic_shard::{GenericInputFile, GenericShardAdapter, GenericShardContext};
pub use python_map::{PythonMapAdapter, PythonMapContext, PythonWorkItem};
pub use test_shard::{TestRunnerKind, TestShardAdapter, TestShardContext, TestUnitSpec};

/// Hard minimum chunk duration (10 seconds).
pub const MIN_CHUNK_WALL_MS: u64 = 10_000;

/// Minimum ratio between chunk wall time and per-chunk stage/dispatch overhead.
pub const MIN_OVERHEAD_MULTIPLIER: u64 = 30;

/// Errors returned by chunkable workload planners and mergers.
#[derive(Debug, Error)]
pub enum AdapterError {
    #[error("invalid planning input: {0}")]
    InvalidInput(String),
    #[error("no chunks remaining or produced: {0}")]
    EmptyPlan(String),
    #[error("chunk size rule violated: {0}")]
    ChunkRuleViolation(String),
    #[error("merge failed: {0}")]
    MergeError(String),
}

/// Specification of one executable chunk produced by `ChunkAdapter::plan`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChunkSpec {
    pub chunk_id: String,
    pub index: usize,
    pub command: CommandSpec,
    pub estimated_wall_ms: u64,
    pub inputs: Vec<String>,
    pub expected_outputs: Vec<String>,
    pub action_cache_key: Option<DigestHex>,
    pub range_label: String,
}

/// Complete chunk execution plan for a `TaskSpec`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChunkPlan {
    pub task_id: TaskId,
    pub planner: PlannerKind,
    /// Pending chunks ordered longest-estimated-wall-time-first (LPT).
    pub chunks: Vec<ChunkSpec>,
    /// Optional single pre/parallel pass (e.g. FFmpeg single audio pass).
    pub side_pass: Option<CommandSpec>,
    /// Chunk IDs skipped because they were already completed (resume support).
    pub resumed_completed: Vec<String>,
    /// Cache-hit chunk IDs skipped because outputs exist in action cache.
    pub cache_hits: Vec<String>,
    pub per_chunk_overhead_ms: u64,
    pub min_chunk_wall_ms: u64,
    pub metadata: BTreeMap<String, String>,
}

/// Execution outcome of a single chunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkResult {
    pub chunk_id: String,
    pub index: usize,
    pub exit_code: i32,
    pub outputs: Vec<String>,
    pub wall_ms: u64,
    pub from_cache: bool,
}

/// Final merge step combining chunk outputs into the job's target output.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergePlan {
    pub command: CommandSpec,
    pub input_files: Vec<String>,
    pub output_files: Vec<String>,
    pub verification_checks: Vec<String>,
    pub notes: Option<String>,
}

/// Parsed progress report from a chunk's stdout/stderr line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdapterProgress {
    pub fraction: f32,
    pub completed_units: Option<u64>,
    pub total_units: Option<u64>,
    pub message: String,
}

/// Planner context supplied to `ChunkAdapter::plan`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanContext {
    pub per_chunk_overhead_ms: u64,
    pub completed_chunks: BTreeSet<String>,
    pub ffmpeg: FfmpegContext,
    pub blender: BlenderContext,
    pub build: BuildContext,
    pub python_map: PythonMapContext,
    pub test_shard: TestShardContext,
    pub generic_shard: GenericShardContext,
}

impl Default for PlanContext {
    fn default() -> Self {
        Self {
            per_chunk_overhead_ms: 250,
            completed_chunks: BTreeSet::new(),
            ffmpeg: FfmpegContext::default(),
            blender: BlenderContext::default(),
            build: BuildContext::default(),
            python_map: PythonMapContext::default(),
            test_shard: TestShardContext::default(),
            generic_shard: GenericShardContext::default(),
        }
    }
}

/// Unified trait implemented by all Phase 4 chunkable adapters.
pub trait ChunkAdapter: Send + Sync {
    fn kind(&self) -> PlannerKind;
    fn plan(&self, task: &TaskSpec, ctx: &PlanContext) -> Result<ChunkPlan, AdapterError>;
    fn run_chunk_cmd(&self, chunk: &ChunkSpec) -> CommandSpec;
    fn merge_cmd(&self, task: &TaskSpec, results: &[ChunkResult]) -> Result<MergePlan, AdapterError>;
    fn extract_progress(&self, line: &str, chunk: Option<&ChunkSpec>) -> Option<AdapterProgress>;
}

/// Instantiate the concrete adapter matching `PlannerKind`.
pub fn adapter_for(kind: PlannerKind) -> Box<dyn ChunkAdapter> {
    match kind {
        PlannerKind::Ffmpeg => Box::new(FfmpegAdapter),
        PlannerKind::Blender => Box::new(BlenderAdapter),
        PlannerKind::Build => Box::new(BuildAdapter),
        PlannerKind::PythonMap => Box::new(PythonMapAdapter),
        PlannerKind::TestShard => Box::new(TestShardAdapter),
        PlannerKind::GenericShard => Box::new(GenericShardAdapter),
    }
}

/// Compute the minimum allowed chunk wall time:
/// `max(10_000 ms, 30 * per_chunk_overhead_ms)`.
pub fn min_allowed_chunk_wall_ms(per_chunk_overhead_ms: u64) -> u64 {
    MIN_CHUNK_WALL_MS.max(per_chunk_overhead_ms.saturating_mul(MIN_OVERHEAD_MULTIPLIER))
}

/// Order chunks Longest-Processing-Time-first (LPT) with deterministic tie-breaking.
pub fn sort_lpt(chunks: &mut [ChunkSpec]) {
    chunks.sort_by(|a, b| {
        b.estimated_wall_ms
            .cmp(&a.estimated_wall_ms)
            .then_with(|| a.index.cmp(&b.index))
    });
}

/// Coalesce sequential work units so each group satisfies `estimated_wall_ms >= min_chunk_ms`
/// (unless total work across all units is less than `min_chunk_ms`, yielding one single chunk).
pub fn coalesce_sequential_units<T>(
    units: Vec<(T, u64)>,
    min_chunk_ms: u64,
    max_chunk_ms: Option<u64>,
) -> Vec<(Vec<T>, u64)> {
    if units.is_empty() {
        return Vec::new();
    }

    let mut groups: Vec<(Vec<T>, u64)> = Vec::new();
    let mut cur_items: Vec<T> = Vec::new();
    let mut cur_ms: u64 = 0;

    for (item, item_ms) in units {
        let would_exceed_max = max_chunk_ms
            .is_some_and(|max_ms| !cur_items.is_empty() && cur_ms >= min_chunk_ms && cur_ms + item_ms > max_ms);

        if would_exceed_max {
            groups.push((cur_items, cur_ms));
            cur_items = Vec::new();
            cur_ms = 0;
        }

        cur_items.push(item);
        cur_ms = cur_ms.saturating_add(item_ms);

        if cur_ms >= min_chunk_ms && max_chunk_ms.is_none() {
            groups.push((cur_items, cur_ms));
            cur_items = Vec::new();
            cur_ms = 0;
        }
    }

    if !cur_items.is_empty() {
        if let Some(last) = groups.last_mut() {
            if cur_ms < min_chunk_ms {
                last.0.extend(cur_items);
                last.1 = last.1.saturating_add(cur_ms);
            } else {
                groups.push((cur_items, cur_ms));
            }
        } else {
            groups.push((cur_items, cur_ms));
        }
    }

    groups
}

/// Extract a floating-point percentage from a stdout line (`42%` or `42.5%`).
pub(crate) fn parse_percent_in_line(line: &str) -> Option<f32> {
    let bytes = line.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'%' {
            let mut start = idx;
            while start > 0 && bytes[start - 1] == b' ' {
                start -= 1;
            }
            let num_end = start;
            while start > 0 && (bytes[start - 1].is_ascii_digit() || bytes[start - 1] == b'.') {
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
