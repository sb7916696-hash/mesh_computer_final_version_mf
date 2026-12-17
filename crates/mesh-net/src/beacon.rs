//! HMAC-SHA256 signed UDP discovery beacons (`ring::hmac`).
//!
//! Beacons carry room name, cluster_id, node_id, endpoint, nonce, and
//! timestamp. Unsigned beacons, tampered payloads, stale timestamps, or
//! beacons signed with the wrong room key are rejected.

use std::net::SocketAddr;
use std::time::{SystemTime, UNIX_EPOCH};

use mesh_types::{ClusterId, NodeId};
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::net::UdpSocket;
use tracing::{debug, warn};

/// Default clock skew / replay tolerance for beacons (30 seconds).
pub const DEFAULT_BEACON_MAX_SKEW_MS: u64 = 30_000;

/// Errors raised when signing, verifying, or transmitting discovery beacons.
#[derive(Debug, Error)]
pub enum BeaconError {
    #[error("missing beacon signature")]
    MissingSignature,
    #[error("invalid signature encoding")]
    InvalidSignatureEncoding,
    #[error("beacon HMAC verification failed (forged or wrong room key)")]
    InvalidSignature,
    #[error("beacon timestamp out of acceptable window (skew {skew_ms} ms > {max_skew_ms} ms)")]
    StaleTimestamp { skew_ms: u64, max_skew_ms: u64 },
    #[error("beacon serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("socket I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("CSPRNG failure")]
    Rng,
}

/// Discovery payload broadcast over UDP.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeaconPayload {
    pub room_name: String,
    pub cluster_id: ClusterId,
    pub node_id: NodeId,
    pub endpoint: String,
    pub nonce: String,
    pub timestamp_ms: u64,
}

impl BeaconPayload {
    /// Construct a new payload stamped with the current Unix epoch ms and a
    /// random 128-bit hex nonce.
    pub fn new(
        room_name: impl Into<String>,
        cluster_id: ClusterId,
        node_id: NodeId,
        endpoint: impl Into<String>,
    ) -> Result<Self, BeaconError> {
        let mut nonce_bytes = [0u8; 16];
        SystemRandom::new()
            .fill(&mut nonce_bytes)
            .map_err(|_| BeaconError::Rng)?;
        let nonce = hex_encode(&nonce_bytes);
        let timestamp_ms = current_unix_ms();

        Ok(Self {
            room_name: room_name.into(),
            cluster_id,
            node_id,
            endpoint: endpoint.into(),
            nonce,
            timestamp_ms,
        })
    }

    /// Canonical byte representation covered by the HMAC tag.
    fn canonical_bytes(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"mesh-beacon-v2|");
        append_field(&mut buf, self.room_name.as_bytes());
        append_field(&mut buf, self.cluster_id.0.as_bytes());
        append_field(&mut buf, self.node_id.0.as_bytes());
        append_field(&mut buf, self.endpoint.as_bytes());
        append_field(&mut buf, self.nonce.as_bytes());
        buf.extend_from_slice(&self.timestamp_ms.to_be_bytes());
        buf
    }
}

/// Wire envelope for a signed discovery beacon.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignedBeacon {
    pub payload: BeaconPayload,
    #[serde(default)]
    pub signature_hex: String,
}

/// Signs and verifies discovery beacons using a shared room HMAC-SHA256 key.
#[derive(Clone)]
pub struct BeaconSigner {
    key: hmac::Key,
}

impl std::fmt::Debug for BeaconSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BeaconSigner").finish_non_exhaustive()
    }
}

impl BeaconSigner {
    /// Create a signer/verifier from raw room key material.
    pub fn new(room_key: &[u8]) -> Self {
        Self {
            key: hmac::Key::new(hmac::HMAC_SHA256, room_key),
        }
    }

    /// Sign a [`BeaconPayload`] into a [`SignedBeacon`].
    pub fn sign(&self, payload: BeaconPayload) -> SignedBeacon {
        let canonical = payload.canonical_bytes();
        let tag = hmac::sign(&self.key, &canonical);
        SignedBeacon {
            payload,
            signature_hex: hex_encode(tag.as_ref()),
        }
    }

    /// Serialize a signed beacon directly to JSON bytes for UDP transmission.
    pub fn encode(&self, payload: BeaconPayload) -> Result<Vec<u8>, BeaconError> {
        let signed = self.sign(payload);
        Ok(serde_json::to_vec(&signed)?)
    }

    /// Verify a [`SignedBeacon`]'s HMAC signature and timestamp freshness.
    pub fn verify(
        &self,
        beacon: &SignedBeacon,
        max_clock_skew_ms: u64,
        now_ms: u64,
    ) -> Result<(), BeaconError> {
        if beacon.signature_hex.is_empty() {
            warn!("rejected unsigned discovery beacon");
            return Err(BeaconError::MissingSignature);
        }
        let sig_bytes =
            hex_decode(&beacon.signature_hex).ok_or(BeaconError::InvalidSignatureEncoding)?;
        let canonical = beacon.payload.canonical_bytes();
        hmac::verify(&self.key, &canonical, &sig_bytes).map_err(|_| {
            warn!(
                room_name = %beacon.payload.room_name,
                endpoint = %beacon.payload.endpoint,
                "rejected discovery beacon with invalid HMAC signature"
            );
            BeaconError::InvalidSignature
        })?;

        if max_clock_skew_ms > 0 {
            let skew_ms = now_ms.abs_diff(beacon.payload.timestamp_ms);
            if skew_ms > max_clock_skew_ms {
                return Err(BeaconError::StaleTimestamp {
                    skew_ms,
                    max_skew_ms: max_clock_skew_ms,
                });
            }
        }
        Ok(())
    }

    /// Decode JSON UDP bytes and verify signature + freshness.
    pub fn decode_and_verify(
        &self,
        raw: &[u8],
        max_clock_skew_ms: u64,
        now_ms: u64,
    ) -> Result<BeaconPayload, BeaconError> {
        let signed: SignedBeacon = serde_json::from_slice(raw)?;
        self.verify(&signed, max_clock_skew_ms, now_ms)?;
        debug!(
            room_name = %signed.payload.room_name,
            cluster_id = %signed.payload.cluster_id,
            endpoint = %signed.payload.endpoint,
            "verified signed discovery beacon"
        );
        Ok(signed.payload)
    }
}

/// Async UDP helper for sending and receiving authenticated beacons.
pub struct UdpBeaconTransport {
    socket: UdpSocket,
    signer: BeaconSigner,
}

impl UdpBeaconTransport {
    /// Bind a UDP socket at `bind_addr` with the given room `BeaconSigner`.
    pub async fn bind(bind_addr: SocketAddr, signer: BeaconSigner) -> Result<Self, BeaconError> {
        let socket = UdpSocket::bind(bind_addr).await?;
        socket.set_broadcast(true)?;
        Ok(Self { socket, signer })
    }

    pub fn local_addr(&self) -> Result<SocketAddr, BeaconError> {
        Ok(self.socket.local_addr()?)
    }

    /// Sign and send a beacon to `target`.
    pub async fn send_to(
        &self,
        payload: BeaconPayload,
        target: SocketAddr,
    ) -> Result<(), BeaconError> {
        let bytes = self.signer.encode(payload)?;
        self.socket.send_to(&bytes, target).await?;
        Ok(())
    }

    /// Receive the next UDP datagram and verify its HMAC signature.
    pub async fn recv_verified(
        &self,
        max_clock_skew_ms: u64,
    ) -> Result<(BeaconPayload, SocketAddr), BeaconError> {
        let mut buf = [0u8; 4096];
        let (n, from) = self.socket.recv_from(&mut buf).await?;
        let payload =
            self.signer
                .decode_and_verify(&buf[..n], max_clock_skew_ms, current_unix_ms())?;
        Ok((payload, from))
    }
}

/// Current Unix timestamp in milliseconds.
pub fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn append_field(dst: &mut Vec<u8>, bytes: &[u8]) {
    dst.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    dst.extend_from_slice(bytes);
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(s, "{:02x}", b);
    }
    s
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    for pair in bytes.as_chunks::<2>().0 {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_beacon_verifies_successfully() {
        let signer = BeaconSigner::new(b"super-secret-room-key-32-bytes!!");
        let payload = BeaconPayload::new(
            "Dharshan Lab",
            ClusterId("cluster-1".into()),
            NodeId("node-1".into()),
            "192.168.1.50:50051",
        )
        .unwrap();
        let now = payload.timestamp_ms;
        let encoded = signer.encode(payload.clone()).unwrap();
        let decoded = signer
            .decode_and_verify(&encoded, DEFAULT_BEACON_MAX_SKEW_MS, now)
            .unwrap();
        assert_eq!(decoded, payload);
    }

    #[test]
    fn unsigned_and_wrong_key_forged_beacons_are_rejected() {
        let real_signer = BeaconSigner::new(b"real-room-key");
        let attacker_signer = BeaconSigner::new(b"forged-attacker-key");
        let payload = BeaconPayload::new(
            "Lab",
            ClusterId("c1".into()),
            NodeId("n1".into()),
            "10.0.0.5:50051",
        )
        .unwrap();
        let now = payload.timestamp_ms;

        // 1. Unsigned beacon (empty signature_hex or omitted field)
        let unsigned_json = serde_json::to_vec(&SignedBeacon {
            payload: payload.clone(),
            signature_hex: String::new(),
        })
        .unwrap();
        assert!(matches!(
            real_signer.decode_and_verify(&unsigned_json, DEFAULT_BEACON_MAX_SKEW_MS, now),
            Err(BeaconError::MissingSignature)
        ));

        let raw_payload_only = serde_json::to_vec(&serde_json::json!({
            "payload": payload
        }))
        .unwrap();
        assert!(matches!(
            real_signer.decode_and_verify(&raw_payload_only, DEFAULT_BEACON_MAX_SKEW_MS, now),
            Err(BeaconError::MissingSignature)
        ));

        // 2. Wrong-key forged beacon
        let forged = attacker_signer.encode(payload.clone()).unwrap();
        assert!(matches!(
            real_signer.decode_and_verify(&forged, DEFAULT_BEACON_MAX_SKEW_MS, now),
            Err(BeaconError::InvalidSignature)
        ));

        // 3. Tampered payload with real signature
        let mut signed = real_signer.sign(payload);
        signed.payload.endpoint = "10.0.0.99:50051".into();
        let tampered = serde_json::to_vec(&signed).unwrap();
        assert!(matches!(
            real_signer.decode_and_verify(&tampered, DEFAULT_BEACON_MAX_SKEW_MS, now),
            Err(BeaconError::InvalidSignature)
        ));
    }

    #[test]
    fn stale_beacon_is_rejected() {
        let signer = BeaconSigner::new(b"room-key");
        let mut payload = BeaconPayload::new(
            "Lab",
            ClusterId("c1".into()),
            NodeId("n1".into()),
            "127.0.0.1:50051",
        )
        .unwrap();
        payload.timestamp_ms = 1_000_000;
        let encoded = signer.encode(payload).unwrap();
        let err = signer
            .decode_and_verify(&encoded, 30_000, 1_040_000)
            .unwrap_err();
        assert!(matches!(err, BeaconError::StaleTimestamp { .. }));
    }

    #[tokio::test]
    async fn udp_loopback_beacon_round_trip_rejects_forgery() {
        let room_key = b"loopback-room-secret";
        let rx_transport = UdpBeaconTransport::bind(
            "127.0.0.1:0".parse().unwrap(),
            BeaconSigner::new(room_key),
        )
        .await
        .unwrap();
        let rx_addr = rx_transport.local_addr().unwrap();

        let tx_forged = UdpBeaconTransport::bind(
            "127.0.0.1:0".parse().unwrap(),
            BeaconSigner::new(b"wrong-key"),
        )
        .await
        .unwrap();
        let forged_payload = BeaconPayload::new(
            "Lab",
            ClusterId("c1".into()),
            NodeId("evil".into()),
            "127.0.0.1:9999",
        )
        .unwrap();
        tx_forged.send_to(forged_payload, rx_addr).await.unwrap();
        assert!(matches!(
            rx_transport.recv_verified(DEFAULT_BEACON_MAX_SKEW_MS).await,
            Err(BeaconError::InvalidSignature)
        ));

        let tx_real = UdpBeaconTransport::bind(
            "127.0.0.1:0".parse().unwrap(),
            BeaconSigner::new(room_key),
        )
        .await
        .unwrap();
        let real_payload = BeaconPayload::new(
            "Lab",
            ClusterId("c1".into()),
            NodeId("good".into()),
            "127.0.0.1:50051",
        )
        .unwrap();
        tx_real.send_to(real_payload.clone(), rx_addr).await.unwrap();
        let (received, _) = rx_transport
            .recv_verified(DEFAULT_BEACON_MAX_SKEW_MS)
            .await
            .unwrap();
        assert_eq!(received, real_payload);
    }
}
