//! Phase 0 Security & QUIC Control/Data Plane for Mesh-Compute v2.
//!
//! Provides:
//! - [`ca`]: Room Certificate Authority (`rcgen`), short-lived ECDSA/Ed25519 node
//!   certificates bound to `node_id` and `room_id`, and mandatory mTLS `rustls`
//!   server/client configurations.
//! - [`pake`]: PAKE-based 6-digit pairing using ephemeral P-256 ECDH, HKDF-SHA256,
//!   and key-confirmation MACs bound to the 6-digit code and host fingerprint.
//! - [`beacon`]: HMAC-SHA256 signed UDP discovery beacons (`ring::hmac`).
//! - [`quic`]: `quinn` 0.11 mTLS QUIC endpoint builder for `mesh/cas/1`,
//!   `mesh/stream/1`, and `mesh/rpc/1`, plus `LinkMatrix` RTT/bandwidth tracking.

pub mod beacon;
pub mod ca;
pub mod pake;
pub mod quic;

use thiserror::Error;

/// Top-level error type for `mesh-net`.
#[derive(Debug, Error)]
pub enum NetError {
    #[error("CA / TLS error: {0}")]
    Ca(#[from] ca::CaError),
    #[error("PAKE pairing error: {0}")]
    Pake(#[from] pake::PakeError),
    #[error("beacon error: {0}")]
    Beacon(#[from] beacon::BeaconError),
    #[error("QUIC transport error: {0}")]
    Quic(#[from] quic::QuicError),
}
