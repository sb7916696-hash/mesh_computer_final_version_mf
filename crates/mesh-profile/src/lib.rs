//! Resource profiling, LLM memory modeling, online node speed calibration,
//! and progress extraction for Freeze-Decide-Resume in Mesh-Compute v2.

pub mod calibration;
pub mod llm_memory;
pub mod progress;
pub mod store;

pub use calibration::{CalibrationEntry, NodeCalibrationStore};
pub use llm_memory::{
    LlmMemoryEstimate, LlmMemoryParams, DEFAULT_COMPUTE_OVERHEAD_BYTES,
    SINGLE_DEVICE_VRAM_RESERVE_BYTES,
};
pub use progress::{
    evaluate_restart_vs_continue, FfmpegProgressExtractor, FileGrowthExtractor, ProgressExtractor,
    ProgressSource, ProgressUpdate, RestartDecisionInput, RestartDecisionOutcome,
    StdoutPercentExtractor,
};
pub use store::{
    anonymize_token, cold_start_prior, normalize_args, size_bucket_log2, AnonymizedProfile,
    MetricSummary, ProbeWindow, ProfileKey, ProfileStore, ProgressCurve, ProgressSample,
    ResourceProfile, RunObservation, TDigest, ADMISSION_SAFETY_MULTIPLIER,
};

use thiserror::Error;

/// Errors returned by `mesh-profile`.
#[derive(Debug, Error)]
pub enum ProfileError {
    #[error("invalid timing observation: {0}")]
    InvalidTiming(String),
    #[error("invalid memory model parameters: {0}")]
    InvalidMemoryModel(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
}
