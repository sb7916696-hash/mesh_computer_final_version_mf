//! Core utilities for Mesh-Compute.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use thiserror::Error;
use tokio::sync::Notify;
use ulid::Ulid;

/// Common errors produced throughout the mesh system.
#[derive(Debug, Error)]
pub enum MeshError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("configuration error: {0}")]
    Config(String),
    #[error("validation error: {0}")]
    Validation(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("timeout after {0} ms")]
    Timeout(u64),
    #[error("shutdown requested")]
    Shutdown,
    #[error("internal error: {0}")]
    Internal(String),
}

/// Convenience result alias.
pub type Result<T> = std::result::Result<T, MeshError>;

/// Generate a new ULID-based identifier string.
pub fn generate_id() -> String {
    Ulid::new().to_string()
}

/// Current timestamp in milliseconds since Unix epoch.
pub fn timestamp_ms() -> u64 {
    chrono::Utc::now().timestamp_millis() as u64
}

/// Format a byte count into a human-readable string.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB", "PB"];
    if bytes == 0 {
        return "0 B".to_string();
    }
    let mut size = bytes as f64;
    let mut idx = 0;
    while size >= 1024.0 && idx < UNITS.len() - 1 {
        size /= 1024.0;
        idx += 1;
    }
    if idx == 0 {
        format!("{} {}", bytes, UNITS[0])
    } else {
        format!("{:.2} {}", size, UNITS[idx])
    }
}

/// Format a duration into a human-readable string.
pub fn format_duration(d: Duration) -> String {
    let ms = d.as_millis();
    if ms < 1000 {
        format!("{} ms", ms)
    } else if ms < 60_000 {
        format!("{:.2} s", ms as f64 / 1000.0)
    } else if ms < 3_600_000 {
        format!("{:.2} min", ms as f64 / 60_000.0)
    } else {
        format!("{:.2} h", ms as f64 / 3_600_000.0)
    }
}

/// Validates configuration key/value pairs.
#[derive(Debug, Default, Clone)]
pub struct ConfigValidator {
    errors: Vec<String>,
}

impl ConfigValidator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn require(&mut self, key: &str, present: bool) {
        if !present {
            self.errors.push(format!("missing required config: {}", key));
        }
    }

    pub fn require_non_empty(&mut self, key: &str, value: &str) {
        if value.trim().is_empty() {
            self.errors.push(format!("config '{}' must not be empty", key));
        }
    }

    pub fn require_range(&mut self, key: &str, value: i64, min: i64, max: i64) {
        if value < min || value > max {
            self.errors
                .push(format!("config '{}' out of range [{}..={}]: {}", key, min, max, value));
        }
    }

    pub fn is_valid(&self) -> bool {
        self.errors.is_empty()
    }

    pub fn errors(&self) -> &[String] {
        &self.errors
    }

    pub fn validate(self) -> Result<()> {
        if self.errors.is_empty() {
            Ok(())
        } else {
            Err(MeshError::Config(self.errors.join("; ")))
        }
    }
}

/// Coordinates graceful shutdown across components.
#[derive(Clone)]
pub struct ShutdownToken {
    triggered: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl ShutdownToken {
    pub fn new() -> Self {
        Self {
            triggered: Arc::new(AtomicBool::new(false)),
            notify: Arc::new(Notify::new()),
        }
    }

    pub fn is_triggered(&self) -> bool {
        self.triggered.load(Ordering::SeqCst)
    }

    pub fn trigger(&self) {
        if !self.triggered.swap(true, Ordering::SeqCst) {
            self.notify.notify_waiters();
        }
    }

    pub async fn wait(&self) {
        if self.is_triggered() {
            return;
        }
        self.notify.notified().await;
    }
}

impl Default for ShutdownToken {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generate_id_non_empty_unique() {
        let a = generate_id();
        let b = generate_id();
        assert!(!a.is_empty());
        assert_ne!(a, b);
    }

    #[test]
    fn timestamp_ms_reasonable() {
        let t = timestamp_ms();
        assert!(t > 1_000_000_000_000);
    }

    #[test]
    fn format_bytes_cases() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1024), "1.00 KB");
        assert_eq!(format_bytes(1024 * 1024), "1.00 MB");
    }

    #[test]
    fn format_duration_cases() {
        assert_eq!(format_duration(Duration::from_millis(500)), "500 ms");
        assert_eq!(format_duration(Duration::from_secs(2)), "2.00 s");
    }

    #[test]
    fn config_validator_valid() {
        let mut v = ConfigValidator::new();
        v.require("port", true);
        v.require_non_empty("name", "mesh");
        v.require_range("port", 8080, 1, 65535);
        assert!(v.is_valid());
        assert!(v.validate().is_ok());
    }

    #[test]
    fn config_validator_invalid() {
        let mut v = ConfigValidator::new();
        v.require("port", false);
        v.require_non_empty("name", "");
        v.require_range("port", 0, 1, 65535);
        assert!(!v.is_valid());
        assert_eq!(v.errors().len(), 3);
        assert!(v.validate().is_err());
    }

    #[tokio::test]
    async fn shutdown_token_triggers() {
        let token = ShutdownToken::new();
        assert!(!token.is_triggered());
        let clone = token.clone();
        let handle = tokio::spawn(async move {
            clone.wait().await;
        });
        token.trigger();
        handle.await.unwrap();
        assert!(token.is_triggered());
        // idempotent trigger
        token.trigger();
        assert!(token.is_triggered());
    }
}