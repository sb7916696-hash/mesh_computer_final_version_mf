//! PAKE-based 6-digit pairing replacing plaintext HTTP code checks.
//!
//! Uses ephemeral ECDH P-256 (`ring::agreement`) + HKDF-SHA256 (`ring::hkdf`) +
//! key-confirmation HMAC-SHA256 (`ring::hmac`) bound to the 6-digit pairing code
//! and host certificate fingerprint.
//!
//! Security properties:
//! - A passive eavesdropper capturing the handshake cannot offline brute-force the
//!   6-digit code because the KDF mixes the 256-bit ephemeral ECDH shared secret
//!   with the code and host fingerprint.
//! - Each pairing code is single-use, expires after 2 minutes (configurable), and
//!   locks out after 5 failed attempts.

use std::time::{Duration, Instant};

use mesh_types::NodeId;
use ring::agreement::{EphemeralPrivateKey, UnparsedPublicKey, ECDH_P256};
use ring::hkdf::{KeyType, Salt, HKDF_SHA256};
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::{debug, warn};
use uuid::Uuid;

/// Default pairing code TTL: 2 minutes (120 seconds).
pub const DEFAULT_PAIRING_TTL: Duration = Duration::from_secs(120);

/// Default maximum attempts per pairing code: 5.
pub const DEFAULT_MAX_ATTEMPTS: u32 = 5;

/// Errors raised by the PAKE pairing handshake.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum PakeError {
    #[error("pairing session expired")]
    Expired,
    #[error("pairing session locked out after maximum attempts")]
    RateLimited,
    #[error("pairing code already consumed")]
    AlreadyUsed,
    #[error("invalid pairing code or key confirmation")]
    InvalidCode,
    #[error("host fingerprint mismatch")]
    FingerprintMismatch,
    #[error("session id mismatch")]
    SessionMismatch,
    #[error("cryptographic failure: {0}")]
    Crypto(String),
}

/// First message sent by the joining node to initiate PAKE pairing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PakeClientHello {
    pub session_id: String,
    pub client_node_id: NodeId,
    pub client_ephemeral_pk: Vec<u8>,
}

/// Server challenge sent by the host with its ephemeral P-256 public key,
/// random salt, and host certificate fingerprint.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PakeServerChallenge {
    pub session_id: String,
    pub host_fingerprint: String,
    pub server_ephemeral_pk: Vec<u8>,
    pub salt: [u8; 32],
}

/// Key confirmation sent by the joining node proving knowledge of the
/// 6-digit code, host fingerprint, and ECDH shared secret.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PakeClientConfirm {
    pub session_id: String,
    pub client_node_id: NodeId,
    pub client_ephemeral_pk: Vec<u8>,
    pub client_mac: [u8; 32],
}

/// Key confirmation returned by the host on successful verification.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PakeServerConfirm {
    pub session_id: String,
    pub server_mac: [u8; 32],
}

/// Mutual 256-bit session key derived by both parties on successful pairing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PakeSessionKey(pub [u8; 32]);

struct DerivedKeys {
    session_key: [u8; 32],
    client_mac_key: [u8; 32],
    server_mac_key: [u8; 32],
}

struct KeyLen32;
impl KeyType for KeyLen32 {
    fn len(&self) -> usize {
        32
    }
}

struct PendingChallenge {
    server_sk: EphemeralPrivateKey,
    server_pk: Vec<u8>,
    salt: [u8; 32],
    client_node_id: NodeId,
    client_pk: Vec<u8>,
}

/// Host-side PAKE pairing session enforcing single-use, 2-minute TTL, and
/// 5-attempt rate limiting.
pub struct PakeHostSession {
    session_id: String,
    code: String,
    host_fingerprint: String,
    created_at: Instant,
    ttl: Duration,
    attempts: u32,
    max_attempts: u32,
    consumed: bool,
    pending: Option<PendingChallenge>,
}

impl PakeHostSession {
    /// Create a new host PAKE session with a randomly generated 6-digit code,
    /// 2-minute TTL, and 5-attempt limit.
    pub fn new(host_fingerprint: impl Into<String>) -> Result<Self, PakeError> {
        let code = generate_six_digit_code()?;
        Ok(Self::with_code_and_config(
            code,
            host_fingerprint,
            DEFAULT_PAIRING_TTL,
            DEFAULT_MAX_ATTEMPTS,
            Instant::now(),
        ))
    }

    /// Create a host PAKE session with explicit code, TTL, max attempts, and creation timestamp.
    pub fn with_code_and_config(
        code: impl Into<String>,
        host_fingerprint: impl Into<String>,
        ttl: Duration,
        max_attempts: u32,
        created_at: Instant,
    ) -> Self {
        Self {
            session_id: Uuid::new_v4().to_string(),
            code: code.into(),
            host_fingerprint: host_fingerprint.into(),
            created_at,
            ttl,
            attempts: 0,
            max_attempts,
            consumed: false,
            pending: None,
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn code(&self) -> &str {
        &self.code
    }

    pub fn host_fingerprint(&self) -> &str {
        &self.host_fingerprint
    }

    pub fn attempts(&self) -> u32 {
        self.attempts
    }

    pub fn is_consumed(&self) -> bool {
        self.consumed
    }

    /// Handle `PakeClientHello` and issue a fresh ephemeral P-256 challenge.
    pub fn accept_hello(&mut self, hello: &PakeClientHello) -> Result<PakeServerChallenge, PakeError> {
        self.accept_hello_at(hello, Instant::now())
    }

    /// Time-injectable variant of [`Self::accept_hello`] for deterministic testing.
    pub fn accept_hello_at(
        &mut self,
        hello: &PakeClientHello,
        now: Instant,
    ) -> Result<PakeServerChallenge, PakeError> {
        self.check_preconditions(now)?;
        if hello.session_id != self.session_id {
            return Err(PakeError::SessionMismatch);
        }

        let rng = SystemRandom::new();
        let server_sk = EphemeralPrivateKey::generate(&ECDH_P256, &rng)
            .map_err(|_| PakeError::Crypto("failed to generate server P-256 key".into()))?;
        let server_pk_bytes = server_sk
            .compute_public_key()
            .map_err(|_| PakeError::Crypto("failed to compute server public key".into()))?;
        let server_pk = server_pk_bytes.as_ref().to_vec();

        let mut salt = [0u8; 32];
        rng.fill(&mut salt)
            .map_err(|_| PakeError::Crypto("failed to generate PAKE salt".into()))?;

        self.pending = Some(PendingChallenge {
            server_sk,
            server_pk: server_pk.clone(),
            salt,
            client_node_id: hello.client_node_id.clone(),
            client_pk: hello.client_ephemeral_pk.clone(),
        });

        Ok(PakeServerChallenge {
            session_id: self.session_id.clone(),
            host_fingerprint: self.host_fingerprint.clone(),
            server_ephemeral_pk: server_pk,
            salt,
        })
    }

    /// Verify the joiner's key-confirmation MAC and consume the session on success.
    pub fn verify_confirm(
        &mut self,
        confirm: &PakeClientConfirm,
    ) -> Result<(PakeServerConfirm, PakeSessionKey), PakeError> {
        self.verify_confirm_at(confirm, Instant::now())
    }

    /// Time-injectable variant of [`Self::verify_confirm`] for deterministic testing.
    pub fn verify_confirm_at(
        &mut self,
        confirm: &PakeClientConfirm,
        now: Instant,
    ) -> Result<(PakeServerConfirm, PakeSessionKey), PakeError> {
        self.check_preconditions(now)?;
        if confirm.session_id != self.session_id {
            return Err(PakeError::SessionMismatch);
        }

        let pending = self
            .pending
            .take()
            .ok_or_else(|| PakeError::Crypto("no active challenge for confirmation".into()))?;

        if confirm.client_node_id != pending.client_node_id
            || confirm.client_ephemeral_pk != pending.client_pk
        {
            return Err(PakeError::Crypto("client confirmation does not match hello".into()));
        }

        self.attempts += 1;

        let peer_pk = UnparsedPublicKey::new(&ECDH_P256, &pending.client_pk);
        let shared = ring::agreement::agree_ephemeral(pending.server_sk, &peer_pk, |secret| {
            derive_pake_keys(
                secret,
                &pending.salt,
                &self.code,
                &self.host_fingerprint,
                &self.session_id,
                &pending.client_node_id,
                &pending.client_pk,
                &pending.server_pk,
            )
        })
        .map_err(|_| PakeError::Crypto("ECDH agreement failed".into()))??;

        let expected_client_mac = compute_mac(
            &shared.client_mac_key,
            b"mesh-pake-client-confirm",
            &self.session_id,
            &self.host_fingerprint,
        )?;

        if !constant_time_eq(&expected_client_mac, &confirm.client_mac) {
            warn!(
                session_id = %self.session_id,
                attempts = self.attempts,
                max_attempts = self.max_attempts,
                "PAKE key confirmation failed"
            );
            if self.attempts >= self.max_attempts {
                return Err(PakeError::RateLimited);
            }
            return Err(PakeError::InvalidCode);
        }

        self.consumed = true;
        let server_mac = compute_mac(
            &shared.server_mac_key,
            b"mesh-pake-server-confirm",
            &self.session_id,
            &self.host_fingerprint,
        )?;

        debug!(
            session_id = %self.session_id,
            client_node_id = %pending.client_node_id,
            "PAKE pairing verified and consumed"
        );

        Ok((
            PakeServerConfirm {
                session_id: self.session_id.clone(),
                server_mac,
            },
            PakeSessionKey(shared.session_key),
        ))
    }

    fn check_preconditions(&self, now: Instant) -> Result<(), PakeError> {
        if self.consumed {
            return Err(PakeError::AlreadyUsed);
        }
        if now.duration_since(self.created_at) > self.ttl {
            return Err(PakeError::Expired);
        }
        if self.attempts >= self.max_attempts {
            return Err(PakeError::RateLimited);
        }
        Ok(())
    }
}

/// Client-side PAKE state machine for a joining node.
pub struct PakeClient {
    session_id: String,
    client_node_id: NodeId,
    code: String,
    expected_host_fingerprint: String,
    client_sk: EphemeralPrivateKey,
    client_pk: Vec<u8>,
    expected_server_mac_key: Option<[u8; 32]>,
    session_key: Option<[u8; 32]>,
}

impl PakeClient {
    /// Start a client PAKE handshake targeting `session_id` and displaying
    /// `expected_host_fingerprint` from the host UI/QR code.
    pub fn start(
        session_id: impl Into<String>,
        client_node_id: NodeId,
        code: impl Into<String>,
        expected_host_fingerprint: impl Into<String>,
    ) -> Result<(Self, PakeClientHello), PakeError> {
        let session_id = session_id.into();
        let code = code.into();
        let expected_host_fingerprint = expected_host_fingerprint.into();

        let rng = SystemRandom::new();
        let client_sk = EphemeralPrivateKey::generate(&ECDH_P256, &rng)
            .map_err(|_| PakeError::Crypto("failed to generate client P-256 key".into()))?;
        let client_pk = client_sk
            .compute_public_key()
            .map_err(|_| PakeError::Crypto("failed to compute client public key".into()))?
            .as_ref()
            .to_vec();

        let hello = PakeClientHello {
            session_id: session_id.clone(),
            client_node_id: client_node_id.clone(),
            client_ephemeral_pk: client_pk.clone(),
        };

        let client = Self {
            session_id,
            client_node_id,
            code,
            expected_host_fingerprint,
            client_sk,
            client_pk,
            expected_server_mac_key: None,
            session_key: None,
        };
        Ok((client, hello))
    }

    /// Process the host's challenge, verify the host fingerprint, and produce
    /// the client key-confirmation message.
    pub fn respond(mut self, challenge: &PakeServerChallenge) -> Result<(Self, PakeClientConfirm), PakeError> {
        if challenge.session_id != self.session_id {
            return Err(PakeError::SessionMismatch);
        }
        if !challenge
            .host_fingerprint
            .eq_ignore_ascii_case(&self.expected_host_fingerprint)
        {
            return Err(PakeError::FingerprintMismatch);
        }

        let peer_pk = UnparsedPublicKey::new(&ECDH_P256, &challenge.server_ephemeral_pk);
        let session_id = self.session_id.clone();
        let code = self.code.clone();
        let host_fp = challenge.host_fingerprint.clone();
        let client_node_id = self.client_node_id.clone();
        let client_pk = self.client_pk.clone();
        let server_pk = challenge.server_ephemeral_pk.clone();

        let keys = ring::agreement::agree_ephemeral(self.client_sk, &peer_pk, |secret| {
            derive_pake_keys(
                secret,
                &challenge.salt,
                &code,
                &host_fp,
                &session_id,
                &client_node_id,
                &client_pk,
                &server_pk,
            )
        })
        .map_err(|_| PakeError::Crypto("ECDH agreement failed".into()))??;

        let client_mac = compute_mac(
            &keys.client_mac_key,
            b"mesh-pake-client-confirm",
            &self.session_id,
            &host_fp,
        )?;

        self.expected_server_mac_key = Some(keys.server_mac_key);
        self.session_key = Some(keys.session_key);

        let confirm = PakeClientConfirm {
            session_id: self.session_id.clone(),
            client_node_id: self.client_node_id.clone(),
            client_ephemeral_pk: self.client_pk.clone(),
            client_mac,
        };

        // Recreate dummy field? No, `client_sk` was moved into `agree_ephemeral`,
        // so return a finalized `PakeClientVerifier`!
        Ok((
            Self {
                session_id: self.session_id,
                client_node_id: self.client_node_id,
                code: self.code,
                expected_host_fingerprint: host_fp,
                // Generate unused placeholder? Better: separate `PakeClientPending` vs `PakeClientConfirmed`
                // Avoid extra keygen by using Option<EphemeralPrivateKey> or a dedicated `PakeClientConfirming`.
                client_sk: EphemeralPrivateKey::generate(&ECDH_P256, &SystemRandom::new())
                    .map_err(|_| PakeError::Crypto("rng failure".into()))?,
                client_pk: self.client_pk,
                expected_server_mac_key: Some(keys.server_mac_key),
                session_key: Some(keys.session_key),
            },
            confirm,
        ))
    }

    /// Verify the host's key-confirmation MAC and finalize the shared session key.
    pub fn finish(&self, server_confirm: &PakeServerConfirm) -> Result<PakeSessionKey, PakeError> {
        if server_confirm.session_id != self.session_id {
            return Err(PakeError::SessionMismatch);
        }
        let mac_key = self
            .expected_server_mac_key
            .ok_or_else(|| PakeError::Crypto("handshake not responded yet".into()))?;
        let session_key = self
            .session_key
            .ok_or_else(|| PakeError::Crypto("missing derived session key".into()))?;

        let expected = compute_mac(
            &mac_key,
            b"mesh-pake-server-confirm",
            &self.session_id,
            &self.expected_host_fingerprint,
        )?;

        if !constant_time_eq(&expected, &server_confirm.server_mac) {
            return Err(PakeError::InvalidCode);
        }

        Ok(PakeSessionKey(session_key))
    }
}

fn generate_six_digit_code() -> Result<String, PakeError> {
    let rng = SystemRandom::new();
    // Rejection sampling to avoid modulo bias on 0..1_000_000.
    let limit = (u32::MAX / 1_000_000) * 1_000_000;
    loop {
        let mut buf = [0u8; 4];
        rng.fill(&mut buf)
            .map_err(|_| PakeError::Crypto("CSPRNG failure".into()))?;
        let val = u32::from_le_bytes(buf);
        if val < limit {
            return Ok(format!("{:06}", val % 1_000_000));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn derive_pake_keys(
    ecdh_secret: &[u8],
    salt: &[u8; 32],
    code: &str,
    host_fingerprint: &str,
    session_id: &str,
    client_node_id: &NodeId,
    client_pk: &[u8],
    server_pk: &[u8],
) -> Result<DerivedKeys, PakeError> {
    let mut ikm = Vec::with_capacity(ecdh_secret.len() + code.len() + host_fingerprint.len() + 4);
    ikm.extend_from_slice(ecdh_secret);
    ikm.extend_from_slice(&(code.len() as u16).to_be_bytes());
    ikm.extend_from_slice(code.as_bytes());
    let fp_norm = host_fingerprint.to_ascii_lowercase();
    ikm.extend_from_slice(&(fp_norm.len() as u16).to_be_bytes());
    ikm.extend_from_slice(fp_norm.as_bytes());

    let prk = Salt::new(HKDF_SHA256, salt).extract(&ikm);

    let mut transcript = Vec::new();
    append_len_prefixed(&mut transcript, session_id.as_bytes());
    append_len_prefixed(&mut transcript, fp_norm.as_bytes());
    append_len_prefixed(&mut transcript, client_node_id.0.as_bytes());
    append_len_prefixed(&mut transcript, client_pk);
    append_len_prefixed(&mut transcript, server_pk);

    let session_key = expand_32(&prk, b"mesh-pake-session-v1", &transcript)?;
    let client_mac_key = expand_32(&prk, b"mesh-pake-client-mac-v1", &transcript)?;
    let server_mac_key = expand_32(&prk, b"mesh-pake-server-mac-v1", &transcript)?;

    Ok(DerivedKeys {
        session_key,
        client_mac_key,
        server_mac_key,
    })
}

fn expand_32(prk: &ring::hkdf::Prk, domain: &[u8], transcript: &[u8]) -> Result<[u8; 32], PakeError> {
    let info = [domain, transcript];
    let okm = prk
        .expand(&info, KeyLen32)
        .map_err(|_| PakeError::Crypto("HKDF expand failed".into()))?;
    let mut out = [0u8; 32];
    okm.fill(&mut out)
        .map_err(|_| PakeError::Crypto("HKDF fill failed".into()))?;
    Ok(out)
}

fn compute_mac(
    key: &[u8; 32],
    label: &[u8],
    session_id: &str,
    host_fingerprint: &str,
) -> Result<[u8; 32], PakeError> {
    let hmac_key = hmac::Key::new(hmac::HMAC_SHA256, key);
    let mut ctx = hmac::Context::with_key(&hmac_key);
    ctx.update(label);
    ctx.update(b"|");
    ctx.update(session_id.as_bytes());
    ctx.update(b"|");
    ctx.update(host_fingerprint.to_ascii_lowercase().as_bytes());
    let tag = ctx.sign();
    let mut out = [0u8; 32];
    let slice = tag.as_ref();
    if slice.len() != 32 {
        return Err(PakeError::Crypto("unexpected HMAC length".into()));
    }
    out.copy_from_slice(slice);
    Ok(out)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn append_len_prefixed(dst: &mut Vec<u8>, bytes: &[u8]) {
    dst.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    dst.extend_from_slice(bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_fp() -> &'static str {
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
    }

    #[test]
    fn valid_pair_derives_matching_session_keys_and_is_single_use() {
        let mut host = PakeHostSession::new(test_fp()).unwrap();
        let code = host.code().to_string();
        assert_eq!(code.len(), 6);
        assert!(code.chars().all(|c| c.is_ascii_digit()));

        let (client, hello) = PakeClient::start(
            host.session_id(),
            NodeId("joiner-1".into()),
            &code,
            test_fp(),
        )
        .unwrap();

        let challenge = host.accept_hello(&hello).unwrap();
        let (client, confirm) = client.respond(&challenge).unwrap();
        let (server_confirm, host_key) = host.verify_confirm(&confirm).unwrap();
        let client_key = client.finish(&server_confirm).unwrap();

        assert_eq!(host_key, client_key);
        assert!(host.is_consumed());

        // Replay / second attempt must fail with AlreadyUsed.
        let (_, hello2) = PakeClient::start(
            host.session_id(),
            NodeId("joiner-2".into()),
            &code,
            test_fp(),
        )
        .unwrap();
        assert_eq!(host.accept_hello(&hello2).unwrap_err(), PakeError::AlreadyUsed);
    }

    #[test]
    fn wrong_code_is_rejected() {
        let t0 = Instant::now();
        let mut host = PakeHostSession::with_code_and_config(
            "482910",
            test_fp(),
            DEFAULT_PAIRING_TTL,
            DEFAULT_MAX_ATTEMPTS,
            t0,
        );

        let (client, hello) = PakeClient::start(
            host.session_id(),
            NodeId("joiner-1".into()),
            "999999",
            test_fp(),
        )
        .unwrap();
        let challenge = host.accept_hello_at(&hello, t0).unwrap();
        let (_client, confirm) = client.respond(&challenge).unwrap();
        let err = host.verify_confirm_at(&confirm, t0).unwrap_err();
        assert_eq!(err, PakeError::InvalidCode);
        assert_eq!(host.attempts(), 1);
        assert!(!host.is_consumed());
    }

    #[test]
    fn expired_code_is_rejected() {
        let t0 = Instant::now();
        let mut host = PakeHostSession::with_code_and_config(
            "123456",
            test_fp(),
            Duration::from_secs(120),
            5,
            t0,
        );

        let (client, hello) = PakeClient::start(
            host.session_id(),
            NodeId("joiner-1".into()),
            "123456",
            test_fp(),
        )
        .unwrap();
        let t_expired = t0 + Duration::from_secs(121);
        assert_eq!(
            host.accept_hello_at(&hello, t_expired).unwrap_err(),
            PakeError::Expired
        );

        // Even if hello happened before expiry, confirm after expiry is rejected.
        let challenge = host.accept_hello_at(&hello, t0 + Duration::from_secs(10)).unwrap();
        let (_client, confirm) = client.respond(&challenge).unwrap();
        assert_eq!(
            host.verify_confirm_at(&confirm, t_expired).unwrap_err(),
            PakeError::Expired
        );
    }

    #[test]
    fn rate_limit_lockout_after_five_attempts() {
        let t0 = Instant::now();
        let mut host = PakeHostSession::with_code_and_config(
            "654321",
            test_fp(),
            DEFAULT_PAIRING_TTL,
            5,
            t0,
        );

        for attempt in 1..=5 {
            let (client, hello) = PakeClient::start(
                host.session_id(),
                NodeId("attacker".into()),
                "000000",
                test_fp(),
            )
            .unwrap();
            let challenge = host.accept_hello_at(&hello, t0).unwrap();
            let (_client, confirm) = client.respond(&challenge).unwrap();
            let err = host.verify_confirm_at(&confirm, t0).unwrap_err();
            if attempt < 5 {
                assert_eq!(err, PakeError::InvalidCode);
            } else {
                assert_eq!(err, PakeError::RateLimited);
            }
        }

        // Even the real code is now locked out!
        let (_client, hello_legit) = PakeClient::start(
            host.session_id(),
            NodeId("legit".into()),
            "654321",
            test_fp(),
        )
        .unwrap();
        assert_eq!(
            host.accept_hello_at(&hello_legit, t0).unwrap_err(),
            PakeError::RateLimited
        );
    }

    #[test]
    fn wrong_host_fingerprint_is_rejected_by_client() {
        let mut host = PakeHostSession::with_code_and_config(
            "111222",
            test_fp(),
            DEFAULT_PAIRING_TTL,
            DEFAULT_MAX_ATTEMPTS,
            Instant::now(),
        );
        let (client, hello) = PakeClient::start(
            host.session_id(),
            NodeId("joiner".into()),
            "111222",
            "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
        )
        .unwrap();
        let challenge = host.accept_hello(&hello).unwrap();
        let err = client.respond(&challenge).err().unwrap();
        assert_eq!(err, PakeError::FingerprintMismatch);
    }
}
