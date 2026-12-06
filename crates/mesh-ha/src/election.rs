//! Coordinator placement & election (Section 15.2).
//!
//! Prefers stable, wired, AC-powered, idle nodes and avoids electing an
//! overloaded initiator laptop (which is often under pressure and on Wi-Fi/battery).

use mesh_types::{LinkType, NodeAd, NodeId};
use serde::{Deserialize, Serialize};

/// Configurable scoring weights for coordinator election.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ElectionPolicy {
    pub wired_bonus: f64,
    pub wifi5_bonus: f64,
    pub ac_power_bonus: f64,
    pub battery_penalty: f64,
    pub idle_max_bonus: f64,
    pub initiator_penalty: f64,
    pub overload_cpu_threshold: f32,
    pub overload_penalty: f64,
}

impl Default for ElectionPolicy {
    fn default() -> Self {
        Self {
            wired_bonus: 35.0,
            wifi5_bonus: 12.0,
            ac_power_bonus: 25.0,
            battery_penalty: 40.0,
            idle_max_bonus: 20.0,
            initiator_penalty: 25.0,
            overload_cpu_threshold: 65.0,
            overload_penalty: 35.0,
        }
    }
}

/// Election score & rationale for one candidate node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ElectionCandidateScore {
    pub node_id: NodeId,
    pub score: f64,
    pub reasons: Vec<String>,
}

/// Result of running coordinator election across current cluster advertisements.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ElectionResult {
    pub elected: NodeId,
    pub ranked: Vec<ElectionCandidateScore>,
}

/// Score a single node for coordinator eligibility & suitability.
/// Returns `None` if the node is ineligible (offline, untrusted, or quarantined).
pub fn score_coordinator_candidate(
    ad: &NodeAd,
    initiator_id: Option<&NodeId>,
    policy: &ElectionPolicy,
) -> Option<ElectionCandidateScore> {
    if !ad.online || !ad.trusted || ad.quarantined {
        return None;
    }

    let mut score = 0.0f64;
    let mut reasons = Vec::new();

    // 1. Network stability (wired strongly preferred)
    match ad.net.link_type {
        LinkType::Wired => {
            score += policy.wired_bonus;
            reasons.push("wired link".into());
        }
        LinkType::Wifi5Ghz => {
            score += policy.wifi5_bonus;
            reasons.push("5GHz Wi-Fi".into());
        }
        LinkType::Wifi24Ghz | LinkType::Unknown => {
            reasons.push("slow/unknown link".into());
        }
    }

    // 2. Power source (AC-powered strongly preferred)
    if !ad.power.on_battery {
        score += policy.ac_power_bonus;
        reasons.push("AC powered".into());
    } else {
        score -= policy.battery_penalty;
        reasons.push("on battery (penalized)".into());
    }

    // 3. Stability / owner idleness (up to 10 minutes idle -> full bonus)
    let idle_frac = (ad.owner.idle_secs as f64 / 600.0).clamp(0.0, 1.0);
    score += policy.idle_max_bonus * idle_frac;
    if ad.owner.idle_secs >= 60 {
        reasons.push(format!("idle {}s", ad.owner.idle_secs));
    }

    // 4. Reliability & CPU/RAM headroom
    let rel = if ad.reliability.is_finite() {
        ad.reliability.clamp(0.0, 1.0) as f64
    } else {
        0.5
    };
    score += 15.0 * rel;

    let cpu_free = (100.0 - ad.cpu.utility_percent.clamp(0.0, 100.0)) / 100.0;
    score += 10.0 * (cpu_free as f64);

    if ad.cpu.utility_percent >= policy.overload_cpu_threshold {
        score -= policy.overload_penalty;
        reasons.push(format!(
            "overloaded CPU {:.0}%",
            ad.cpu.utility_percent
        ));
    }

    // 5. Avoid initiator laptop when alternatives exist
    if initiator_id == Some(&ad.node_id) {
        score -= policy.initiator_penalty;
        reasons.push("initiator node penalized".into());
    }

    Some(ElectionCandidateScore {
        node_id: ad.node_id.clone(),
        score,
        reasons,
    })
}

/// Elect the best coordinator node deterministically.
pub fn elect_coordinator(
    candidates: &[NodeAd],
    initiator_id: Option<&NodeId>,
    policy: &ElectionPolicy,
) -> Option<ElectionResult> {
    let mut ranked: Vec<ElectionCandidateScore> = candidates
        .iter()
        .filter_map(|ad| score_coordinator_candidate(ad, initiator_id, policy))
        .collect();

    if ranked.is_empty() {
        return None;
    }

    ranked.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.node_id.0.cmp(&b.node_id.0))
    });

    let elected = ranked[0].node_id.clone();
    Some(ElectionResult { elected, ranked })
}

#[cfg(test)]
mod tests {
    use super::*;
    use mesh_types::{CpuAd, NetAd, OwnerAd, PowerAd};

    fn make_ad(id: &str, link: LinkType, on_battery: bool, idle_secs: u64, cpu_util: f32) -> NodeAd {
        NodeAd {
            node_id: NodeId(id.into()),
            cpu: CpuAd {
                logical_cores: 8,
                utility_percent: cpu_util,
                perf_percent_of_max: 100.0,
            },
            net: NetAd {
                link_type: link,
                ..Default::default()
            },
            power: PowerAd {
                on_battery,
                plan: "balanced".into(),
            },
            owner: OwnerAd {
                idle_secs,
                ..Default::default()
            },
            online: true,
            trusted: true,
            quarantined: false,
            reliability: 0.99,
            ..Default::default()
        }
    }

    #[test]
    fn election_prefers_wired_ac_idle_node_over_overloaded_initiator_laptop() {
        let initiator_laptop = make_ad("laptop-init", LinkType::Wifi5Ghz, true, 0, 88.0);
        let spare_wifi = make_ad("wifi-spare", LinkType::Wifi5Ghz, false, 120, 20.0);
        let desktop_wired = make_ad("desktop-wired", LinkType::Wired, false, 600, 5.0);

        let res = elect_coordinator(
            &[initiator_laptop, spare_wifi, desktop_wired],
            Some(&NodeId("laptop-init".into())),
            &ElectionPolicy::default(),
        )
        .expect("should elect");

        assert_eq!(res.elected, NodeId("desktop-wired".into()));
        assert_eq!(res.ranked.last().unwrap().node_id, NodeId("laptop-init".into()));
    }
}
