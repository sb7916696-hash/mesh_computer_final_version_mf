//! Value extraction and human formatting shared by the read-only commands.
//!
//! The agent's `/v1/status` capabilities and the coordinator's node views are
//! JSON blobs owned by other crates. The CLI reads them defensively: several
//! plausible key paths are accepted, and nothing is invented when a field is
//! missing.

use serde_json::Value;

/// Walk a key path, treating `null` as absent.
pub fn path<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    let mut current = value;
    for key in keys {
        current = current.get(*key)?;
    }
    if current.is_null() {
        None
    } else {
        Some(current)
    }
}

/// Try several key paths, returning the first present value.
pub fn first<'a>(value: &'a Value, paths: &[&[&str]]) -> Option<&'a Value> {
    paths.iter().find_map(|keys| path(value, keys))
}

/// Render a JSON scalar as display text. Containers are shown as compact JSON
/// rather than hidden.
pub fn text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

pub fn first_text(value: &Value, paths: &[&[&str]]) -> Option<String> {
    first(value, paths).map(text)
}

/// Bytes as `1.5 GiB` style text.
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Milliseconds as `250ms`, `1.5s`, `4m 12s` or `2h 5m`.
pub fn format_duration(millis: i64) -> String {
    let millis = millis.max(0);
    if millis < 1_000 {
        format!("{millis}ms")
    } else if millis < 60_000 {
        format!("{:.1}s", millis as f64 / 1_000.0)
    } else if millis < 3_600_000 {
        format!("{}m {}s", millis / 60_000, (millis % 60_000) / 1_000)
    } else {
        format!("{}h {}m", millis / 3_600_000, (millis % 3_600_000) / 60_000)
    }
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

/// An epoch-millisecond timestamp as `12.0s ago`; `-` when unknown.
pub fn format_age(epoch_ms: i64) -> String {
    if epoch_ms <= 0 {
        return "-".to_string();
    }
    let delta = now_ms().saturating_sub(epoch_ms);
    if delta < 1_000 {
        "just now".to_string()
    } else {
        format!("{} ago", format_duration(delta))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn paths_skip_nulls_and_missing_keys() {
        let value = json!({"a": {"b": 3}, "n": null});
        assert_eq!(path(&value, &["a", "b"]).map(text).as_deref(), Some("3"));
        assert!(path(&value, &["a", "missing"]).is_none());
        assert!(path(&value, &["n"]).is_none());
        assert_eq!(
            first_text(&value, &[&["nope"], &["a", "b"]]).as_deref(),
            Some("3")
        );
    }

    #[test]
    fn bytes_are_scaled_and_rounded() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(1024), "1.0 KiB");
        assert_eq!(human_bytes(5 * 1024 * 1024 * 1024), "5.0 GiB");
    }

    #[test]
    fn durations_are_readable() {
        assert_eq!(format_duration(250), "250ms");
        assert_eq!(format_duration(1_500), "1.5s");
        assert_eq!(format_duration(252_000), "4m 12s");
        assert_eq!(format_duration(7_500_000), "2h 5m");
        assert_eq!(format_duration(-5), "0ms");
    }

    #[test]
    fn ages_degrade_gracefully() {
        assert_eq!(format_age(0), "-");
        assert_eq!(format_age(now_ms()), "just now");
        assert!(format_age(now_ms() - 5_000).ends_with(" ago"));
    }
}
