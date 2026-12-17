//! CPU/board temperature and throttling state.
//!
//! Temperature is the single hardest thing to read portably: every platform
//! exposes a different unit and several report a "no reading" sentinel. The
//! parsers below drop implausible values rather than clamp them into a range
//! that would look real.

use mesh_types::ThermalState;

/// Read the current thermal state, or `None` when it cannot be measured.
pub fn sample() -> Option<ThermalState> {
    platform::sample()
}

// ---------------------------------------------------------------------------
// Windows
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod platform {
    use super::*;

    const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(4);

    /// `MSAcpi_ThermalZoneTemperature` reports tenths of a Kelvin in
    /// `CurrentTemperature`. The class is absent on many modern machines
    /// (firmware does not publish ACPI thermal zones to Windows), in which case
    /// the array is empty and no temperature is reported.
    ///
    /// Windows does not expose a portable "am I throttling" flag through CIM,
    /// so `throttled` is always false here rather than guessed from a
    /// temperature threshold.
    const SCRIPT: &str = r#"
$ErrorActionPreference = 'SilentlyContinue'
$zones = @(Get-CimInstance -Namespace root/wmi -ClassName MSAcpi_ThermalZoneTemperature |
  ForEach-Object { $_.CurrentTemperature })
[pscustomobject]@{ temperatures = @($zones) } | ConvertTo-Json -Compress
"#;

    pub fn sample() -> Option<ThermalState> {
        let output = crate::output_with_timeout(
            "powershell",
            &["-NoProfile", "-NonInteractive", "-Command", SCRIPT],
            TIMEOUT,
        )?;

        if !output.status.success() {
            tracing::debug!(
                target: "mesh_telemetry::thermal",
                "powershell thermal probe failed"
            );
            return None;
        }

        let text = String::from_utf8_lossy(&output.stdout);
        let state = parse_windows_thermal_json(&text);
        if state.is_none() {
            tracing::debug!(
                target: "mesh_telemetry::thermal",
                "no ACPI thermal zone reported a usable temperature"
            );
        }
        state
    }
}

/// Parse the Windows thermal probe JSON.
///
/// Accepts the shape produced by the probe (`{"temperatures":[3232,...]}`) and
/// the raw CIM shapes (a bare array, or objects with `CurrentTemperature`) so
/// the same parser can digest a saved sample. Values are tenths of a Kelvin:
/// `C = v / 10 - 273.15`.
pub fn parse_windows_thermal_json(json: &str) -> Option<ThermalState> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;

    let mut max_temp_c: Option<f32> = None;
    for tenths_kelvin in collect_tenths_kelvin(&value) {
        if !tenths_kelvin.is_finite() || tenths_kelvin <= 0.0 {
            continue;
        }
        let celsius = (tenths_kelvin / 10.0) as f32 - 273.15;
        // Firmware that has no reading returns 0 or 2732 (≈0 °C). A machine
        // that is actually running is never that cold, so anything below 1 °C
        // is treated as "no reading", as is anything above 150 °C.
        if !(1.0..=150.0).contains(&celsius) {
            continue;
        }
        max_temp_c = Some(max_temp_c.map_or(celsius, |current: f32| current.max(celsius)));
    }

    Some(ThermalState {
        max_temp_c: Some(max_temp_c?),
        throttled: false,
        source: "windows-cim".to_string(),
    })
}

fn collect_tenths_kelvin(value: &serde_json::Value) -> Vec<f64> {
    match value {
        serde_json::Value::Number(number) => number.as_f64().into_iter().collect(),
        serde_json::Value::Array(items) => items.iter().flat_map(collect_tenths_kelvin).collect(),
        serde_json::Value::Object(map) => {
            if let Some(temperatures) = map.get("temperatures").or_else(|| map.get("Temperatures"))
            {
                collect_tenths_kelvin(temperatures)
            } else if let Some(current) = map
                .get("CurrentTemperature")
                .or_else(|| map.get("currentTemperature"))
            {
                current.as_f64().into_iter().collect()
            } else {
                Vec::new()
            }
        }
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Linux
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use std::path::Path;

    pub fn sample() -> Option<ThermalState> {
        let root = Path::new("/sys/class/thermal");
        let entries = std::fs::read_dir(root).ok()?;

        let mut readings = String::new();
        let mut zones = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("thermal_zone"))
            })
            .collect::<Vec<_>>();
        zones.sort();

        for zone in zones {
            if let Ok(text) = std::fs::read_to_string(zone.join("temp")) {
                readings.push_str(text.trim());
                readings.push('\n');
            }
        }

        parse_linux_thermal(&readings)
    }
}

/// Parse newline-separated `/sys/class/thermal/thermal_zone*/temp` values.
///
/// The kernel reports millidegrees Celsius. Zero and absurd values are skipped;
/// the hottest plausible zone wins.
pub fn parse_linux_thermal(readings: &str) -> Option<ThermalState> {
    let mut max_temp_c: Option<f32> = None;

    for line in readings.lines() {
        let Ok(millidegrees) = line.trim().parse::<i64>() else {
            continue;
        };
        if millidegrees <= 0 {
            continue;
        }
        let celsius = millidegrees as f32 / 1000.0;
        if !(0.0..=150.0).contains(&celsius) {
            continue;
        }
        max_temp_c = Some(max_temp_c.map_or(celsius, |current: f32| current.max(celsius)));
    }

    Some(ThermalState {
        max_temp_c: Some(max_temp_c?),
        // Linux thermal zones do not report a CPU throttling flag.
        throttled: false,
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

    pub fn sample() -> Option<ThermalState> {
        let output = crate::output_with_timeout("pmset", &["-g", "therm"], TIMEOUT)?;
        if !output.status.success() {
            tracing::debug!(target: "mesh_telemetry::thermal", "pmset -g therm failed");
            return None;
        }
        parse_macos_therm(&String::from_utf8_lossy(&output.stdout))
    }
}

/// Parse `pmset -g therm`.
///
/// macOS reports a `CPU_Speed_Limit` percentage rather than a temperature:
/// anything below 100 means the CPU is being clocked down. `pmset` has no
/// temperature to report, so `max_temp_c` is `None` instead of a guess.
pub fn parse_macos_therm(output: &str) -> Option<ThermalState> {
    let limit = output
        .lines()
        .find_map(|line| line.split_once("CPU_Speed_Limit"))
        .and_then(|(_, rest)| rest.split_once('='))
        .and_then(|(_, value)| value.trim().parse::<u32>().ok())?;

    Some(ThermalState {
        max_temp_c: None,
        throttled: limit < 100,
        source: "macos-pmset".to_string(),
    })
}

// ---------------------------------------------------------------------------
// Everything else
// ---------------------------------------------------------------------------

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod platform {
    use super::*;

    pub fn sample() -> Option<ThermalState> {
        tracing::debug!(
            target: "mesh_telemetry::thermal",
            "no thermal probe for this platform"
        );
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_thermal_takes_the_hottest_zone() {
        // 3232 tenths of Kelvin = 50.05 °C, 3362 = 63.05 °C.
        let state = parse_windows_thermal_json(r#"{"temperatures":[3232,3362]}"#)
            .expect("usable temperature");
        assert_eq!(state.source, "windows-cim");
        assert!(!state.throttled);
        let max = state.max_temp_c.expect("temperature");
        assert!((max - 63.05).abs() < 0.01, "unexpected max {max}");
    }

    #[test]
    fn windows_thermal_skips_sentinels_and_absent_class() {
        assert!(parse_windows_thermal_json(r#"{"temperatures":[]}"#).is_none());
        // 0 is the "no reading" sentinel on many firmware revisions.
        assert!(parse_windows_thermal_json(r#"{"temperatures":[0,2732]}"#).is_none());
        // 5000 tenths of Kelvin is 226.85 °C, which no CPU reports.
        assert!(parse_windows_thermal_json(r#"{"temperatures":[5000]}"#).is_none());
        assert!(parse_windows_thermal_json("").is_none());
    }

    #[test]
    fn windows_thermal_accepts_raw_cim_rows() {
        let state = parse_windows_thermal_json(
            r#"[{"CurrentTemperature":3282},{"CurrentTemperature":3302}]"#,
        )
        .expect("usable temperature");
        let max = state.max_temp_c.expect("temperature");
        // 3302 tenths of Kelvin = 57.05 °C.
        assert!((max - 57.05).abs() < 0.01, "unexpected max {max}");
    }

    #[test]
    fn linux_thermal_takes_the_hottest_zone_in_celsius() {
        let state =
            parse_linux_thermal("45000\n62000\n0\nnot-a-number\n").expect("usable temperature");
        assert_eq!(state.source, "linux-sysfs");
        assert!(!state.throttled);
        let max = state.max_temp_c.expect("temperature");
        assert!((max - 62.0).abs() < f32::EPSILON);
        assert!(parse_linux_thermal("0\n0\n").is_none());
        assert!(parse_linux_thermal("").is_none());
    }

    #[test]
    fn macos_therm_detects_throttling() {
        let throttled = parse_macos_therm("2026-11-18 10:00:00 +0000 CPU_Speed_Limit = 70\n")
            .expect("speed limit");
        assert!(throttled.throttled);
        assert_eq!(throttled.max_temp_c, None);
        assert_eq!(throttled.source, "macos-pmset");

        let full = parse_macos_therm("CPU_Speed_Limit = 100\n").expect("speed limit");
        assert!(!full.throttled);

        assert!(parse_macos_therm("Note: No thermal warning level has been recorded\n").is_none());
    }
}
