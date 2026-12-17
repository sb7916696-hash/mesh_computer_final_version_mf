//! Battery and power-source readings.
//!
//! Every platform is read through the mechanism the operating system itself
//! exposes. If that mechanism is absent (a desktop with no battery, a container
//! with no `/sys/class/power_supply`, a locked-down CIM service) the answer is
//! `None`; the agent never invents a charge level.

use mesh_types::PowerState;

/// Read the current power state, or `None` when it cannot be measured.
pub fn sample() -> Option<PowerState> {
    platform::sample()
}

// ---------------------------------------------------------------------------
// Windows
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod platform {
    use super::*;

    /// `powershell` is allowed this long before the child is killed. A hung
    /// WMI call must not stall the agent's telemetry refresh.
    const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(4);

    /// One PowerShell invocation reads both classes so the values describe the
    /// same instant:
    ///
    /// * `Win32_Battery` gives the charge percentage, the coarse status code
    ///   and the ACPI runtime estimate.
    /// * `root/wmi:BatteryStatus` gives the precise online/charging/discharging
    ///   flags and a capacity/discharge-rate pair, which is the only remaining
    ///   time source on machines whose ACPI estimate reads "unknown".
    const SCRIPT: &str = r#"
$ErrorActionPreference = 'SilentlyContinue'
$battery = @(Get-CimInstance -ClassName Win32_Battery)
$status = @(Get-CimInstance -Namespace root/wmi -ClassName BatteryStatus)
[pscustomobject]@{
  battery = @($battery | ForEach-Object {
    [pscustomobject]@{
      EstimatedChargeRemaining = $_.EstimatedChargeRemaining
      BatteryStatus            = $_.BatteryStatus
      EstimatedRunTime         = $_.EstimatedRunTime
    }
  })
  wmi = @($status | ForEach-Object {
    [pscustomobject]@{
      PowerOnline       = $_.PowerOnline
      Charging          = $_.Charging
      Discharging       = $_.Discharging
      RemainingCapacity = $_.RemainingCapacity
      DischargeRate     = $_.DischargeRate
    }
  })
} | ConvertTo-Json -Depth 4 -Compress
"#;

    pub fn sample() -> Option<PowerState> {
        let output = crate::output_with_timeout(
            "powershell",
            &["-NoProfile", "-NonInteractive", "-Command", SCRIPT],
            TIMEOUT,
        )?;

        if !output.status.success() {
            tracing::debug!(target: "mesh_telemetry::power", "powershell power probe failed");
            return None;
        }

        let text = String::from_utf8_lossy(&output.stdout);
        let state = parse_windows_cim_json(&text);
        if state.is_none() {
            tracing::debug!(
                target: "mesh_telemetry::power",
                "no battery reported by Win32_Battery"
            );
        }
        state
    }
}

#[derive(Debug, Default, serde::Deserialize)]
struct CimBattery {
    #[serde(rename = "EstimatedChargeRemaining", default)]
    estimated_charge_remaining: Option<f64>,
    #[serde(rename = "BatteryStatus", default)]
    battery_status: Option<u32>,
    #[serde(rename = "EstimatedRunTime", default)]
    estimated_run_time: Option<f64>,
}

#[derive(Debug, Default, serde::Deserialize)]
struct CimBatteryStatus {
    #[serde(rename = "PowerOnline", default)]
    power_online: Option<bool>,
    #[serde(rename = "Charging", default)]
    charging: Option<bool>,
    #[serde(rename = "Discharging", default)]
    discharging: Option<bool>,
    #[serde(rename = "RemainingCapacity", default)]
    remaining_capacity: Option<f64>,
    #[serde(rename = "DischargeRate", default)]
    discharge_rate: Option<f64>,
}

#[derive(Debug, Default, serde::Deserialize)]
struct CimPowerReport {
    #[serde(default)]
    battery: Vec<CimBattery>,
    #[serde(default)]
    wmi: Vec<CimBatteryStatus>,
}

/// Parse the JSON produced by the Windows probe.
///
/// `Win32_Battery.BatteryStatus`: 1 = discharging, 2 = on AC (not necessarily
/// charging), 3 = fully charged, 6..=9 = charging at various levels.
/// A machine without a battery produces an empty `battery` array and therefore
/// `None`.
pub fn parse_windows_cim_json(json: &str) -> Option<PowerState> {
    let report: CimPowerReport = serde_json::from_str(json).ok()?;
    let battery = report.battery.first()?;
    let wmi = report.wmi.first();
    let status = battery.battery_status;

    let battery_percent = battery
        .estimated_charge_remaining
        .filter(|percent| (0.0..=100.0).contains(percent))
        .map(|percent| percent as f32);

    let on_battery = if wmi.is_some_and(|w| w.discharging == Some(true)) {
        true
    } else if let Some(online) = wmi.and_then(|w| w.power_online) {
        !online
    } else {
        matches!(status, Some(1))
    };

    let charging = match wmi.and_then(|w| w.charging) {
        Some(charging) => charging,
        None => matches!(status, Some(6 | 7 | 8 | 9)),
    };

    // `Win32_Battery.EstimatedRunTime` is minutes, with 71582788 meaning
    // "unknown". Anything above a week is a sentinel, not a real estimate.
    let from_acpi = battery
        .estimated_run_time
        .filter(|minutes| *minutes > 0.0 && *minutes < 10_080.0)
        .map(|minutes| (minutes * 60.0) as u64);

    // `root/wmi:BatteryStatus` reports mWh remaining and mW discharge rate,
    // so hours-left is capacity / rate.
    let from_rate = wmi.and_then(|w| match (w.remaining_capacity, w.discharge_rate) {
        (Some(capacity), Some(rate)) if capacity > 0.0 && rate > 0.0 => {
            Some((capacity / rate * 3600.0) as u64)
        }
        _ => None,
    });

    // While on AC the estimate describes nothing useful, so it is left out.
    let seconds_remaining = if on_battery {
        from_acpi.or(from_rate)
    } else {
        None
    };

    Some(PowerState {
        on_battery,
        charging,
        battery_percent,
        seconds_remaining,
        source: "windows-cim".to_string(),
    })
}

// ---------------------------------------------------------------------------
// Linux
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use std::path::{Path, PathBuf};

    pub fn sample() -> Option<PowerState> {
        let root = Path::new("/sys/class/power_supply");
        let entries = std::fs::read_dir(root).ok()?;

        let mut batteries: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("BAT"))
            })
            .collect();
        batteries.sort();

        for battery in batteries {
            let capacity = match std::fs::read_to_string(battery.join("capacity")) {
                Ok(capacity) => capacity,
                Err(error) => {
                    tracing::debug!(
                        target: "mesh_telemetry::power",
                        path = %battery.join("capacity").display(),
                        %error,
                        "cannot read capacity"
                    );
                    continue;
                }
            };
            let status = std::fs::read_to_string(battery.join("status")).unwrap_or_default();

            if let Some(state) = parse_linux_sysfs(&capacity, &status) {
                return Some(state);
            }
        }

        None
    }
}

/// Parse `/sys/class/power_supply/BAT*/capacity` and `.../status`.
///
/// `status` is one of `Charging`, `Discharging`, `Full`, `Not charging` or
/// `Unknown`; only an explicit `Charging`/`Discharging` sets the flags, so an
/// unrecognised value degrades to "not charging, on AC".
pub fn parse_linux_sysfs(capacity: &str, status: &str) -> Option<PowerState> {
    let battery_percent: f32 = capacity.trim().parse().ok()?;
    if !(0.0..=100.0).contains(&battery_percent) {
        return None;
    }

    let status = status.trim();
    Some(PowerState {
        on_battery: status.eq_ignore_ascii_case("discharging"),
        charging: status.eq_ignore_ascii_case("charging"),
        battery_percent: Some(battery_percent),
        seconds_remaining: None,
        source: "linux-sysfs".to_string(),
    })
}

// ---------------------------------------------------------------------------
// macOS
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
mod platform {
    use super::*;

    const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

    pub fn sample() -> Option<PowerState> {
        let output = crate::output_with_timeout("pmset", &["-g", "batt"], TIMEOUT)?;
        if !output.status.success() {
            tracing::debug!(target: "mesh_telemetry::power", "pmset -g batt failed");
            return None;
        }
        parse_macos_pmset(&String::from_utf8_lossy(&output.stdout))
    }
}

/// Parse the output of `pmset -g batt`.
///
/// ```text
/// Now drawing from 'Battery Power'
///  -InternalBattery-0 (id=4653155)	85%; discharging; 4:12 remaining present: true
/// ```
/// The percentage lives in the battery line, the power source in the header
/// and the remaining time in the third field (absent when macOS has no
/// estimate).
pub fn parse_macos_pmset(output: &str) -> Option<PowerState> {
    let on_battery = output.contains("'Battery Power'");

    let line = output
        .lines()
        .find(|line| line.contains('%') && line.contains(';'))?;

    let mut fields = line.split(';');
    let head = fields.next()?;
    let percent_token = head.split_whitespace().find(|token| token.ends_with('%'))?;
    let battery_percent: f32 = percent_token.trim_end_matches('%').parse().ok()?;
    if !(0.0..=100.0).contains(&battery_percent) {
        return None;
    }

    // `fields` after the split: status, then "<h>:<mm> remaining present: ...".
    let status = fields.next().unwrap_or_default().trim();
    let remaining = fields.next().unwrap_or_default();

    // "discharging" must not match "charging"; compare the whole word.
    let charging =
        status.eq_ignore_ascii_case("charging") || status.eq_ignore_ascii_case("finishing charge");

    Some(PowerState {
        on_battery,
        charging,
        battery_percent: Some(battery_percent),
        seconds_remaining: parse_pmset_remaining(remaining),
        source: "macos-pmset".to_string(),
    })
}

/// Extract `h:mm` from a `pmset` "remaining" field. `(no estimate)` yields
/// `None`.
fn parse_pmset_remaining(field: &str) -> Option<u64> {
    for token in field.split_whitespace() {
        let token = token.trim_end_matches(',');
        let Some((hours, minutes)) = token.split_once(':') else {
            continue;
        };
        let (Ok(hours), Ok(minutes)) = (hours.parse::<u64>(), minutes.parse::<u64>()) else {
            continue;
        };
        if minutes < 60 {
            return Some(hours.saturating_mul(3600) + minutes * 60);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Everything else
// ---------------------------------------------------------------------------

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod platform {
    use super::*;

    pub fn sample() -> Option<PowerState> {
        tracing::debug!(
            target: "mesh_telemetry::power",
            "no power-state probe for this platform"
        );
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_cim_reports_battery_percent_on_ac() {
        let json = r#"{
            "battery": [{"EstimatedChargeRemaining": 87, "BatteryStatus": 2, "EstimatedRunTime": 71582788}],
            "wmi": [{"PowerOnline": true, "Charging": false, "Discharging": false,
                     "RemainingCapacity": 41000, "DischargeRate": 0}]
        }"#;
        let state = parse_windows_cim_json(json).expect("battery present");
        assert_eq!(state.source, "windows-cim");
        assert!(!state.on_battery);
        assert!(!state.charging);
        assert_eq!(state.battery_percent, Some(87.0));
        assert_eq!(state.seconds_remaining, None);
    }

    #[test]
    fn windows_cim_uses_acpi_runtime_while_discharging() {
        let json = r#"{
            "battery": [{"EstimatedChargeRemaining": 43, "BatteryStatus": 1, "EstimatedRunTime": 96}],
            "wmi": [{"PowerOnline": false, "Charging": false, "Discharging": true,
                     "RemainingCapacity": 21000, "DischargeRate": 14000}]
        }"#;
        let state = parse_windows_cim_json(json).expect("battery present");
        assert!(state.on_battery);
        assert!(!state.charging);
        assert_eq!(state.battery_percent, Some(43.0));
        assert_eq!(state.seconds_remaining, Some(96 * 60));
    }

    #[test]
    fn windows_cim_falls_back_to_capacity_over_rate() {
        // ACPI runtime is the "unknown" sentinel; mWh / mW is used instead.
        let json = r#"{
            "battery": [{"EstimatedChargeRemaining": 60, "BatteryStatus": 1, "EstimatedRunTime": 71582788}],
            "wmi": [{"PowerOnline": false, "Charging": false, "Discharging": true,
                     "RemainingCapacity": 30000, "DischargeRate": 10000}]
        }"#;
        let state = parse_windows_cim_json(json).expect("battery present");
        assert_eq!(state.seconds_remaining, Some(3 * 3600));
    }

    #[test]
    fn windows_cim_reports_charging() {
        let json = r#"{
            "battery": [{"EstimatedChargeRemaining": 34, "BatteryStatus": 6}],
            "wmi": [{"PowerOnline": true, "Charging": true, "Discharging": false}]
        }"#;
        let state = parse_windows_cim_json(json).expect("battery present");
        assert!(!state.on_battery);
        assert!(state.charging);
        assert_eq!(state.battery_percent, Some(34.0));
    }

    #[test]
    fn windows_cim_accepts_a_real_laptop_payload() {
        // Captured from `Get-CimInstance Win32_Battery` on a discharging laptop
        // while the Windows probe was being developed.
        let json = r#"{"battery":[{"EstimatedChargeRemaining":59,"BatteryStatus":1,"EstimatedRunTime":49}],"wmi":[{"PowerOnline":false,"Charging":false,"Discharging":true,"RemainingCapacity":31770,"DischargeRate":38284}]}"#;
        let state = parse_windows_cim_json(json).expect("battery present");
        assert!(state.on_battery);
        assert!(!state.charging);
        assert_eq!(state.battery_percent, Some(59.0));
        assert_eq!(state.seconds_remaining, Some(49 * 60));
    }

    #[test]
    fn windows_cim_without_a_battery_is_none() {
        assert!(parse_windows_cim_json(r#"{"battery":[],"wmi":[]}"#).is_none());
        assert!(parse_windows_cim_json("not json").is_none());
        // An out-of-range percentage is not passed on as a reading.
        let state = parse_windows_cim_json(
            r#"{"battery":[{"EstimatedChargeRemaining":255,"BatteryStatus":2}]}"#,
        )
        .expect("battery present");
        assert_eq!(state.battery_percent, None);
    }

    #[test]
    fn linux_sysfs_parses_discharging_and_charging() {
        let discharging = parse_linux_sysfs("73\n", "Discharging\n").expect("battery");
        assert_eq!(discharging.source, "linux-sysfs");
        assert_eq!(discharging.battery_percent, Some(73.0));
        assert!(discharging.on_battery);
        assert!(!discharging.charging);

        let charging = parse_linux_sysfs("40", "Charging").expect("battery");
        assert!(!charging.on_battery);
        assert!(charging.charging);

        let full = parse_linux_sysfs("100", "Full").expect("battery");
        assert!(!full.on_battery);
        assert!(!full.charging);
        assert_eq!(full.seconds_remaining, None);

        assert!(parse_linux_sysfs("", "Charging").is_none());
        assert!(parse_linux_sysfs("101", "Charging").is_none());
    }

    #[test]
    fn macos_pmset_parses_battery_discharge() {
        let output = "Now drawing from 'Battery Power'\n \
             -InternalBattery-0 (id=4653155)\t85%; discharging; 4:12 remaining present: true\n";
        let state = parse_macos_pmset(output).expect("battery");
        assert_eq!(state.source, "macos-pmset");
        assert!(state.on_battery);
        assert!(!state.charging);
        assert_eq!(state.battery_percent, Some(85.0));
        assert_eq!(state.seconds_remaining, Some(4 * 3600 + 12 * 60));
    }

    #[test]
    fn macos_pmset_parses_ac_charged_and_no_estimate() {
        let output = "Now drawing from 'AC Power'\n \
             -InternalBattery-0 (id=4653155)\t100%; charged; (no estimate) present: true\n";
        let state = parse_macos_pmset(output).expect("battery");
        assert!(!state.on_battery);
        assert!(!state.charging);
        assert_eq!(state.battery_percent, Some(100.0));
        assert_eq!(state.seconds_remaining, None);
    }
}
