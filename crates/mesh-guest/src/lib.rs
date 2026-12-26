//! Runs a program that belongs to another laptop on this one, unmodified and
//! without installing it.
//!
//! The laptop that owns the job ([`owner`]) serves its files. The laptop that
//! runs it ([`runner`]) shows them as a drive whose contents are fetched the
//! moment the program opens them ([`disk`], [`projfs`], [`remote`]), starts the program
//! from there, and sends back its output as it appears and its files as they
//! are written.
#![cfg(windows)]

pub mod disk;
pub mod live;
pub mod owner;
pub mod projfs;
pub mod remote;
pub mod runner;

use serde::{Deserialize, Serialize};

/// Carries the job's token. A token opens the owner's files for one job only.
pub const TOKEN_HEADER: &str = "x-mesh-job";

/// Set for every guest program and whatever it starts, so that no agent sends
/// it on to yet another laptop.
pub const GUEST_MARK: &str = "MESH_GUEST";

/// Whether `path` is inside the folder guests' files are kept in.
pub fn in_store(path: &std::path::Path) -> bool {
    path.to_string_lossy().to_lowercase().contains(r"\meshguest\")
}

/// The folder itself. Kept very short: many tools look up a file's full path
/// and fail beyond 260 characters, and the owner's whole path comes after it.
pub fn store_folder() -> std::path::PathBuf {
    std::env::var_os("ProgramData")
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
        .join("MeshGuest")
}

/// What travels through the coordinator. The command line and environment do
/// not: they can hold secrets, so the runner asks the owner for them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ticket {
    pub owner_id: String,
    /// Addresses the owner may be reached at; the first to answer is used.
    pub addresses: Vec<String>,
    pub token: String,
}

/// The program exactly as it was started on the owner's laptop.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Command {
    pub exe: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub env: Vec<(String, String)>,
    /// It has a window, which must be shown on the owner's laptop.
    #[serde(default)]
    pub window: bool,
    /// The paused original on the owner's laptop, or zero.
    #[serde(default)]
    pub held: u32,
}

/// Whether this computer can run other laptops' programs.
pub fn available() -> bool {
    projfs::enabled()
}
