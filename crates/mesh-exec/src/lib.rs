//! Worker sandboxed executor and PV-Lite environment virtualization for
//! Mesh-Compute v2.

// Retain workspace links to `mesh-winplat` and `mesh-cas` while allowing
// direct Win32/CAS backends when those crates are in scaffold state.
#[allow(unused_imports)]
use mesh_cas as _;
#[allow(unused_imports)]
use mesh_winplat as _;

pub mod executor;
pub mod pv_lite;
pub mod sandbox;

pub use executor::{
    Blake3CapabilityVerifier, CapabilityVerifier, CasBackend, ExecutionRequest, FencingGuard,
    LocalCasBackend, MerkleFileEntry, MerkleTreeManifest, OutputStreamKind, OutputStreamLine,
    PvFullConfig, TaskCapabilityToken, TaskResult, WorkerExecutor,
};
pub use pv_lite::{
    apply_outputs_atomically, build_path_map, capture_snapshot, capture_writes,
    check_sensitive_path, is_absolute_path_sensitive_tool, is_windows_system_path, rewrite_arg,
    rewrite_command, rewrite_path_str, AccessManifest, AccessManifestBuilder, ApplyReport,
    CapturedOutput, ConflictPolicy, ExcludedPathWarning, OutputSnapshot, SensitiveExclusionReason,
};
pub use sandbox::{
    build_firewall_rules, verify_jail_acl, AclVerificationReport, AlternateDesktopHandle,
    FirewallRuleSpec, IntegrityLevel, JobAccounting, NetworkAllowRule, NetworkPolicy,
    RestrictedTokenHandle, SandboxContext, SandboxJob, SandboxPolicy, TaskJail,
};

use thiserror::Error;

/// Errors produced by worker sandboxing, PV-Lite virtualization, or execution.
#[derive(Debug, Error)]
pub enum ExecError {
    #[error("invalid capability token: {0}")]
    InvalidCapability(String),
    #[error("stale or invalid fencing token: {0}")]
    StaleFencingToken(String),
    #[error("sandbox policy error: {0}")]
    Sandbox(String),
    #[error("Win32 API failure ({op}): {source}")]
    Win32 {
        op: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error("PV-Full injection forbidden: {0}")]
    PvFullForbidden(String),
    #[error("CAS error: {0}")]
    Cas(String),
    #[error("path mapping / traversal error: {0}")]
    InvalidPath(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
}
