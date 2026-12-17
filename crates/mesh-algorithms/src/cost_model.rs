//! Section 8.3 & 8.4 Cost Model and Anti-Thrash Rules.
//!
//! Pure, deterministic functions with zero I/O, zero clock syscalls, and no
//! `unwrap`/`expect` outside unit tests.

use mesh_types::{
    DecisionSettings, NodeAd, PeerLinkStat, TaskClass, TaskSpec, TimeBreakdown,
};
use serde::{Deserialize, Serialize};

/// Default contention coefficient (`gamma` in Section 8.3).
pub const DEFAULT_GAMMA: f64 = 0.5;

/// Default minimum residency (ms) before re-migration (Section 8.4).
pub const DEFAULT_MIN_RESIDENCY_MS: u64 = 30_000;

/// Maximum migrations allowed per task (Section 8.4).
pub const DEFAULT_MAX_MIGRATIONS: u32 = 2;

/// Default heartbeat interval (ms) for staleness checks.
pub const DEFAULT_HEARTBEAT_INTERVAL_MS: u64 = 2_000;

/// Default number of missed heartbeats before an ad is considered stale.
pub const DEFAULT_STALE_HEARTBEATS: u64 = 3;

/// Conservative fallback link bandwidth when no peer probe exists (50 Mbit/s).
pub const FALLBACK_LINK_BPS: u64 = 50_000_000;

/// Conservative fallback RTT (ms) when no peer probe exists.
pub const FALLBACK_RTT_MS: f64 = 10.0;

/// Configuration parameters for the v2 cost model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostModelConfig {
    pub gamma: f64,
    pub gain_min_ms: u64,
    pub gain_min_fraction: f64,
    pub short_task_cutoff_ms: u64,
    pub min_residency_ms: u64,
    pub max_migrations: u32,
    pub heartbeat_interval_ms: u64,
    pub stale_heartbeats: u64,
    pub owner_penalty_weight_ms: f64,
}

impl Default for CostModelConfig {
    fn default() -> Self {
        let ds = DecisionSettings::default();
        Self {
            gamma: DEFAULT_GAMMA,
            gain_min_ms: ds.gain_min_seconds * 1_000,
            gain_min_fraction: ds.gain_min_fraction as f64,
            short_task_cutoff_ms: ds.short_task_cutoff_s * 1_000,
            min_residency_ms: DEFAULT_MIN_RESIDENCY_MS,
            max_migrations: DEFAULT_MAX_MIGRATIONS,
            heartbeat_interval_ms: DEFAULT_HEARTBEAT_INTERVAL_MS,
            stale_heartbeats: DEFAULT_STALE_HEARTBEATS,
            owner_penalty_weight_ms: 10_000.0,
        }
    }
}

/// Inputs describing a transfer & queue situation for a candidate node.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeCostInput {
    pub wait_ms: u64,
    pub missing_input_bytes: u64,
    pub expected_output_bytes: u64,
    pub ref_compute_ms: u64,
    pub rtt_ms: f64,
    pub bandwidth_bps: u64,
    pub speed_factor: f64,
    pub utilization_after: f64,
}

/// Result of evaluating local vs remote cost under Section 8.4 rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OffloadChoice {
    /// Run locally (fits headroom and either short-task or remote gain insufficient).
    RunLocal {
        local_total_ms: u64,
        reason: String,
    },
    /// Offload to the best feasible remote candidate.
    RunRemote {
        remote_total_ms: u64,
        local_total_ms: Option<u64>,
        reason: String,
    },
    /// Local cannot fit headroom and no remote candidate is feasible.
    Infeasible {
        reason: String,
    },
}

/// Anti-thrash residency & migration tracking per task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationState {
    pub placed_at_ms: u64,
    pub migrations: u32,
}

/// Check whether a peer `NodeAd` is stale (> 3 heartbeats old).
pub fn is_ad_stale(
    ad: &NodeAd,
    now_ms: u64,
    heartbeat_interval_ms: u64,
    stale_heartbeats: u64,
) -> bool {
    let max_age_ms = heartbeat_interval_ms.saturating_mul(stale_heartbeats);
    now_ms.saturating_sub(ad.ts_mono) > max_age_ms
}

/// Extract `(rtt_ms, bandwidth_bps)` from `src` to `dst` via peer links, with
/// link-type-aware conservative fallbacks when no direct probe exists.
pub fn peer_link_stats(src: &NodeAd, dst_id: &mesh_types::NodeId) -> (f64, u64) {
    if let Some(PeerLinkStat { rtt_ms, bandwidth_bps, .. }) = src
        .net
        .peer_links
        .iter()
        .find(|p| &p.peer_id == dst_id)
    {
        let rtt = if rtt_ms.is_finite() && *rtt_ms >= 0.0 {
            *rtt_ms as f64
        } else {
            FALLBACK_RTT_MS
        };
        let bw = if *bandwidth_bps > 0 {
            *bandwidth_bps
        } else {
            FALLBACK_LINK_BPS
        };
        return (rtt, bw);
    }

    match src.net.link_type {
        mesh_types::LinkType::Wired => (1.5, 1_000_000_000),
        mesh_types::LinkType::Wifi5Ghz => (6.0, 200_000_000),
        mesh_types::LinkType::Wifi24Ghz => (15.0, 40_000_000),
        mesh_types::LinkType::Unknown => (FALLBACK_RTT_MS, FALLBACK_LINK_BPS),
    }
}

/// Get the calibrated node speed factor for a given task class.
pub fn speed_for_class(ad: &NodeAd, class: TaskClass) -> f64 {
    let raw = match class {
        TaskClass::A1 => ad.speed.a1,
        TaskClass::A2 => ad.speed.a2,
        TaskClass::B => ad.speed.b,
        TaskClass::C => ad.speed.c,
        TaskClass::D => ad.speed.a1,
    };
    if raw.is_finite() && raw > 0.01 {
        raw as f64
    } else {
        1.0
    }
}

/// Online speed calibration (Section 8.3):
/// `speed <- 0.8 * speed + 0.2 * (ref_time / actual_time)`.
pub fn calibrate_speed(prev_speed: f32, ref_time_ms: u64, actual_time_ms: u64) -> f32 {
    let prev = if prev_speed.is_finite() && prev_speed > 0.0 {
        prev_speed as f64
    } else {
        1.0
    };
    if ref_time_ms == 0 || actual_time_ms == 0 {
        return prev.clamp(0.05, 20.0) as f32;
    }
    let ratio = (ref_time_ms as f64 / actual_time_ms as f64).clamp(0.05, 20.0);
    let next = 0.8 * prev + 0.2 * ratio;
    next.clamp(0.05, 20.0) as f32
}

/// Compute `T_stage`, `T_compute`, `T_return`, `T_wait`, and `T_total` in ms
/// using exact Section 8.3 equations.
pub fn evaluate_node_cost(input: &NodeCostInput, cfg: &CostModelConfig) -> TimeBreakdown {
    let bw_bps = input.bandwidth_bps.max(1_000_000) as f64;
    let bytes_per_ms = (bw_bps / 8.0) / 1_000.0;

    let stage_transfer_ms = if input.missing_input_bytes == 0 {
        0.0
    } else {
        (input.missing_input_bytes as f64) / bytes_per_ms
    };
    let stage_ms = (stage_transfer_ms + 2.0 * input.rtt_ms.max(0.0)).round() as u64;

    let speed = if input.speed_factor.is_finite() && input.speed_factor > 0.01 {
        input.speed_factor
    } else {
        1.0
    };
    let util_after = input.utilization_after.clamp(0.0, 2.0);
    let compute_f =
        ((input.ref_compute_ms as f64) / speed) * (1.0 + cfg.gamma.max(0.0) * util_after);
    let compute_ms = compute_f.round().max(1.0) as u64;

    let return_ms = if input.expected_output_bytes == 0 {
        0
    } else {
        ((input.expected_output_bytes as f64) / bytes_per_ms).round() as u64
    };

    let total_ms = input
        .wait_ms
        .saturating_add(stage_ms)
        .saturating_add(compute_ms)
        .saturating_add(return_ms);

    TimeBreakdown {
        wait_ms: input.wait_ms,
        stage_ms,
        compute_ms,
        return_ms,
        total_ms,
        local_total_ms: None,
    }
}

/// Hard headroom check for a node after applying its `Reserves`.
pub fn fits_local_headroom(ad: &NodeAd, task: &TaskSpec) -> bool {
    if !ad.online {
        return false;
    }

    // Memory & commit headroom after reserves
    let mem_free = ad
        .mem
        .available_bytes
        .saturating_sub(ad.reserves.reserve_memory_bytes);
    if task.resources.mem_bytes > mem_free {
        return false;
    }
    if ad.mem.commit_limit_bytes > 0 {
        let commit_free = ad
            .mem
            .commit_limit_bytes
            .saturating_sub(ad.mem.commit_used_bytes);
        if task.resources.commit_bytes > commit_free {
            return false;
        }
    }

    // CPU headroom: keep busy threshold free
    let busy_cap = ad.reserves.cpu_busy_threshold_percent.clamp(10.0, 100.0);
    let usable_pct = (busy_cap - ad.cpu.utility_percent.clamp(0.0, 100.0)).max(0.0);
    let avail_cores = (ad.cpu.logical_cores as f32) * (usable_pct / 100.0);
    if task.resources.cpu_cores > avail_cores + 1e-4 {
        return false;
    }

    // VRAM headroom if VRAM requested
    if task.resources.vram_bytes > 0 {
        let best_vram_free = ad
            .gpus
            .iter()
            .map(|g| {
                g.vram_total_bytes
                    .saturating_sub(g.vram_used_bytes)
                    .saturating_sub(ad.reserves.reserve_vram_bytes)
            })
            .max()
            .unwrap_or(0);
        if task.resources.vram_bytes > best_vram_free {
            return false;
        }
    }

    // Disk staging headroom
    task.resources.disk_bytes <= ad.disk.cas_free_bytes
}

/// Compute `owner_penalty` in milliseconds (0 when owner is idle >= 60 s).
pub fn owner_penalty_ms(ad: &NodeAd, cfg: &CostModelConfig) -> u64 {
    if ad.owner.idle_secs >= 60 {
        return 0;
    }
    let ui_impact = if ad.owner.fullscreen {
        1.0
    } else if ad.owner.locked {
        0.1
    } else {
        // Active user at keyboard/mouse
        0.5 + 0.5 * (1.0 - (ad.owner.idle_secs as f64 / 60.0)).clamp(0.0, 1.0)
    };
    (cfg.owner_penalty_weight_ms * ui_impact).round().max(0.0) as u64
}

/// Apply Section 8.4 Hard rule, Short-task cutoff (< 5 s), and Soft gain rule
/// (`T_local + owner_penalty - T_remote_best >= max(3 s, 0.2 * T_local)`).
pub fn choose_local_or_remote(
    local_ad: &NodeAd,
    task: &TaskSpec,
    local_wait_ms: u64,
    best_remote_total_ms: Option<u64>,
    cfg: &CostModelConfig,
) -> OffloadChoice {
    let ref_ms = task.resources.wall_hint_ms.max(1);
    let local_fits = fits_local_headroom(local_ad, task);

    if !local_fits {
        return match best_remote_total_ms {
            Some(remote_ms) => OffloadChoice::RunRemote {
                remote_total_ms: remote_ms,
                local_total_ms: None,
                reason: "local headroom insufficient after reserves; offloading to remote"
                    .to_string(),
            },
            None => OffloadChoice::Infeasible {
                reason: "local headroom insufficient and no feasible remote candidate".to_string(),
            },
        };
    }

    let util_after_local = local_utilization_after(local_ad, task);
    let local_input = NodeCostInput {
        wait_ms: local_wait_ms,
        missing_input_bytes: 0,
        expected_output_bytes: 0,
        ref_compute_ms: ref_ms,
        rtt_ms: 0.0,
        bandwidth_bps: 10_000_000_000,
        speed_factor: speed_for_class(local_ad, task.class),
        utilization_after: util_after_local,
    };
    let local_tb = evaluate_node_cost(&local_input, cfg);
    let t_local = local_tb.total_ms;

    // Short-task cutoff: under 5 s and local is feasible -> run locally.
    if t_local < cfg.short_task_cutoff_ms {
        return OffloadChoice::RunLocal {
            local_total_ms: t_local,
            reason: format!(
                "short-task cutoff ({} ms < {} ms)",
                t_local, cfg.short_task_cutoff_ms
            ),
        };
    }

    let Some(t_remote) = best_remote_total_ms else {
        return OffloadChoice::RunLocal {
            local_total_ms: t_local,
            reason: "no feasible remote worker; running locally".to_string(),
        };
    };

    let penalty = owner_penalty_ms(local_ad, cfg);
    let effective_local = t_local.saturating_add(penalty);
    let min_gain = cfg
        .gain_min_ms
        .max(((t_local as f64) * cfg.gain_min_fraction).round() as u64);

    if effective_local >= t_remote.saturating_add(min_gain) {
        let gain = effective_local - t_remote;
        OffloadChoice::RunRemote {
            remote_total_ms: t_remote,
            local_total_ms: Some(t_local),
            reason: format!(
                "remote gain {} ms (local {} + owner_penalty {} - remote {}) >= threshold {} ms",
                gain, t_local, penalty, t_remote, min_gain
            ),
        }
    } else {
        OffloadChoice::RunLocal {
            local_total_ms: t_local,
            reason: format!(
                "remote gain insufficient (effective local {} ms vs remote {} ms, need {} ms gain)",
                effective_local, t_remote, min_gain
            ),
        }
    }
}

/// Check anti-thrash hysteresis before migrating a task (Section 8.4).
pub fn can_migrate(state: &MigrationState, now_ms: u64, cfg: &CostModelConfig) -> bool {
    if state.migrations >= cfg.max_migrations {
        return false;
    }
    now_ms.saturating_sub(state.placed_at_ms) >= cfg.min_residency_ms
}

/// Double requested memory on OOM retry (Section 8.4).
pub fn oom_doubled_memory(current_mem_bytes: u64) -> u64 {
    current_mem_bytes.saturating_mul(2)
}

/// Section 8.5 Restart-vs-Continue test for Freeze-Decide-Resume.
///
/// Restarts remotely if commit usage >= 95% of limit OR
/// `T_remote_total + restart_penalty < (1 - progress) * T_compute_local * pressure_factor`.
pub fn should_restart_remotely(
    commit_used_bytes: u64,
    commit_limit_bytes: u64,
    progress: f64,
    t_compute_local_ms: u64,
    pressure_factor: f64,
    t_remote_total_ms: u64,
    restart_penalty_ms: u64,
) -> bool {
    if commit_limit_bytes > 0 {
        let commit_ratio = (commit_used_bytes as f64) / (commit_limit_bytes as f64);
        if commit_ratio >= 0.95 {
            return true;
        }
    }
    let clamped_progress = progress.clamp(0.0, 1.0);
    let t_local_remaining =
        (1.0 - clamped_progress) * (t_compute_local_ms as f64) * pressure_factor.max(1.0);
    ((t_remote_total_ms.saturating_add(restart_penalty_ms)) as f64) < t_local_remaining
}

pub(crate) fn local_utilization_after(ad: &NodeAd, task: &TaskSpec) -> f64 {
    let cores = (ad.cpu.logical_cores as f64).max(1.0);
    let current_cpu = (ad.cpu.utility_percent as f64 / 100.0).clamp(0.0, 1.0);
    let added_cpu = (task.resources.cpu_cores as f64) / cores;
    let cpu_after = (current_cpu + added_cpu).clamp(0.0, 1.5);

    let mem_after = if ad.mem.total_bytes > 0 {
        let used = ad.mem.total_bytes.saturating_sub(ad.mem.available_bytes);
        ((used.saturating_add(task.resources.mem_bytes)) as f64) / (ad.mem.total_bytes as f64)
    } else {
        0.0
    };
    cpu_after.max(mem_after.clamp(0.0, 1.5))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mesh_types::{CpuAd, MemAd, NetAd, NodeId, OwnerAd, Reserves, TaskId};

    const GIB: u64 = 1024 * 1024 * 1024;

    fn sample_ad(id: &str, idle_secs: u64) -> NodeAd {
        NodeAd {
            node_id: NodeId(id.into()),
            cpu: CpuAd {
                logical_cores: 8,
                utility_percent: 20.0,
                perf_percent_of_max: 100.0,
            },
            mem: MemAd {
                total_bytes: 16 * GIB,
                available_bytes: 14 * GIB,
                commit_used_bytes: 2 * GIB,
                commit_limit_bytes: 20 * GIB,
            },
            net: NetAd::default(),
            owner: OwnerAd {
                idle_secs,
                ..Default::default()
            },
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

    fn sample_task(wall_ms: u64, mem_gb: u64) -> TaskSpec {
        let mut t = TaskSpec {
            task_id: TaskId("t1".into()),
            ..Default::default()
        };
        t.resources.cpu_cores = 2.0;
        t.resources.mem_bytes = mem_gb * GIB;
        t.resources.wall_hint_ms = wall_ms;
        t
    }

    #[test]
    fn short_task_cutoff_keeps_under_5s_local() {
        let cfg = CostModelConfig::default();
        let ad = sample_ad("local", 120);
        let task = sample_task(3_000, 1);
        let choice = choose_local_or_remote(&ad, &task, 0, Some(500), &cfg);
        assert!(matches!(choice, OffloadChoice::RunLocal { .. }));
    }

    #[test]
    fn hard_headroom_forces_remote_when_local_cannot_fit() {
        let cfg = CostModelConfig::default();
        let ad = sample_ad("local", 120);
        // Available 14 GiB - 4 GiB reserve = 10 GiB free; request 12 GiB.
        let task = sample_task(20_000, 12);
        let choice = choose_local_or_remote(&ad, &task, 0, Some(15_000), &cfg);
        assert!(matches!(choice, OffloadChoice::RunRemote { .. }));
    }

    #[test]
    fn soft_gain_rule_requires_max_3s_or_20_percent() {
        let cfg = CostModelConfig::default();
        let ad = sample_ad("local", 120);
        let task = sample_task(30_000, 1);
        // Local total ~ 30_000 * (1 + 0.5 * ~0.45) ~ 36_750 ms; 20% ~ 7_350 ms.
        // Remote 34_000 ms is only ~2.75 s faster -> RunLocal.
        let choice_small = choose_local_or_remote(&ad, &task, 0, Some(34_000), &cfg);
        assert!(matches!(choice_small, OffloadChoice::RunLocal { .. }));

        // Remote 15_000 ms is > 20% faster -> RunRemote.
        let choice_big = choose_local_or_remote(&ad, &task, 0, Some(15_000), &cfg);
        assert!(matches!(choice_big, OffloadChoice::RunRemote { .. }));
    }

    #[test]
    fn hysteresis_and_staleness_guards() {
        let cfg = CostModelConfig::default();
        let state = MigrationState {
            placed_at_ms: 10_000,
            migrations: 1,
        };
        assert!(!can_migrate(&state, 35_000, &cfg)); // < 30 s
        assert!(can_migrate(&state, 40_000, &cfg)); // >= 30 s
        let capped = MigrationState {
            placed_at_ms: 0,
            migrations: 2,
        };
        assert!(!can_migrate(&capped, 100_000, &cfg)); // max 2 migrations

        let ad = sample_ad("peer", 0); // ts_mono = 10_000
        assert!(!is_ad_stale(&ad, 16_000, 2_000, 3));
        assert!(is_ad_stale(&ad, 16_001, 2_000, 3));
    }

    #[test]
    fn speed_calibration_converges() {
        let s1 = calibrate_speed(1.0, 10_000, 5_000); // 2x faster
        assert!((s1 - 1.2).abs() < 1e-4);
        assert_eq!(oom_doubled_memory(4 * GIB), 8 * GIB);
    }
}
