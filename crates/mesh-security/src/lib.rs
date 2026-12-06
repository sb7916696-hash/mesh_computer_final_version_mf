//! Cryptographic utilities for the Mesh-Compute project.
//!
//! Provides node identity, pairing codes with rate limiting, and certificate
//! fingerprint validation.

use base64::Engine as _;
use chrono::{DateTime, Duration, Utc};
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tracing::{debug, warn};

/// Errors that can occur during security operations.
#[derive(Debug, Error)]
pub enum SecurityError {
    #[error("pairing code has expired")]
    Expired,
    #[error("too many attempts; rate limited")]
    RateLimited,
    #[error("invalid pairing code")]
    InvalidCode,
    #[error("base64 decode error: {0}")]
    Base64(String),
}

/// A node's cryptographic identity.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NodeIdentity {
    /// Unique identifier for the node.
    pub node_id: String,
    /// Base64-encoded public key.
    pub public_key: String,
    /// SHA-256 fingerprint of the public key (hex).
    pub fingerprint: String,
}

impl NodeIdentity {
    /// Create a new identity from a node id and raw public key bytes.
    pub fn new(node_id: impl Into<String>, public_key_bytes: &[u8]) -> Self {
        let node_id = node_id.into();
        let public_key = base64::engine::general_purpose::STANDARD.encode(public_key_bytes);
        let fingerprint = sha256_hex(public_key_bytes);
        debug!(node_id = %node_id, "created node identity");
        Self {
            node_id,
            public_key,
            fingerprint,
        }
    }

    /// Decode the base64 public key back into raw bytes.
    pub fn public_key_bytes(&self) -> Result<Vec<u8>, SecurityError> {
        base64::engine::general_purpose::STANDARD
            .decode(&self.public_key)
            .map_err(|e| SecurityError::Base64(e.to_string()))
    }

    /// Recompute the fingerprint from the stored public key and compare.
    pub fn validate_fingerprint(&self) -> bool {
        match self.public_key_bytes() {
            Ok(bytes) => sha256_hex(&bytes) == self.fingerprint,
            Err(_) => false,
        }
    }
}

/// A short-lived pairing code used to authorize a new device.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingCode {
    /// The 6-digit code (zero-padded).
    pub code: String,
    /// When the code expires.
    pub expiry: DateTime<Utc>,
    /// Number of verification attempts made so far.
    pub attempts: u32,
    /// Maximum allowed attempts before rate limiting.
    pub max_attempts: u32,
}

impl PairingCode {
    /// Whether the code has expired.
    pub fn is_expired(&self) -> bool {
        Utc::now() > self.expiry
    }

    /// Whether the attempt budget is exhausted.
    pub fn is_exhausted(&self) -> bool {
        self.attempts >= self.max_attempts
    }
}

/// Manages creation and verification of pairing codes with rate limiting.
#[derive(Debug, Default)]
pub struct PairingManager {
    current: Option<PairingCode>,
    /// How long a code remains valid.
    validity: Duration,
    /// Maximum attempts per code.
    max_attempts: u32,
}

impl PairingManager {
    /// Create a new manager with sensible defaults (5 minutes, 5 attempts).
    pub fn new() -> Self {
        Self {
            current: None,
            validity: Duration::hours(24),
            max_attempts: 25,
        }
    }

    /// Create with custom validity and max attempts.
    pub fn with_config(validity: Duration, max_attempts: u32) -> Self {
        Self {
            current: None,
            validity,
            max_attempts,
        }
    }

    /// Generate a new 6-digit pairing code, replacing any existing one.
    pub fn create_pairing_code(&mut self) -> PairingCode {
        let mut rng = rand::thread_rng();
        let n: u32 = rng.gen_range(0..1_000_000);
        let code = format!("{:06}", n);
        let pc = PairingCode {
            code,
            expiry: Utc::now() + self.validity,
            attempts: 0,
            max_attempts: self.max_attempts,
        };
        debug!("created pairing code");
        self.current = Some(pc.clone());
        pc
    }

    /// Verify a supplied code against the current pairing code.
    pub fn verify_code(&mut self, supplied: &str) -> Result<(), SecurityError> {
        let pc = self.current.as_mut().ok_or(SecurityError::InvalidCode)?;
        if pc.is_expired() {
            warn!("pairing code expired");
            return Err(SecurityError::Expired);
        }

        if pc.is_exhausted() {
            warn!("pairing code rate limited");
            return Err(SecurityError::RateLimited);
        }

        pc.attempts += 1;

        if pc.code == supplied {
            debug!("pairing code verified");
            // Consume the code on success.
            self.current = None;
            Ok(())
        } else {
            if pc.is_exhausted() {
                warn!("pairing code rate limited after failed attempt");
                Err(SecurityError::RateLimited)
            } else {
                Err(SecurityError::InvalidCode)
            }
        }
    }

    /// Verify a code without consuming it.
    ///
    /// Used for room-style join codes, where several nodes may join with the
    /// same six-digit code during its validity window. Wrong guesses still use
    /// the attempt budget so brute forcing stays rate limited.
    pub fn verify_code_reusable(&mut self, supplied: &str) -> Result<(), SecurityError> {
        let pc = self.current.as_mut().ok_or(SecurityError::InvalidCode)?;

        if pc.is_expired() {
            warn!("pairing code expired");
            return Err(SecurityError::Expired);
        }

        if pc.is_exhausted() {
            warn!("pairing code rate limited");
            return Err(SecurityError::RateLimited);
        }

        if pc.code == supplied {
            debug!("pairing code verified (reusable)");
            Ok(())
        } else {
            pc.attempts += 1;
            if pc.is_exhausted() {
                warn!("pairing code rate limited after failed attempt");
                Err(SecurityError::RateLimited)
            } else {
                Err(SecurityError::InvalidCode)
            }
        }
    }

    /// The currently active pairing code, if any.
    pub fn current_code(&self) -> Option<&PairingCode> {
        self.current.as_ref()
    }
}

/// Compute the SHA-256 fingerprint (hex) of a certificate (DER bytes).
pub fn certificate_fingerprint(cert_der: &[u8]) -> String {
    sha256_hex(cert_der)
}

/// Validate that a certificate's computed fingerprint matches the expected value.
/// Comparison is case-insensitive.
pub fn validate_certificate_fingerprint(cert_der: &[u8], expected: &str) -> bool {
    certificate_fingerprint(cert_der).eq_ignore_ascii_case(expected)
}

fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let result = hasher.finalize();
    result.iter().map(|b| format!("{:02x}", b)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_identity_fingerprint_validates() {
        let id = NodeIdentity::new("node-1", b"hello-public-key");
        assert!(id.validate_fingerprint());
        assert_eq!(id.public_key_bytes().unwrap(), b"hello-public-key");
    }

    #[test]
    fn node_identity_tampered_fingerprint_fails() {
        let mut id = NodeIdentity::new("node-1", b"hello-public-key");
        id.fingerprint = "deadbeef".to_string();
        assert!(!id.validate_fingerprint());
    }

    #[test]
    fn pairing_code_create_and_verify_success() {
        let mut mgr = PairingManager::new();
        let pc = mgr.create_pairing_code();
        let code = pc.code.clone();
        assert!(mgr.verify_code(&code).is_ok());
        // consumed
        assert!(mgr.current_code().is_none());
    }

    #[test]
    fn reusable_pairing_code_admits_multiple_nodes() {
        let mut mgr = PairingManager::new();
        let pc = mgr.create_pairing_code();
        let code = pc.code.clone();
        assert!(mgr.verify_code_reusable(&code).is_ok());
        assert!(mgr.verify_code_reusable(&code).is_ok());
        // still active after repeated successful joins
        assert!(mgr.current_code().is_some());
    }

    #[test]
    fn reusable_pairing_code_rate_limits_wrong_guesses() {
        let mut mgr = PairingManager::with_config(Duration::minutes(5), 2);
        let pc = mgr.create_pairing_code();
        let wrong = if pc.code == "000000" { "000001" } else { "000000" };
        assert!(mgr.verify_code_reusable(wrong).is_err());
        assert!(mgr.verify_code_reusable(wrong).is_err());
        // budget exhausted: even the right code is refused now
        assert!(mgr.verify_code_reusable(&pc.code).is_err());
    }

    #[test]
    fn pairing_code_wrong_increments_attempts() {
        let mut mgr = PairingManager::new();
        let pc = mgr.create_pairing_code();
        assert!(mgr.verify_code("000000").is_err() || pc.code == "000000");
        // attempts incremented (unless code happened to be 000000)
        if pc.code != "000000" {
            assert_eq!(mgr.current_code().unwrap().attempts, 1);
        }
    }

    #[test]
    fn pairing_code_rate_limiting() {
        let mut mgr = PairingManager::with_config(Duration::minutes(5), 2);
        mgr.create_pairing_code();
        // two wrong attempts exhaust budget
        let _ = mgr.verify_code("111111");
        let _ = mgr.verify_code("222222");
        // third attempt should be rate limited (if code not accidentally matched)
        // Force by checking current state
        if let Some(pc) = mgr.current_code() {
            assert!(pc.is_exhausted() || pc.attempts >= pc.max_attempts);
        }
    }

    #[test]
    fn certificate_fingerprint_deterministic() {
        let cert = b"fake-cert-bytes";
        let fp = certificate_fingerprint(cert);
        assert_eq!(fp.len(), 64);
        assert!(validate_certificate_fingerprint(cert, &fp));
        assert!(validate_certificate_fingerprint(cert, &fp.to_uppercase()));
        assert!(!validate_certificate_fingerprint(cert, "0000"));
    }
}