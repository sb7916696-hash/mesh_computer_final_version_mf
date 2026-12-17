//! Phase 2 Content-Addressed Store (`mesh-cas`) for Mesh-Compute v2.
//!
//! Provides:
//! - [`store`]: Local disk BLAKE3 content-addressed store with atomic writes via
//!   `tempfile`, 20 GiB configurable LRU quota, `pin_models` eviction protection,
//!   and `BloomSummary` export.
//! - [`merkle`]: Bazel RE-style directory Merkle tree builder (`FileNode`,
//!   `DirNode` hashed with BLAKE3) excluding sensitive paths and
//!   `C:\Windows\System32`.
//! - [`chunker`]: FastCDC chunking (`fastcdc`) for files > 64 MiB (min 256 KiB,
//!   avg 1 MiB, max 4 MiB) producing verifiable chunk manifests.
//! - [`transfer`]: QUIC (`mesh/cas/1`) and async framed peer-to-peer blob fetch
//!   with BLAKE3 verification and corruption rejection.

pub mod chunker;
pub mod merkle;
pub mod store;
pub mod transfer;

use thiserror::Error;

/// Unified error type for `mesh-cas`.
#[derive(Debug, Error)]
pub enum CasError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("invalid BLAKE3 digest hex `{0}` (expected 64 lowercase hex chars)")]
    InvalidDigest(String),
    #[error("blob not found: {0}")]
    NotFound(String),
    #[error("BLAKE3 digest mismatch: expected {expected}, got {actual}")]
    DigestMismatch { expected: String, actual: String },
    #[error("CAS quota exceeded: need {needed} bytes, quota {quota} bytes")]
    QuotaExceeded { needed: u64, quota: u64 },
    #[error("excluded path cannot be ingested: {0}")]
    ExcludedPath(String),
    #[error("FastCDC chunking error: {0}")]
    Chunking(String),
    #[error("transfer protocol error: {0}")]
    Transfer(String),
    #[error("QUIC error: {0}")]
    Quic(#[from] mesh_net::quic::QuicError),
}
