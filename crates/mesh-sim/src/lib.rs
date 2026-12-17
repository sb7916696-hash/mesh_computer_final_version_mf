//! Discrete-event simulator for Mesh-Compute v2 (`mesh-sim`).
//!
//! Replays synthetic and recorded JSON traces (mixed A1/A2/B/C workloads,
//! owner arrival/departure events, node churn, heterogeneous Wi-Fi vs wired
//! links) to compare Scheduler v2 against the baseline lowest-`estimated_ms`
//! scheduler.

pub mod engine;
pub mod trace;

pub use engine::{
    compare_v2_vs_baseline, run_simulation, ComparisonReport, SchedulerKind, SimulationReport,
};
pub use trace::{synthetic_mixed_trace, SimEvent, SimEventKind, SimNodeSpec, SimTrace};
