//! Worker duty: accept other origins' work when this device has spare capacity.
//!
//! Owned by the agent-core workstream. The loop itself already exists in
//! `mesh_daemon::worker`; this module adds the donation-policy gate before the
//! loop is allowed to start, so a laptop on battery never begins polling for
//! someone else's renders.

use anyhow::Result;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use mesh_types::{DonationPolicy, NodeCapabilities};

use crate::config::AgentConfig;
use crate::identity::Identity;

/// Heartbeat/poll cadence the daemon worker runs at. Kept here so the agent's
/// log line and the daemon loop cannot disagree.
const HEARTBEAT_MS: u64 = 5_000;
const POLL_MS: u64 = 1_000;

/// Decide whether this device may donate right now.
///
/// Only measured values are consulted: `power`/`thermal` are `None` when the
/// platform could not report them, and absent data never blocks donation.
pub fn donation_gate(
    donation: &DonationPolicy,
    capabilities: &NodeCapabilities,
) -> std::result::Result<(), String> {
    if !donation.enabled {
        return Err("donation is disabled in the agent configuration".to_string());
    }
    if donation.max_concurrent_tasks == 0 {
        return Err("donation.max_concurrent_tasks is 0, so no remote work is accepted".to_string());
    }
    if let Some(power) = &capabilities.power {
        if power.on_battery {
            if !donation.allow_on_battery {
                return Err("on battery and donation.allow_on_battery is false".to_string());
            }
            if power.battery_percent.unwrap_or(100.0) < donation.min_battery_percent {
                return Err(format!(
                    "battery is below the {}% donation floor",
                    donation.min_battery_percent
                ));
            }
        }
    }
    if let Some(thermal) = &capabilities.thermal {
        if thermal.throttled && !donation.allow_when_throttled {
            return Err("CPU/GPU is throttling and donation.allow_when_throttled is false".to_string());
        }
        if let Some(max_temp) = thermal.max_temp_c {
            if max_temp > donation.max_thermal_c {
                return Err(format!(
                    "{max_temp:.1} C is above the {} C donation limit",
                    donation.max_thermal_c
                ));
            }
        }
    }
    Ok(())
}

/// True while this device is online but not taking work. The coordinator is
/// told, so that nothing is given to it.
pub static RESTING: AtomicBool = AtomicBool::new(false);

pub async fn start(
    config: Arc<AgentConfig>,
    identity: Arc<Identity>,
    capabilities: Arc<tokio::sync::RwLock<NodeCapabilities>>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    let Some(base) = config.coordinator_url.clone() else {
        tracing::info!("no coordinator configured; worker duty disabled");
        return Ok(());
    };
    if !config.accept_remote_work || !config.donation.enabled || config.donation.max_concurrent_tasks == 0 {
        tracing::info!("remote work disabled by configuration; worker duty disabled");
        return Ok(());
    }

    let mut last_reason: Option<String> = None;
    RESTING.store(true, Ordering::Relaxed);
    loop {
        let snapshot = capabilities.read().await.clone();
        match donation_gate(&config.donation, &snapshot) {
            Ok(()) => {
                RESTING.store(false, Ordering::Relaxed);
                break;
            }
            Err(reason) => {
                // This is why a machine that looks online in the dashboard can
                // accept no work: it is registered, but this gate stops it from
                // ever polling. Report it at `info` the first time and then only
                // when the reason changes, so the cause is visible in logs.
                if last_reason.as_deref() != Some(reason.as_str()) {
                    tracing::info!(
                        reason = %reason,
                        "worker duty waiting on the donation gate; this device will not accept remote work"
                    );
                    last_reason = Some(reason);
                }
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => {}
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    return Ok(());
                }
            }
        }
        if *shutdown.borrow() {
            return Ok(());
        }
    }

    let mut agent = mesh_daemon::worker::AgentConfig::new(base, config.display_name.clone());
    agent.node_id = Some(identity.node_id.clone());
    agent.heartbeat_ms = HEARTBEAT_MS;
    agent.poll_ms = POLL_MS;
    agent.max_jobs = config.donation.max_concurrent_tasks as usize;

    tracing::info!(
        node = %identity.node_id,
        max_concurrent = config.donation.max_concurrent_tasks,
        "worker duty starting"
    );
    mesh_daemon::worker::start_agent(agent, shutdown).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mesh_types::{PowerState, ThermalState};

    fn caps() -> NodeCapabilities {
        NodeCapabilities::default()
    }

    #[test]
    fn donation_disabled_is_a_reason_not_a_panic() {
        let donation = DonationPolicy {
            enabled: false,
            ..DonationPolicy::default()
        };
        let reason = donation_gate(&donation, &caps()).unwrap_err();
        assert!(reason.contains("disabled"), "{reason}");
    }

    #[test]
    fn unknown_power_state_does_not_block_donation() {
        let caps = caps();
        assert!(caps.power.is_none());
        assert!(donation_gate(&DonationPolicy::default(), &caps).is_ok());
    }

    #[test]
    fn battery_blocks_donation_unless_allowed() {
        let mut caps = caps();
        caps.power = Some(PowerState {
            on_battery: true,
            battery_percent: Some(80.0),
            ..Default::default()
        });
        let strict = DonationPolicy {
            allow_on_battery: false,
            ..DonationPolicy::default()
        };
        assert!(donation_gate(&strict, &caps).is_err());

        let permissive = DonationPolicy {
            allow_on_battery: true,
            min_battery_percent: 60.0,
            ..DonationPolicy::default()
        };
        assert!(donation_gate(&permissive, &caps).is_ok());

        caps.power = Some(PowerState {
            on_battery: true,
            battery_percent: Some(20.0),
            ..Default::default()
        });
        assert!(donation_gate(&permissive, &caps).is_err());
    }

    #[test]
    fn throttling_blocks_donation_unless_allowed() {
        let mut caps = caps();
        caps.thermal = Some(ThermalState {
            throttled: true,
            max_temp_c: Some(70.0),
            ..Default::default()
        });
        assert!(donation_gate(&DonationPolicy::default(), &caps).is_err());

        let permissive = DonationPolicy {
            allow_when_throttled: true,
            ..DonationPolicy::default()
        };
        assert!(donation_gate(&permissive, &caps).is_ok());
    }
}
