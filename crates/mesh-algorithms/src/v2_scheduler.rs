//! Phase 3 Coordinator Scheduler v2 (Section 10).
//!
//! Pipeline:
//! 1. **Filter** (all 8 §10.3 hard constraints)
//! 2. **Score** (exact §10.4 weights per class A1/A2, Interactive A, B LLM, C Stream
//!    + power-of-two-choices tie-break via seeded `ChaCha8Rng`)
//! 3. **Reserve & Confirm** (late-binding top-3 candidates against `ResourceLedger`
//!    with 10 s tentative TTL)
//!
//! Pure, deterministic `O(N log N)` function of `(snapshot, task, seed)`.

use mesh_types::{
    ContributionMode, Decision, DecisionAction, NodeAd, NodeId, ReasonCode, Sensitivity,
    TaskClass, TaskPriorityTier, TaskSpec, TimeBreakdown, V2Lease,
};
use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use serde::{Deserialize, Serialize};

use crate::cost_model::{
    evaluate_node_cost, is_ad_stale, owner_penalty_ms, peer_link_stats, speed_for_class,
    CostModelConfig, NodeCostInput,
};
use crate::ledger::{
    LedgerResources, ResourceLedger, DEFAULT_LEASE_TTL_MS, DEFAULT_RESERVATION_TTL_MS,
};
use crate::phi_accrual::PhiAccrualDetector;
use crate::preemption::{can_start_on_node, PreemptionPolicy};

/// Class C minimum streaming requirements (Section 10.3 #7 & Appendix A).
pub const STREAM_MAX_RTT_MS: f32 = 20.0;
pub const STREAM_MIN_BANDWIDTH_BPS: u64 = 30_000_000;

/// Minimum thermal perf percentage allowed before throttling filter rejects (Section 10.3 #5).
pub const MIN_PERF_PERCENT: f32 = 70.0;

/// Normalized §10.4 scoring weights for a task class.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ScoreWeights {
    pub w_time: f32,
    pub w_locality: f32,
    pub w_balance: f32,
    pub w_owner: f32,
    pub w_reliability: f32,
    /// `S_fit` for class B (LLM) or `S_latency` for class C (Stream).
    pub w_other: f32,
}

impl ScoreWeights {
    /// Exact §10.4 table defaults by task class and priority.
    pub fn for_task(class: TaskClass, priority: TaskPriorityTier) -> Self {
        match class {
            TaskClass::B => Self {
                w_time: 0.30,
                w_locality: 0.20,
                w_balance: 0.05,
                w_owner: 0.05,
                w_reliability: 0.05,
                w_other: 0.35, // S_fit
            },
            TaskClass::C => Self {
                w_time: 0.20,
                w_locality: 0.0,
                w_balance: 0.0,
                w_owner: 0.20,
                w_reliability: 0.10,
                w_other: 0.50, // latency (RTT, bandwidth, encoder)
            },
            TaskClass::A1 | TaskClass::A2 | TaskClass::D => {
                if priority == TaskPriorityTier::Interactive {
                    Self {
                        w_time: 0.55,
                        w_locality: 0.10,
                        w_balance: 0.05,
                        w_owner: 0.20,
                        w_reliability: 0.10,
                        w_other: 0.0,
                    }
                } else {
                    Self {
                        w_time: 0.45,
                        w_locality: 0.15,
                        w_balance: 0.15,
                        w_owner: 0.15,
                        w_reliability: 0.10,
                        w_other: 0.0,
                    }
                }
            }
        }
    }
}

/// Configuration for the v2 coordinator scheduler.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct V2SchedulerConfig {
    pub cost_model: CostModelConfig,
    pub preemption_policy: PreemptionPolicy,
    pub allow_on_battery_default: bool,
    pub tie_epsilon: f32,
    pub confirm_top_k: usize,
    pub input_size_bytes_default: u64,
    pub output_size_bytes_default: u64,
}

impl Default for V2SchedulerConfig {
    fn default() -> Self {
        Self {
            cost_model: CostModelConfig::default(),
            preemption_policy: PreemptionPolicy::default(),
            allow_on_battery_default: false,
            tie_epsilon: 0.015,
            confirm_top_k: 3,
            input_size_bytes_default: 64 * 1024 * 1024,
            output_size_bytes_default: 8 * 1024 * 1024,
        }
    }
}

/// Candidate snapshot passed to `filter_candidates` / `score_candidates` / `place`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SchedulerNodeState {
    pub ad: NodeAd,
    pub allow_on_battery: bool,
}

impl SchedulerNodeState {
    pub fn from_ad(ad: NodeAd) -> Self {
        Self {
            ad,
            allow_on_battery: false,
        }
    }
}

/// Result of the §10.3 filter step for a single node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterOutcome {
    pub node_id: NodeId,
    pub eligible: bool,
    pub rejection_reasons: Vec<ReasonCode>,
}

/// Detailed score breakdown for an eligible candidate.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScoredCandidate {
    pub node_id: NodeId,
    pub total_score: f32,
    pub s_time: f32,
    pub s_locality: f32,
    pub s_balance: f32,
    pub s_owner: f32,
    pub s_reliability: f32,
    pub s_other: f32,
    pub predicted: TimeBreakdown,
}

/// Outcome of `place()` (§10.5).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PlacementResult {
    Granted {
        node_id: NodeId,
        lease: V2Lease,
        decision: Decision,
    },
    Wait {
        estimated_start_ms: u64,
        decision: Decision,
    },
    Deny {
        decision: Decision,
    },
}

/// Check all 8 §10.3 hard filter constraints for a single candidate node.
pub fn filter_node(
    node: &SchedulerNodeState,
    origin_ad: Option<&NodeAd>,
    task: &TaskSpec,
    ledger: &ResourceLedger,
    phi: Option<&PhiAccrualDetector>,
    now_ms: u64,
    cfg: &V2SchedulerConfig,
) -> FilterOutcome {
    let ad = &node.ad;
    let mut reasons = Vec::new();

    // Filter 1: Online, trusted, heartbeat fresh (phi < suspect + staleness <= 3 heartbeats),
    // contribution mode permits this task class & priority.
    if !ad.online {
        reasons.push(ReasonCode {
            code: "offline".into(),
            message: "node is offline".into(),
        });
    }
    if !ad.trusted {
        reasons.push(ReasonCode {
            code: "untrusted".into(),
            message: "node is not trusted".into(),
        });
    }
    if is_ad_stale(
        ad,
        now_ms,
        cfg.cost_model.heartbeat_interval_ms,
        cfg.cost_model.stale_heartbeats,
    ) {
        reasons.push(ReasonCode {
            code: "stale_ad".into(),
            message: "node advertisement older than 3 heartbeats".into(),
        });
    }
    if let Some(detector) = phi {
        if !detector.is_healthy(&ad.node_id, now_ms) {
            reasons.push(ReasonCode {
                code: "phi_suspect_or_dead".into(),
                message: "phi-accrual detector marked node suspect or dead".into(),
            });
        }
    }
    match ad.owner.contribution_mode {
        ContributionMode::Off => {
            reasons.push(ReasonCode {
                code: "contribution_off".into(),
                message: "node contribution mode is Off".into(),
            });
        }
        ContributionMode::IdleOnly => {
            if !can_start_on_node(ad, task.priority, &cfg.preemption_policy) {
                reasons.push(ReasonCode {
                    code: "owner_busy_idle_only".into(),
                    message: "owner is active and contribution mode is IdleOnly".into(),
                });
            }
        }
        ContributionMode::Always | ContributionMode::Scheduled => {}
    }

    // Filter 2: OS build compatible, architecture, required runtimes present.
    if let Some(min_b) = task.platform.os_build_min {
        if ad.os_build < min_b {
            reasons.push(ReasonCode {
                code: "os_build_too_old".into(),
                message: format!("os_build {} < min {}", ad.os_build, min_b),
            });
        }
    }
    if let Some(max_b) = task.platform.os_build_max {
        if ad.os_build > max_b {
            reasons.push(ReasonCode {
                code: "os_build_too_new".into(),
                message: format!("os_build {} > max {}", ad.os_build, max_b),
            });
        }
    }
    if ad.arch != task.platform.arch {
        reasons.push(ReasonCode {
            code: "arch_mismatch".into(),
            message: "CPU architecture mismatch".into(),
        });
    }
    for rt in &task.platform.runtimes_required {
        if !ad.capabilities.iter().any(|c| &c.name == rt) {
            reasons.push(ReasonCode {
                code: "missing_runtime".into(),
                message: format!("missing required runtime `{rt}`"),
            });
        }
    }

    // Filter 3: Free resources after reserves MINUS ledger commitments (CPU, RAM, commit, VRAM, disk).
    let req = LedgerResources::from_request(&task.resources);
    let headroom = ledger
        .available_headroom(&ad.node_id, now_ms)
        .unwrap_or_else(|| LedgerResources::from_node_ad_usable(ad));
    if !req.fits_in(&headroom) {
        reasons.push(ReasonCode {
            code: "insufficient_headroom".into(),
            message: "insufficient free CPU/RAM/commit/VRAM/disk after reserves & ledger".into(),
        });
    }

    // Filter 4: GPU requirements (min VRAM, vendor, hardware encoder).
    if let Some(ref gpu_req) = task.platform.gpu {
        let matching_gpu = ad.gpus.iter().any(|g| {
            let vram_free = g
                .vram_total_bytes
                .saturating_sub(g.vram_used_bytes)
                .saturating_sub(ad.reserves.reserve_vram_bytes);
            let vram_ok = vram_free >= gpu_req.min_vram_bytes.max(task.resources.vram_bytes);
            let vendor_ok = gpu_req
                .preferred_vendor
                .as_ref()
                .map(|v| g.name.to_ascii_lowercase().contains(&v.to_ascii_lowercase()))
                .unwrap_or(true);
            let enc_ok = !gpu_req.require_hw_encoder || !g.encoders.is_empty();
            vram_ok && vendor_ok && enc_ok
        });
        if !matching_gpu {
            reasons.push(ReasonCode {
                code: "gpu_requirements_unmet".into(),
                message: "no GPU meets VRAM/vendor/encoder requirements".into(),
            });
        }
    }

    // Filter 5: Power and thermal (not on battery unless allowed; not throttling < 70% max freq).
    let allow_batt = node.allow_on_battery || cfg.allow_on_battery_default;
    if ad.power.on_battery && !allow_batt {
        reasons.push(ReasonCode {
            code: "on_battery".into(),
            message: "node is on battery and battery contribution is disabled".into(),
        });
    }
    if ad.cpu.perf_percent_of_max > 0.0 && ad.cpu.perf_percent_of_max < MIN_PERF_PERCENT {
        reasons.push(ReasonCode {
            code: "thermal_throttling".into(),
            message: format!(
                "CPU perf {:.1}% < {:.1}% minimum",
                ad.cpu.perf_percent_of_max, MIN_PERF_PERCENT
            ),
        });
    }

    // Filter 6: Owner policy (active/fullscreen restricts tasks; Class C needs unlocked + consent).
    let owner_active = ad.owner.idle_secs < cfg.preemption_policy.start_idle_secs;
    if ad.owner.fullscreen && task.priority != TaskPriorityTier::Interactive {
        reasons.push(ReasonCode {
            code: "owner_fullscreen".into(),
            message: "owner has fullscreen application active".into(),
        });
    } else if owner_active
        && matches!(
            task.priority,
            TaskPriorityTier::Batch | TaskPriorityTier::Scavenger
        )
    {
        reasons.push(ReasonCode {
            code: "owner_active_batch_blocked".into(),
            message: "owner active; Batch/Scavenger tasks paused".into(),
        });
    }
    if task.class == TaskClass::C {
        if ad.owner.locked || !ad.owner.allow_stream_sessions || !task.policy.allow_stream {
            reasons.push(ReasonCode {
                code: "stream_consent_or_locked".into(),
                message: "Class C stream requires unlocked session and explicit stream consent"
                    .into(),
            });
        }
        if !ad.gpus.iter().any(|g| !g.encoders.is_empty()) {
            reasons.push(ReasonCode {
                code: "no_hw_encoder".into(),
                message: "Class C stream requires a hardware video encoder".into(),
            });
        }
    }

    // Filter 7: Network (RTT and bandwidth to origin above class minimums).
    if let Some(orig) = origin_ad {
        let (rtt_ms, bw_bps) = peer_link_stats(orig, &ad.node_id);
        if task.class == TaskClass::C {
            if rtt_ms >= STREAM_MAX_RTT_MS as f64 || bw_bps < STREAM_MIN_BANDWIDTH_BPS {
                reasons.push(ReasonCode {
                    code: "stream_network_below_min".into(),
                    message: format!(
                        "stream network requires RTT < 20ms & BW >= 30Mbps (got {:.1}ms, {} bps)",
                        rtt_ms, bw_bps
                    ),
                });
            }
        } else if task.resources.net_bps > 0 && bw_bps < task.resources.net_bps {
            reasons.push(ReasonCode {
                code: "network_bandwidth_insufficient".into(),
                message: format!("link {} bps < required {} bps", bw_bps, task.resources.net_bps),
            });
        }
    }

    // Filter 8: Security (not quarantined, sensitivity policy, allow/avoid lists).
    if ad.quarantined {
        reasons.push(ReasonCode {
            code: "quarantined".into(),
            message: "node is quarantined".into(),
        });
    }
    match task.policy.sensitivity {
        Sensitivity::LocalOnly => {
            if ad.node_id != task.origin_node_id {
                reasons.push(ReasonCode {
                    code: "sensitivity_local_only".into(),
                    message: "task sensitivity is LocalOnly".into(),
                });
            }
        }
        Sensitivity::RoomTrusted => {
            if let Some(orig) = origin_ad {
                if !orig.room_id.is_empty() && !ad.room_id.is_empty() && orig.room_id != ad.room_id
                {
                    reasons.push(ReasonCode {
                        code: "room_mismatch".into(),
                        message: "node is outside origin room for RoomTrusted task".into(),
                    });
                }
            }
        }
        Sensitivity::AnyMember => {}
    }
    if !task.policy.allow_remote && ad.node_id != task.origin_node_id {
        reasons.push(ReasonCode {
            code: "remote_disallowed".into(),
            message: "task policy forbids remote execution".into(),
        });
    }
    if task.policy.avoid_nodes.contains(&ad.node_id) {
        reasons.push(ReasonCode {
            code: "avoid_node".into(),
            message: "node is in task avoid_nodes list".into(),
        });
    }
    if !task.policy.require_nodes.is_empty() && !task.policy.require_nodes.contains(&ad.node_id) {
        reasons.push(ReasonCode {
            code: "not_in_require_nodes".into(),
            message: "node is not in task require_nodes list".into(),
        });
    }

    FilterOutcome {
        node_id: ad.node_id.clone(),
        eligible: reasons.is_empty(),
        rejection_reasons: reasons,
    }
}

/// Filter all nodes using all 8 §10.3 constraints.
pub fn filter_candidates<'a>(
    nodes: &'a [SchedulerNodeState],
    origin_ad: Option<&NodeAd>,
    task: &TaskSpec,
    ledger: &ResourceLedger,
    phi: Option<&PhiAccrualDetector>,
    now_ms: u64,
    cfg: &V2SchedulerConfig,
) -> (Vec<&'a SchedulerNodeState>, Vec<FilterOutcome>) {
    let mut eligible = Vec::new();
    let mut outcomes = Vec::with_capacity(nodes.len());
    for n in nodes {
        let o = filter_node(n, origin_ad, task, ledger, phi, now_ms, cfg);
        if o.eligible {
            eligible.push(n);
        }
        outcomes.push(o);
    }
    (eligible, outcomes)
}

/// Score eligible nodes per Section 10.4 and break near-ties with seeded
/// power-of-two-choices (`ChaCha8Rng::seed_from_u64(seed)`).
pub fn score_candidates(
    eligible: &[&SchedulerNodeState],
    origin_ad: Option<&NodeAd>,
    task: &TaskSpec,
    ledger: &ResourceLedger,
    now_ms: u64,
    seed: u64,
    cfg: &V2SchedulerConfig,
) -> Vec<ScoredCandidate> {
    if eligible.is_empty() {
        return Vec::new();
    }

    let weights = ScoreWeights::for_task(task.class, task.priority);
    let req = LedgerResources::from_request(&task.resources);

    // First pass: evaluate raw T_total for each node to normalize S_time across candidates.
    struct RawEval {
        idx: usize,
        tb: TimeBreakdown,
        s_locality: f32,
        s_balance: f32,
        s_owner: f32,
        s_reliability: f32,
        s_other: f32,
    }

    let mut evals = Vec::with_capacity(eligible.len());
    let mut min_total_ms = u64::MAX;

    for (idx, n) in eligible.iter().enumerate() {
        let ad = &n.ad;
        let (rtt_ms, bw_bps) = match origin_ad {
            Some(orig) if orig.node_id != ad.node_id => peer_link_stats(orig, &ad.node_id),
            _ => (0.0, 10_000_000_000),
        };

        let cached_input = !task.input_root.is_empty() && ad.cas_summary.might_contain_hex(&task.input_root);
        let total_input_bytes = cfg.input_size_bytes_default;
        let missing_bytes = if cached_input || task.input_root.is_empty() {
            0
        } else {
            total_input_bytes
        };
        let s_locality = if cached_input || task.input_root.is_empty() {
            1.0
        } else {
            0.0
        };

        let wait_ms = ledger
            .predicted_wait_ms(&ad.node_id, &req, now_ms)
            .unwrap_or(0);

        let util_after = post_placement_utilization(ad, ledger, &req, now_ms);
        let cost_in = NodeCostInput {
            wait_ms,
            missing_input_bytes: missing_bytes,
            expected_output_bytes: if ad.node_id == task.origin_node_id {
                0
            } else {
                cfg.output_size_bytes_default
            },
            ref_compute_ms: task.resources.wall_hint_ms.max(1),
            rtt_ms,
            bandwidth_bps: bw_bps,
            speed_factor: speed_for_class(ad, task.class),
            utilization_after: util_after,
        };
        let tb = evaluate_node_cost(&cost_in, &cfg.cost_model);
        min_total_ms = min_total_ms.min(tb.total_ms.max(1));

        let s_balance = compute_balance_score(ad, ledger, &req, now_ms);
        let penalty = owner_penalty_ms(ad, &cfg.cost_model) as f32;
        let max_pen = cfg.cost_model.owner_penalty_weight_ms.max(1.0) as f32;
        let s_owner = (1.0 - (penalty / max_pen)).clamp(0.0, 1.0);
        let s_reliability = if ad.reliability.is_finite() {
            ad.reliability.clamp(0.0, 1.0)
        } else {
            0.9
        };

        let s_other = match task.class {
            TaskClass::B => compute_llm_fit_score(ad, task, &req),
            TaskClass::C => compute_stream_latency_score(ad, rtt_ms, bw_bps),
            _ => compute_fit_packing_score(ad, ledger, &req, task.priority, now_ms),
        };

        evals.push(RawEval {
            idx,
            tb,
            s_locality,
            s_balance,
            s_owner,
            s_reliability,
            s_other,
        });
    }

    let mut scored: Vec<ScoredCandidate> = evals
        .into_iter()
        .map(|e| {
            let ad = &eligible[e.idx].ad;
            let s_time = ((min_total_ms as f64) / (e.tb.total_ms.max(1) as f64)).clamp(0.0, 1.0)
                as f32;
            let total_score = weights.w_time * s_time
                + weights.w_locality * e.s_locality
                + weights.w_balance * e.s_balance
                + weights.w_owner * e.s_owner
                + weights.w_reliability * e.s_reliability
                + weights.w_other * e.s_other;

            ScoredCandidate {
                node_id: ad.node_id.clone(),
                total_score,
                s_time,
                s_locality: e.s_locality,
                s_balance: e.s_balance,
                s_owner: e.s_owner,
                s_reliability: e.s_reliability,
                s_other: e.s_other,
                predicted: e.tb,
            }
        })
        .collect();

    // Sort descending by total_score, tie-break deterministically by node_id.
    scored.sort_by(|a, b| {
        b.total_score
            .partial_cmp(&a.total_score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.node_id.0.cmp(&b.node_id.0))
    });

    // Power-of-two-choices tie-break using seeded ChaCha8Rng when top candidates
    // are within `cfg.tie_epsilon`.
    if scored.len() >= 2 {
        let top_score = scored[0].total_score;
        let tied_len = scored
            .iter()
            .take_while(|c| (top_score - c.total_score).abs() <= cfg.tie_epsilon)
            .count();
        if tied_len >= 2 {
            let mut rng = ChaCha8Rng::seed_from_u64(seed);
            let i1 = rng.gen_range(0..tied_len);
            let mut i2 = rng.gen_range(0..tied_len);
            if i2 == i1 {
                i2 = (i1 + 1) % tied_len;
            }
            let winner = if scored[i1].total_score >= scored[i2].total_score {
                i1
            } else {
                i2
            };
            if winner != 0 {
                scored.swap(0, winner);
            }
        }
    }

    scored
}

/// Full Filter -> Score -> Reserve/Confirm (§10.5) coordinator placement pipeline.
///
/// `confirm_fn(node_id, task, reservation_id)` represents the worker's live
/// headroom & owner-policy re-check (late binding).
#[allow(clippy::too_many_arguments)]
pub fn place<F>(
    nodes: &[SchedulerNodeState],
    origin_ad: Option<&NodeAd>,
    task: &TaskSpec,
    ledger: &mut ResourceLedger,
    phi: Option<&PhiAccrualDetector>,
    now_ms: u64,
    seed: u64,
    cfg: &V2SchedulerConfig,
    mut confirm_fn: F,
) -> PlacementResult
where
    F: FnMut(&NodeId, &TaskSpec, u64) -> bool,
{
    ledger.expire_stale(now_ms);
    let (eligible, filter_outcomes) =
        filter_candidates(nodes, origin_ad, task, ledger, phi, now_ms, cfg);

    if eligible.is_empty() {
        let mut reasons: Vec<ReasonCode> = filter_outcomes
            .into_iter()
            .flat_map(|o| o.rejection_reasons)
            .take(6)
            .collect();
        if reasons.is_empty() {
            reasons.push(ReasonCode {
                code: "no_nodes".into(),
                message: "no candidate nodes available".into(),
            });
        }

        // Check if waiting on currently busy nodes is feasible.
        let req = LedgerResources::from_request(&task.resources);
        let earliest_wait = nodes
            .iter()
            .filter(|n| n.ad.online && n.ad.trusted && !n.ad.quarantined)
            .filter_map(|n| ledger.predicted_wait_ms(&n.ad.node_id, &req, now_ms))
            .min();

        if let Some(wait_ms) = earliest_wait {
            if task.policy.allow_queue {
                return PlacementResult::Wait {
                    estimated_start_ms: now_ms.saturating_add(wait_ms),
                    decision: Decision {
                        action: DecisionAction::Local,
                        targets: Vec::new(),
                        reasons,
                        predicted: TimeBreakdown {
                            wait_ms,
                            ..Default::default()
                        },
                        scores: Vec::new(),
                    },
                };
            }
        }

        return PlacementResult::Deny {
            decision: Decision {
                action: DecisionAction::Deny,
                targets: Vec::new(),
                reasons,
                predicted: TimeBreakdown::default(),
                scores: Vec::new(),
            },
        };
    }

    let ranked = score_candidates(&eligible, origin_ad, task, ledger, now_ms, seed, cfg);
    let score_pairs: Vec<(NodeId, f32)> = ranked
        .iter()
        .map(|s| (s.node_id.clone(), s.total_score))
        .collect();
    let req = LedgerResources::from_request(&task.resources);

    let take_k = cfg.confirm_top_k.max(1);
    for cand in ranked.iter().take(take_k) {
        if let Ok(res) = ledger.reserve(
            &cand.node_id,
            &task.task_id,
            req,
            now_ms,
            DEFAULT_RESERVATION_TTL_MS,
        ) {
            if confirm_fn(&cand.node_id, task, res.reservation_id) {
                let lease_id = format!("lease-{}-{}", task.task_id.0, res.reservation_id);
                let pred_finish = now_ms.saturating_add(cand.predicted.total_ms);
                if let Ok(lease) = ledger.confirm(
                    res.reservation_id,
                    lease_id,
                    now_ms,
                    DEFAULT_LEASE_TTL_MS,
                    pred_finish,
                ) {
                    let action = match task.class {
                        TaskClass::B => DecisionAction::Gateway,
                        TaskClass::C => DecisionAction::Stream,
                        TaskClass::A2 => DecisionAction::Chunk,
                        _ if cand.node_id == task.origin_node_id => DecisionAction::Local,
                        _ => DecisionAction::Remote,
                    };
                    return PlacementResult::Granted {
                        node_id: cand.node_id.clone(),
                        lease,
                        decision: Decision {
                            action,
                            targets: vec![cand.node_id.clone()],
                            reasons: vec![ReasonCode {
                                code: "placed_v2".into(),
                                message: format!(
                                    "placed on {} (score {:.3}, predicted {} ms)",
                                    cand.node_id, cand.total_score, cand.predicted.total_ms
                                ),
                            }],
                            predicted: cand.predicted.clone(),
                            scores: score_pairs,
                        },
                    };
                }
            }
            ledger.release_reservation(res.reservation_id);
        }
    }

    let wait_ms = ranked
        .first()
        .map(|c| c.predicted.wait_ms.max(1_000))
        .unwrap_or(2_000);
    PlacementResult::Wait {
        estimated_start_ms: now_ms.saturating_add(wait_ms),
        decision: Decision {
            action: DecisionAction::Local,
            targets: Vec::new(),
            reasons: vec![ReasonCode {
                code: "late_binding_rejected".into(),
                message: "top candidates rejected late-binding confirmation".into(),
            }],
            predicted: TimeBreakdown {
                wait_ms,
                ..Default::default()
            },
            scores: score_pairs,
        },
    }
}

fn post_placement_utilization(
    ad: &NodeAd,
    ledger: &ResourceLedger,
    req: &LedgerResources,
    now_ms: u64,
) -> f64 {
    let cap = ledger
        .usable_capacity(&ad.node_id)
        .unwrap_or_else(|| LedgerResources::from_node_ad_usable(ad));
    let committed = ledger
        .committed_resources(&ad.node_id, now_ms)
        .unwrap_or_default()
        .saturating_add(req);

    let cpu_u = if cap.cpu_millis > 0 {
        committed.cpu_millis as f64 / cap.cpu_millis as f64
    } else {
        0.0
    };
    let mem_u = if cap.mem_bytes > 0 {
        committed.mem_bytes as f64 / cap.mem_bytes as f64
    } else {
        0.0
    };
    cpu_u.max(mem_u).clamp(0.0, 1.5)
}

fn compute_balance_score(
    ad: &NodeAd,
    ledger: &ResourceLedger,
    req: &LedgerResources,
    now_ms: u64,
) -> f32 {
    let cap = ledger
        .usable_capacity(&ad.node_id)
        .unwrap_or_else(|| LedgerResources::from_node_ad_usable(ad));
    let committed = ledger
        .committed_resources(&ad.node_id, now_ms)
        .unwrap_or_default()
        .saturating_add(req);

    let mut dims = Vec::with_capacity(3);
    if cap.cpu_millis > 0 {
        dims.push((committed.cpu_millis as f32 / cap.cpu_millis as f32).clamp(0.0, 1.0));
    }
    if cap.mem_bytes > 0 {
        dims.push((committed.mem_bytes as f32 / cap.mem_bytes as f32).clamp(0.0, 1.0));
    }
    if cap.vram_bytes > 0 {
        dims.push((committed.vram_bytes as f32 / cap.vram_bytes as f32).clamp(0.0, 1.0));
    }
    if dims.len() < 2 {
        return 1.0;
    }
    let max_d = dims.iter().copied().fold(0.0f32, f32::max);
    let min_d = dims.iter().copied().fold(1.0f32, f32::min);
    (1.0 - (max_d - min_d)).clamp(0.0, 1.0)
}

fn compute_llm_fit_score(ad: &NodeAd, task: &TaskSpec, req: &LedgerResources) -> f32 {
    let needed = req.vram_bytes.max(
        task.platform
            .gpu
            .as_ref()
            .map(|g| g.min_vram_bytes)
            .unwrap_or(0),
    );
    let best_free = ad
        .gpus
        .iter()
        .map(|g| {
            g.vram_total_bytes
                .saturating_sub(g.vram_used_bytes)
                .saturating_sub(ad.reserves.reserve_vram_bytes)
        })
        .max()
        .unwrap_or(0);
    if best_free == 0 || best_free < needed {
        return 0.0;
    }
    if needed == 0 {
        return 0.5;
    }
    // Single-node tightest sufficient VRAM fit scores highest (fewest shards).
    (needed as f64 / best_free as f64).clamp(0.1, 1.0) as f32
}

fn compute_stream_latency_score(ad: &NodeAd, rtt_ms: f64, bw_bps: u64) -> f32 {
    let rtt_score = (1.0 - (rtt_ms / (STREAM_MAX_RTT_MS as f64))).clamp(0.0, 1.0) as f32;
    let bw_score = (bw_bps as f64 / 300_000_000.0).clamp(0.0, 1.0) as f32;
    let enc_score = if ad.gpus.iter().any(|g| !g.encoders.is_empty()) {
        1.0
    } else {
        0.0
    };
    (0.5 * rtt_score + 0.3 * bw_score + 0.2 * enc_score).clamp(0.0, 1.0)
}

fn compute_fit_packing_score(
    ad: &NodeAd,
    ledger: &ResourceLedger,
    req: &LedgerResources,
    priority: TaskPriorityTier,
    now_ms: u64,
) -> f32 {
    let cap = ledger
        .usable_capacity(&ad.node_id)
        .unwrap_or_else(|| LedgerResources::from_node_ad_usable(ad));
    let committed = ledger
        .committed_resources(&ad.node_id, now_ms)
        .unwrap_or_default()
        .saturating_add(req);
    let util = if cap.mem_bytes > 0 {
        (committed.mem_bytes as f32 / cap.mem_bytes as f32).clamp(0.0, 1.0)
    } else {
        0.5
    };
    // Best-fit packing for Batch/Scavenger; least-loaded for Interactive.
    if priority == TaskPriorityTier::Interactive {
        1.0 - util
    } else {
        util
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mesh_types::{
        Arch, Capability, CpuAd, DiskAd, GpuAd, LinkType, MemAd, NetAd, OwnerAd, PeerLinkStat,
        Reserves, TaskId,
    };

    const GIB: u64 = 1024 * 1024 * 1024;

    fn worker_ad(id: &str, rtt_ms: f32, bw_bps: u64, idle_secs: u64) -> NodeAd {
        NodeAd {
            node_id: NodeId(id.into()),
            room_id: "room-1".into(),
            os_build: 22631,
            arch: Arch::X86_64,
            cpu: CpuAd {
                logical_cores: 16,
                utility_percent: 10.0,
                perf_percent_of_max: 100.0,
            },
            mem: MemAd {
                total_bytes: 32 * GIB,
                available_bytes: 28 * GIB,
                commit_used_bytes: 4 * GIB,
                commit_limit_bytes: 36 * GIB,
            },
            gpus: vec![GpuAd {
                luid: "gpu0".into(),
                name: "NVIDIA RTX 4050".into(),
                vram_total_bytes: 16 * GIB,
                vram_used_bytes: GIB,
                engine_util_percent: 5.0,
                encoders: vec!["nvenc".into()],
                compute_capability: Some("8.9".into()),
            }],
            disk: DiskAd {
                cas_free_bytes: 100 * GIB,
                queue_length: 0.0,
            },
            net: NetAd {
                link_type: LinkType::Wired,
                wifi_band_ghz: None,
                peer_links: vec![PeerLinkStat {
                    peer_id: NodeId("origin".into()),
                    rtt_ms,
                    bandwidth_bps: bw_bps,
                }],
            },
            owner: OwnerAd {
                idle_secs,
                contribution_mode: ContributionMode::Always,
                allow_stream_sessions: true,
                ..Default::default()
            },
            capabilities: vec![Capability {
                name: "python".into(),
                version: "3.12".into(),
                hash: "h".into(),
            }],
            reserves: Reserves {
                cpu_busy_threshold_percent: 85.0,
                reserve_memory_bytes: 4 * GIB,
                reserve_vram_bytes: GIB,
                adaptive: true,
            },
            ts_mono: 10_000,
            online: true,
            trusted: true,
            reliability: 0.99,
            ..Default::default()
        }
    }

    #[test]
    fn place_filters_scores_and_reserves_late_binding() {
        let mut origin = worker_ad("origin", 0.0, 1_000_000_000, 0);
        origin.net.peer_links = vec![
            PeerLinkStat {
                peer_id: NodeId("fast-wired".into()),
                rtt_ms: 1.0,
                bandwidth_bps: 1_000_000_000,
            },
            PeerLinkStat {
                peer_id: NodeId("slow-wifi".into()),
                rtt_ms: 15.0,
                bandwidth_bps: 40_000_000,
            },
        ];

        let w_fast = worker_ad("fast-wired", 1.0, 1_000_000_000, 300);
        let w_slow = worker_ad("slow-wifi", 15.0, 40_000_000, 300);

        let mut ledger = ResourceLedger::new();
        ledger.upsert_from_ad(&w_fast);
        ledger.upsert_from_ad(&w_slow);

        let mut task = TaskSpec {
            task_id: TaskId("t1".into()),
            origin_node_id: NodeId("origin".into()),
            class: TaskClass::A1,
            priority: TaskPriorityTier::Normal,
            ..Default::default()
        };
        task.platform.runtimes_required = vec!["python".into()];
        task.resources.cpu_cores = 2.0;
        task.resources.mem_bytes = 2 * GIB;
        task.resources.wall_hint_ms = 20_000;
        task.policy.allow_remote = true;

        let nodes = vec![
            SchedulerNodeState::from_ad(w_slow),
            SchedulerNodeState::from_ad(w_fast),
        ];
        let cfg = V2SchedulerConfig::default();

        // If fast-wired rejects late binding, scheduler falls back to slow-wifi!
        let res = place(
            &nodes,
            Some(&origin),
            &task,
            &mut ledger,
            None,
            10_500,
            42,
            &cfg,
            |nid, _, _| nid != &NodeId("fast-wired".into()),
        );
        match res {
            PlacementResult::Granted { node_id, lease, .. } => {
                assert_eq!(node_id, NodeId("slow-wifi".into()));
                assert_eq!(lease.task_id, TaskId("t1".into()));
            }
            other => panic!("expected Granted fallback, got {other:?}"),
        }
    }

    #[test]
    fn filter_rejects_battery_throttling_and_stale_nodes() {
        let mut ledger = ResourceLedger::new();
        let mut ad = worker_ad("bad", 1.0, 1_000_000_000, 300);
        ad.power.on_battery = true;
        ad.cpu.perf_percent_of_max = 50.0;
        ad.ts_mono = 1_000; // stale at 10_000
        ledger.upsert_from_ad(&ad);

        let mut task = TaskSpec {
            task_id: TaskId("t1".into()),
            ..Default::default()
        };
        task.policy.allow_remote = true;

        let outcome = filter_node(
            &SchedulerNodeState::from_ad(ad),
            None,
            &task,
            &ledger,
            None,
            10_000,
            &V2SchedulerConfig::default(),
        );
        assert!(!outcome.eligible);
        let codes: Vec<&str> = outcome
            .rejection_reasons
            .iter()
            .map(|r| r.code.as_str())
            .collect();
        assert!(codes.contains(&"stale_ad"));
        assert!(codes.contains(&"on_battery"));
        assert!(codes.contains(&"thermal_throttling"));
    }
}
