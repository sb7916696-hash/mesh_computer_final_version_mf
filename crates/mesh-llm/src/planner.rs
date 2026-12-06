//! Phase 5 Class B LLM routing & layer-split integer-repair planner.

use std::collections::BTreeSet;

use mesh_profile::llm_memory::{
    LlmMemoryEstimate, LlmMemoryParams, DEFAULT_COMPUTE_OVERHEAD_BYTES,
    SINGLE_DEVICE_VRAM_RESERVE_BYTES,
};
use mesh_types::v2::{BloomSummary, DigestHex, LinkType, LlmSettings, NodeAd};
use mesh_types::NodeId;
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::LlmError;

const GIB: u64 = 1024 * 1024 * 1024;
const MIB: u64 = 1024 * 1024;

/// Resolved GGUF/model descriptor used for placement and routing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSpec {
    pub id: String,
    pub quantization: Option<String>,
    pub file_hash: Option<DigestHex>,
    pub memory: LlmMemoryParams,
}

impl ModelSpec {
    /// Compute the memory footprint estimate via `mesh-profile::llm_memory`.
    pub fn estimate(&self) -> Result<LlmMemoryEstimate, LlmError> {
        self.memory
            .estimate()
            .map_err(|e| LlmError::InvalidModel(e.to_string()))
    }
}

/// Extract a canonical GGUF quantization label (e.g. `Q4_K_M`, `Q8_0`, `F16`) from a name.
pub fn extract_quantization(name: &str) -> Option<String> {
    let upper = name.to_ascii_uppercase();
    let known = [
        "Q2_K", "Q3_K_S", "Q3_K_M", "Q3_K_L", "Q4_0", "Q4_1", "Q4_K_S", "Q4_K_M", "Q5_0",
        "Q5_1", "Q5_K_S", "Q5_K_M", "Q6_K", "Q8_0", "IQ2_XXS", "IQ3_XS", "IQ4_NL", "IQ4_XS",
        "F16", "BF16", "F32",
    ];
    for q in known {
        if upper.contains(q) {
            return Some(q.to_string());
        }
    }
    None
}

fn normalize_model_key(raw: &str) -> String {
    raw.trim()
        .trim_end_matches(".gguf")
        .trim_end_matches(".GGUF")
        .to_ascii_lowercase()
}

/// Resolve a requested model name (Ollama tag, OpenAI model ID, or `.gguf` name)
/// against a catalog of known models.
pub fn resolve_model(requested: &str, catalog: &[ModelSpec]) -> Result<ModelSpec, LlmError> {
    let norm_req = normalize_model_key(requested);
    if norm_req.is_empty() {
        return Err(LlmError::ModelNotFound("empty model identifier".into()));
    }

    if let Some(exact) = catalog.iter().find(|m| m.id == requested) {
        return Ok(exact.clone());
    }

    if let Some(norm_match) = catalog
        .iter()
        .find(|m| normalize_model_key(&m.id) == norm_req)
    {
        return Ok(norm_match.clone());
    }

    let req_quant = extract_quantization(requested);
    let req_base = norm_req
        .split(':')
        .next()
        .unwrap_or(&norm_req)
        .to_string();

    if let Some(base_match) = catalog.iter().find(|m| {
        let m_norm = normalize_model_key(&m.id);
        let m_base = m_norm.split(':').next().unwrap_or(&m_norm);
        m_base == req_base
            && (req_quant.is_none()
                || m.quantization.as_deref().map(str::to_ascii_uppercase) == req_quant)
    }) {
        return Ok(base_match.clone());
    }

    Err(LlmError::ModelNotFound(requested.to_string()))
}

/// Per-node LLM capacity, cache, and link view derived from `NodeAd` + warm cache state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeLlmState {
    pub node_id: NodeId,
    pub is_local: bool,
    pub online: bool,
    pub trusted: bool,
    pub quarantined: bool,
    pub under_pressure: bool,
    pub vram_free_bytes: u64,
    pub ram_spill_bytes: u64,
    pub warm_models: BTreeSet<String>,
    pub cas_digests: BTreeSet<DigestHex>,
    pub cas_summary: BloomSummary,
    pub speed_b: f32,
    pub reliability: f32,
    pub owner_impact: f32,
    pub link_type: LinkType,
    pub link_rtt_ms: f32,
    pub link_bandwidth_mbps: f64,
}

impl NodeLlmState {
    /// Construct a `NodeLlmState` from a `NodeAd` relative to `origin_node_id`.
    pub fn from_node_ad(
        ad: &NodeAd,
        origin_node_id: &NodeId,
        is_local: bool,
        warm_models: impl IntoIterator<Item = String>,
        under_pressure: bool,
    ) -> Self {
        let vram_free_bytes = ad
            .gpus
            .iter()
            .map(|g| g.vram_total_bytes.saturating_sub(g.vram_used_bytes))
            .max()
            .unwrap_or(0);

        let (link_rtt_ms, link_bandwidth_mbps) = if is_local {
            (0.0, f64::INFINITY)
        } else if let Some(link) = ad
            .net
            .peer_links
            .iter()
            .find(|l| &l.peer_id == origin_node_id)
        {
            (link.rtt_ms, link.bandwidth_bps as f64 / 1_000_000.0)
        } else {
            let fallback_mbps = match ad.net.link_type {
                LinkType::Wired => 1_000.0,
                LinkType::Wifi5Ghz => 400.0,
                LinkType::Wifi24Ghz => 80.0,
                LinkType::Unknown => 0.0,
            };
            (5.0, fallback_mbps)
        };

        let owner_impact = if ad.owner.fullscreen || ad.owner.idle_secs < 30 {
            0.7
        } else if ad.owner.locked {
            0.0
        } else {
            0.2
        };

        Self {
            node_id: ad.node_id.clone(),
            is_local,
            online: ad.online,
            trusted: ad.trusted,
            quarantined: ad.quarantined,
            under_pressure,
            vram_free_bytes,
            ram_spill_bytes: 0,
            warm_models: warm_models.into_iter().collect(),
            cas_digests: BTreeSet::new(),
            cas_summary: ad.cas_summary.clone(),
            speed_b: ad.speed.b.max(0.05),
            reliability: ad.reliability.clamp(0.0, 1.0),
            owner_impact,
            link_type: ad.net.link_type,
            link_rtt_ms,
            link_bandwidth_mbps,
        }
    }

    pub fn has_warm(&self, model: &ModelSpec) -> bool {
        let norm = normalize_model_key(&model.id);
        self.warm_models
            .iter()
            .any(|w| w == &model.id || normalize_model_key(w) == norm)
    }

    pub fn has_cas(&self, model: &ModelSpec) -> bool {
        let Some(hash) = model.file_hash.as_deref() else {
            return false;
        };
        self.cas_digests.contains(hash) || self.cas_summary.might_contain_hex(hash)
    }
}

/// Configuration for `LlmPlanner`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlannerConfig {
    /// Minimum peer link bandwidth in Mbps required to split layers across nodes (default 300).
    pub min_split_link_mbps: u32,
    /// Allow CPU RAM spill to supplement free VRAM during multi-node layer split.
    pub allow_ram_spill_in_split: bool,
    /// Per-node runtime overhead reserved during multi-node split.
    pub split_node_overhead_bytes: u64,
    /// Safety VRAM margin left free per device (default 512 MiB).
    pub safety_reserve_bytes: u64,
}

impl Default for PlannerConfig {
    fn default() -> Self {
        let defaults = LlmSettings::default();
        Self {
            min_split_link_mbps: defaults.min_split_link_mbps,
            allow_ram_spill_in_split: true,
            split_node_overhead_bytes: DEFAULT_COMPUTE_OVERHEAD_BYTES,
            safety_reserve_bytes: SINGLE_DEVICE_VRAM_RESERVE_BYTES,
        }
    }
}

/// Assignment of contiguous model layers to one node in a multi-node split.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerAssignment {
    pub node_id: NodeId,
    pub layers: u32,
    pub layer_start: u32,
    pub layer_end: u32,
    pub assigned_bytes: u64,
    pub usable_mem_bytes: u64,
    pub warm_hit: bool,
    pub cas_hit: bool,
}

/// Result of per-request Class B LLM routing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum RoutingPlan {
    Local {
        node_id: NodeId,
        estimate: LlmMemoryEstimate,
        warm_hit: bool,
    },
    SingleWorker {
        node_id: NodeId,
        estimate: LlmMemoryEstimate,
        score: f32,
        warm_hit: bool,
        cas_hit: bool,
    },
    LayerSplit {
        assignments: Vec<LayerAssignment>,
        total_layers: u32,
        layer_bytes: u64,
        predicted_stage_ms: f64,
        min_link_mbps: f64,
        estimate: LlmMemoryEstimate,
    },
}

/// Class B LLM request router and layer-split planner.
#[derive(Debug, Clone, Default)]
pub struct LlmPlanner {
    pub config: PlannerConfig,
}

impl LlmPlanner {
    pub fn new(config: PlannerConfig) -> Self {
        Self { config }
    }

    /// Route an LLM request across local and cluster nodes:
    /// 1. Check warm/CAS and local GPU fit (`mesh-profile::llm_memory`)
    /// 2. Pick best single worker (Section 10.4 Class B weights)
    /// 3. Plan minimal-node layer split with integer repair
    pub fn plan(&self, model: &ModelSpec, nodes: &[NodeLlmState]) -> Result<RoutingPlan, LlmError> {
        let estimate = model.estimate()?;
        if model.memory.n_layers == 0 {
            return Err(LlmError::InvalidModel(
                "model n_layers must be greater than zero".into(),
            ));
        }

        // 1. Local GPU fit when local is healthy and not under pressure.
        if let Some(local) = nodes.iter().find(|n| n.is_local) {
            let fits_local = model
                .memory
                .fits_single_device(local.vram_free_bytes)
                .map_err(|e| LlmError::InvalidModel(e.to_string()))?;
            if local.online && !local.quarantined && !local.under_pressure && fits_local {
                return Ok(RoutingPlan::Local {
                    node_id: local.node_id.clone(),
                    estimate,
                    warm_hit: local.has_warm(model),
                });
            }
        }

        // 2. Best single eligible worker where model fits via `mesh-profile::llm_memory`.
        let single_candidates: Vec<&NodeLlmState> = nodes
            .iter()
            .filter(|n| {
                !n.is_local
                    && n.online
                    && n.trusted
                    && !n.quarantined
                    && !n.under_pressure
                    && model
                        .memory
                        .fits_single_device(n.vram_free_bytes)
                        .unwrap_or(false)
            })
            .collect();

        if !single_candidates.is_empty() {
            let scored = score_single_workers(model, &estimate, &single_candidates);
            if let Some((best, score)) = scored.into_iter().next() {
                return Ok(RoutingPlan::SingleWorker {
                    node_id: best.node_id.clone(),
                    estimate,
                    score,
                    warm_hit: best.has_warm(model),
                    cas_hit: best.has_cas(model),
                });
            }
        }

        // 3. Multi-node layer split.
        self.plan_layer_split(model, &estimate, nodes)
    }

    fn plan_layer_split(
        &self,
        model: &ModelSpec,
        estimate: &LlmMemoryEstimate,
        nodes: &[NodeLlmState],
    ) -> Result<RoutingPlan, LlmError> {
        let total_layers = model.memory.n_layers;
        let model_layer_total = estimate
            .weights_bytes
            .saturating_add(estimate.kv_cache_bytes);
        let layer_bytes = model_layer_total
            .div_ceil(u64::from(total_layers))
            .max(1);

        let min_mbps = f64::from(self.config.min_split_link_mbps);
        let mut rejected_slow_link = false;

        #[derive(Clone)]
        struct SplitCand<'a> {
            node: &'a NodeLlmState,
            usable_mem: u64,
            max_layers: u32,
            warm: bool,
            cas: bool,
            link_rank: u8,
        }

        let mut cands: Vec<SplitCand<'_>> = Vec::new();
        for node in nodes {
            if !node.online || node.quarantined || node.under_pressure {
                continue;
            }
            if !node.is_local && !node.trusted {
                continue;
            }
            if !node.is_local && node.link_bandwidth_mbps < min_mbps {
                rejected_slow_link = true;
                debug!(
                    node = %node.node_id,
                    bw_mbps = node.link_bandwidth_mbps,
                    min_mbps,
                    "excluding node from LLM layer split due to slow link"
                );
                continue;
            }

            let usable_mem = self.usable_split_memory(node);
            let max_layers = (usable_mem / layer_bytes).min(u64::from(total_layers)) as u32;
            if max_layers == 0 {
                continue;
            }

            let link_rank = if node.is_local {
                0
            } else {
                match node.link_type {
                    LinkType::Wired => 1,
                    LinkType::Wifi5Ghz => 2,
                    LinkType::Unknown => 3,
                    LinkType::Wifi24Ghz => 4,
                }
            };

            cands.push(SplitCand {
                node,
                usable_mem,
                max_layers,
                warm: node.has_warm(model),
                cas: node.has_cas(model),
                link_rank,
            });
        }

        let total_capacity: u64 = cands.iter().map(|c| u64::from(c.max_layers)).sum();
        if total_capacity < u64::from(total_layers) {
            if rejected_slow_link && cands.is_empty() {
                return Err(LlmError::SplitLinkTooSlow {
                    min_mbps: self.config.min_split_link_mbps,
                });
            }
            if rejected_slow_link {
                return Err(LlmError::SplitLinkTooSlow {
                    min_mbps: self.config.min_split_link_mbps,
                });
            }
            return Err(LlmError::InsufficientClusterMemory {
                required_bytes: estimate.total_bytes,
                available_layers: total_capacity as u32,
                required_layers: total_layers,
            });
        }

        // Prefer largest layer capacity first so we choose the fewest possible nodes,
        // breaking ties by link quality, warm/CAS locality, speed, RTT, and node ID.
        cands.sort_by(|a, b| {
            b.max_layers
                .cmp(&a.max_layers)
                .then_with(|| a.link_rank.cmp(&b.link_rank))
                .then_with(|| b.warm.cmp(&a.warm))
                .then_with(|| b.cas.cmp(&a.cas))
                .then_with(|| b.node.speed_b.total_cmp(&a.node.speed_b))
                .then_with(|| a.node.link_rtt_ms.total_cmp(&b.node.link_rtt_ms))
                .then_with(|| a.node.node_id.0.cmp(&b.node.node_id.0))
        });

        // Pick minimal prefix whose combined max_layers >= total_layers.
        let mut selected: Vec<SplitCand<'_>> = Vec::new();
        let mut running_cap = 0u64;
        for c in cands {
            running_cap += u64::from(c.max_layers);
            selected.push(c);
            if running_cap >= u64::from(total_layers) {
                break;
            }
        }

        // Initial proportional assignment weighted by speed_b, clamped to [1, max_layers].
        let k = selected.len();
        let total_speed: f64 = selected
            .iter()
            .map(|c| f64::from(c.node.speed_b.max(0.05)))
            .sum();

        let mut counts: Vec<u32> = selected
            .iter()
            .map(|c| {
                let share = (f64::from(total_layers)
                    * (f64::from(c.node.speed_b.max(0.05)) / total_speed))
                    .floor() as u32;
                share.clamp(1, c.max_layers)
            })
            .collect();

        // Integer repair pass 1: trim excess layers from the slowest stage first.
        let mut assigned_sum: u32 = counts.iter().sum();
        while assigned_sum > total_layers {
            let mut worst_idx = None;
            let mut worst_cost = -1.0f64;
            for i in 0..k {
                if counts[i] <= 1 {
                    continue;
                }
                let cost = f64::from(counts[i]) / f64::from(selected[i].node.speed_b.max(0.05));
                if cost > worst_cost {
                    worst_cost = cost;
                    worst_idx = Some(i);
                }
            }
            if let Some(i) = worst_idx {
                counts[i] -= 1;
                assigned_sum -= 1;
            } else {
                // Fallback if every node had 1 layer (e.g., total_layers < k): trim smallest capacity.
                if let Some((i, _)) = counts
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(_, &cnt)| cnt > 0)
                {
                    counts[i] -= 1;
                    assigned_sum -= 1;
                } else {
                    break;
                }
            }
        }

        // Integer repair pass 2: add remaining layers to the node minimizing slowest stage time.
        while assigned_sum < total_layers {
            let mut best_idx = None;
            let mut best_resulting_cost = f64::INFINITY;
            for i in 0..k {
                if counts[i] >= selected[i].max_layers {
                    continue;
                }
                let speed = f64::from(selected[i].node.speed_b.max(0.05));
                let candidate_cost = f64::from(counts[i] + 1) / speed;
                if candidate_cost < best_resulting_cost {
                    best_resulting_cost = candidate_cost;
                    best_idx = Some(i);
                }
            }
            let idx = best_idx.ok_or(LlmError::InsufficientClusterMemory {
                required_bytes: estimate.total_bytes,
                available_layers: assigned_sum,
                required_layers: total_layers,
            })?;
            counts[idx] += 1;
            assigned_sum += 1;
        }

        let mut assignments = Vec::new();
        let mut cursor = 0u32;
        let mut slowest_stage_ms = 0.0f64;
        let mut min_link_mbps = f64::INFINITY;

        for (i, c) in selected.into_iter().enumerate() {
            let n = counts[i];
            if n == 0 {
                continue;
            }
            let assigned_bytes = u64::from(n) * layer_bytes;
            debug_assert!(assigned_bytes <= c.usable_mem);

            let stage_ms = (f64::from(n) / f64::from(c.node.speed_b.max(0.05))) * 10.0
                + f64::from(c.node.link_rtt_ms);
            if stage_ms > slowest_stage_ms {
                slowest_stage_ms = stage_ms;
            }
            if !c.node.is_local && c.node.link_bandwidth_mbps < min_link_mbps {
                min_link_mbps = c.node.link_bandwidth_mbps;
            }

            assignments.push(LayerAssignment {
                node_id: c.node.node_id.clone(),
                layers: n,
                layer_start: cursor,
                layer_end: cursor + n,
                assigned_bytes,
                usable_mem_bytes: c.usable_mem,
                warm_hit: c.warm,
                cas_hit: c.cas,
            });
            cursor += n;
        }

        if min_link_mbps.is_infinite() {
            min_link_mbps = 0.0;
        }

        Ok(RoutingPlan::LayerSplit {
            assignments,
            total_layers,
            layer_bytes,
            predicted_stage_ms: slowest_stage_ms,
            min_link_mbps,
            estimate: *estimate,
        })
    }

    fn usable_split_memory(&self, node: &NodeLlmState) -> u64 {
        let raw = if self.config.allow_ram_spill_in_split {
            node.vram_free_bytes.saturating_add(node.ram_spill_bytes)
        } else {
            node.vram_free_bytes
        };
        let overhead = self
            .config
            .safety_reserve_bytes
            .saturating_add(self.config.split_node_overhead_bytes);
        raw.saturating_sub(overhead)
    }
}

fn score_single_workers<'a>(
    model: &ModelSpec,
    estimate: &LlmMemoryEstimate,
    candidates: &[&'a NodeLlmState],
) -> Vec<(&'a NodeLlmState, f32)> {
    // Section 10.4 Class B weights:
    // w_time=0.30, w_locality=0.20, w_balance=0.05, w_owner=0.05, w_reliability=0.05, w_fit=0.35
    let raw_times: Vec<f64> = candidates
        .iter()
        .map(|n| {
            let compute = 1_000.0 / f64::from(n.speed_b.max(0.05));
            let transfer = if n.has_warm(model) || n.has_cas(model) {
                0.0
            } else {
                let bytes_per_sec = (n.link_bandwidth_mbps.max(1.0) * 1_000_000.0) / 8.0;
                (estimate.weights_bytes as f64 / bytes_per_sec) * 1_000.0
            };
            compute + transfer + f64::from(n.link_rtt_ms)
        })
        .collect();

    let min_time = raw_times
        .iter()
        .copied()
        .fold(f64::INFINITY, f64::min)
        .max(1.0);

    let mut out: Vec<(&'a NodeLlmState, f32)> = candidates
        .iter()
        .zip(raw_times.iter())
        .map(|(n, &t)| {
            let s_time = (min_time / t.max(1.0)).clamp(0.0, 1.0) as f32;
            let s_locality = if n.has_warm(model) {
                1.0
            } else if n.has_cas(model) {
                0.7
            } else {
                0.0
            };
            let headroom = n
                .vram_free_bytes
                .saturating_sub(estimate.total_bytes + SINGLE_DEVICE_VRAM_RESERVE_BYTES);
            let s_balance = (headroom as f64 / (16.0 * GIB as f64)).clamp(0.0, 1.0) as f32;
            let s_owner = (1.0 - n.owner_impact).clamp(0.0, 1.0);
            let s_reliability = n.reliability.clamp(0.0, 1.0);
            // Best-fit + warm bonus for S_fit (0.35).
            let tightness =
                (estimate.total_bytes as f64 / n.vram_free_bytes.max(1) as f64).clamp(0.0, 1.0);
            let s_fit = (0.7 * tightness + if n.has_warm(model) { 0.3 } else { 0.0 }) as f32;

            let total = 0.30 * s_time
                + 0.20 * s_locality
                + 0.05 * s_balance
                + 0.05 * s_owner
                + 0.05 * s_reliability
                + 0.35 * s_fit;
            (*n, total)
        })
        .collect();

    out.sort_by(|a, b| {
        b.1.total_cmp(&a.1)
            .then_with(|| a.0.node_id.0.cmp(&b.0.node_id.0))
    });
    out
}

/// Convenience helper for building a standard 7B/8B/32B `ModelSpec` in tests or catalogs.
pub fn sample_model_spec(
    id: impl Into<String>,
    weights_mib: u64,
    n_layers: u32,
    n_ctx: u32,
) -> ModelSpec {
    let id_str = id.into();
    let quantization = extract_quantization(&id_str);
    ModelSpec {
        id: id_str,
        quantization,
        file_hash: None,
        memory: LlmMemoryParams {
            weights_bytes: weights_mib * MIB,
            n_layers,
            n_ctx,
            n_kv_heads: 8,
            head_dim: 128,
            bytes_per_elem: 2,
            compute_overhead_bytes: DEFAULT_COMPUTE_OVERHEAD_BYTES,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(
        id: &str,
        is_local: bool,
        vram_gib: u64,
        speed_b: f32,
        bw_mbps: f64,
        link_type: LinkType,
    ) -> NodeLlmState {
        NodeLlmState {
            node_id: NodeId(id.into()),
            is_local,
            online: true,
            trusted: true,
            quarantined: false,
            under_pressure: false,
            vram_free_bytes: vram_gib * GIB,
            ram_spill_bytes: 0,
            warm_models: BTreeSet::new(),
            cas_digests: BTreeSet::new(),
            cas_summary: BloomSummary::default(),
            speed_b,
            reliability: 0.99,
            owner_impact: 0.1,
            link_type,
            link_rtt_ms: if is_local { 0.0 } else { 1.5 },
            link_bandwidth_mbps: bw_mbps,
        }
    }

    #[test]
    fn resolves_ollama_and_gguf_model_names() {
        let mut m = sample_model_spec("llama3.1:8b-q4_k_m", 4600, 32, 4096);
        m.file_hash = Some("abc123".into());
        let catalog = [m.clone()];

        let resolved = resolve_model("llama3.1:8b-q4_k_m.gguf", &catalog).unwrap();
        assert_eq!(resolved.id, "llama3.1:8b-q4_k_m");
        assert_eq!(resolved.quantization.as_deref(), Some("Q4_K_M"));
        assert_eq!(resolved.file_hash.as_deref(), Some("abc123"));
    }

    #[test]
    fn routes_local_when_fit_and_unpressured_else_best_single_worker() {
        let model = sample_model_spec("llama3.2:3b-q4_k_m", 2048, 28, 2048);
        let local_ok = node("local", true, 8, 1.0, f64::INFINITY, LinkType::Wired);
        let remote_fast = node("w-fast", false, 16, 2.0, 1000.0, LinkType::Wired);

        let planner = LlmPlanner::default();
        let plan = planner.plan(&model, &[local_ok.clone(), remote_fast.clone()]).unwrap();
        assert!(matches!(plan, RoutingPlan::Local { .. }));

        // If local is under pressure or lacks VRAM, pick best single worker.
        let mut local_small = local_ok;
        local_small.vram_free_bytes = 2 * GIB;
        let mut remote_warm = node("w-warm", false, 8, 1.5, 1000.0, LinkType::Wired);
        remote_warm.warm_models.insert(model.id.clone());

        let plan2 = planner
            .plan(&model, &[local_small, remote_fast, remote_warm])
            .unwrap();
        match plan2 {
            RoutingPlan::SingleWorker { node_id, warm_hit, .. } => {
                assert_eq!(node_id, NodeId("w-warm".into()));
                assert!(warm_hit);
            }
            other => panic!("expected SingleWorker, got {other:?}"),
        }
    }

    #[test]
    fn layer_split_prefers_fewest_nodes_and_repairs_exact_sum() {
        // 64 layers, 16 GiB weights -> ~17.5 GiB total; no single 12 GiB node can hold it.
        let model = sample_model_spec("qwen2.5:32b-q4_k_m", 16 * 1024, 64, 4096);
        let local = node("local", true, 2, 0.5, f64::INFINITY, LinkType::Wired);
        let w1 = node("w1", false, 12, 2.0, 1000.0, LinkType::Wired);
        let w2 = node("w2", false, 12, 1.0, 1000.0, LinkType::Wired);
        let w3 = node("w3", false, 6, 1.0, 1000.0, LinkType::Wired);

        let planner = LlmPlanner::default();
        let plan = planner.plan(&model, &[local, w1, w2, w3]).unwrap();

        match plan {
            RoutingPlan::LayerSplit {
                assignments,
                total_layers,
                layer_bytes,
                ..
            } => {
                assert_eq!(total_layers, 64);
                // w1 + w2 alone have ~10.5 + 10.5 = 21 GiB usable, so 2 nodes suffice (not 3 or 4).
                assert_eq!(assignments.len(), 2);
                let sum: u32 = assignments.iter().map(|a| a.layers).sum();
                assert_eq!(sum, 64);
                for a in &assignments {
                    assert!(a.layers > 0);
                    assert!(u64::from(a.layers) * layer_bytes <= a.usable_mem_bytes);
                    assert_eq!(a.assigned_bytes, u64::from(a.layers) * layer_bytes);
                }
                // Faster w1 (speed 2.0) should get more layers than w2 (speed 1.0) within capacity.
                assert!(assignments[0].layers >= assignments[1].layers);
            }
            other => panic!("expected LayerSplit, got {other:?}"),
        }
    }

    #[test]
    fn refuses_layer_split_across_links_below_minimum_mbps() {
        let model = sample_model_spec("qwen2.5:32b-q4_k_m", 16 * 1024, 64, 4096);
        let local = node("local", true, 2, 0.5, f64::INFINITY, LinkType::Wired);
        let slow_wifi1 = node("slow1", false, 12, 1.0, 150.0, LinkType::Wifi24Ghz);
        let slow_wifi2 = node("slow2", false, 12, 1.0, 299.0, LinkType::Wifi5Ghz);

        let planner = LlmPlanner::default();
        let err = planner
            .plan(&model, &[local, slow_wifi1, slow_wifi2])
            .unwrap_err();
        assert!(matches!(err, LlmError::SplitLinkTooSlow { min_mbps: 300 }));
    }
}
