//! Mechanism routing: deciding *how* a task reaches another device.
//!
//! Mesh-Compute has several distinct mechanisms, and they are not
//! interchangeable. A video render splits into frame ranges that merge back
//! into one file; an LLM request is served by whichever device already holds
//! that model; a game cannot be split at all and only works as a streamed
//! session; a one-shot script is simply replayed somewhere else. Picking one
//! mechanism for everything either fails outright or silently produces the wrong
//! answer, so the choice is made from the workload's shape.
//!
//! This module is pure: it takes what is already known about the task and the
//! cluster and returns a decision. It performs no I/O and starts no processes,
//! which is what makes every rule below testable.
//!
//! The mechanisms, and when each applies:
//!
//! | Mechanism | Workload shape | What is split |
//! |---|---|---|
//! | `local` | the task is pinned to this device, or nothing else fits | nothing |
//! | `remote_single` | one replayable unit of work | nothing: the whole task moves |
//! | `distributed` | work has natural, mergeable parts (frames, shards, layers) | the parts |
//! | `remote_session` | interactive GPU work that cannot be replayed | nothing: pixels are streamed |
//!
//! `remote_single` is the important fallback. The user's requirement is explicit:
//! if a task cannot be split, give the whole thing to whichever device can
//! actually run it. That is not a degraded mode, it is the correct answer for
//! most real work.

use mesh_types::{ExecutionMode, NodeCapabilities, PlannerKind, Restartability, TaskClass};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// How much of the cluster a task can usefully occupy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitShape {
    /// No useful division exists; the whole task belongs on one device.
    Indivisible,
    /// Splits into independent pieces that merge back into one result.
    Chunked(PlannerKind),
    /// The model itself is split across devices by layer.
    LayerSplit,
}

impl SplitShape {
    /// The word the coordinator stores on a task and the UI shows.
    pub fn mechanism(&self) -> &'static str {
        match self {
            Self::Indivisible => "remote_single",
            Self::Chunked(_) => "distributed",
            Self::LayerSplit => "layer_split",
        }
    }
}

/// What the caller knows about the task before any device is chosen.
#[derive(Debug, Clone, Default)]
pub struct TaskShape {
    /// The classifier's verdict. `None` means the task was submitted directly
    /// and never classified, which is the normal case for framework jobs.
    pub class: Option<TaskClass>,
    pub restartability: Option<Restartability>,
    /// Workload name in the coordinator's vocabulary (`llm`, `render`, ...).
    pub workload: String,
    /// True when the payload declares a real chunk plan the submitter expects
    /// to be honoured. A `Chunkable` verdict without this is only a hint: the
    /// adapters produce the plan, and none exists until they are run.
    pub has_chunk_plan: bool,
    /// The task's declared VRAM requirement, when it has one.
    pub vram_required_bytes: u64,
    /// The task's declared memory requirement.
    pub memory_required_bytes: u64,
    /// True for jobs the user must watch and interact with (a game, a 3D
    /// scene). These cannot be replayed because their state lives in a window.
    pub interactive: bool,
}

/// Why the router chose what it chose. Carried back so a decision can be
/// explained in the UI instead of appearing arbitrary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MechanismDecision {
    pub mode: ExecutionMode,
    /// The word stored on the task: `local`, `remote_single`, `distributed`,
    /// `layer_split` or `remote_session`.
    pub mechanism: String,
    /// The node the whole task belongs on, for the non-distributed modes.
    pub target_node: Option<String>,
    /// One sentence a person can read.
    pub reason: String,
    /// Set when no device could run the task at all.
    pub blocked: bool,
}

/// Why routing could not produce a decision.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum RouteError {
    #[error("routing needs at least one candidate device")]
    NoCandidates,
}

/// Whether `caps` can hold this task at all, using the task's own declared
/// requirements and the device's currently free memory and VRAM.
///
/// This is deliberately a *fit* test, not a speed test: a device that cannot
/// hold the task is excluded, and the scheduler's cost model decides between
/// the ones that can. Free VRAM is used rather than total because two 8 GiB
/// cards with 7 GiB already in use are not a place to put a 6 GiB model.
///
/// VRAM must fit on a *single* card. Summing across cards would say yes to an
/// 8 GiB model on two 6 GiB cards, which cannot hold it without a layer split
/// across devices — a different mechanism, not this one.
pub fn device_fits(caps: &NodeCapabilities, shape: &TaskShape) -> bool {
    if caps.memory.available_bytes < shape.memory_required_bytes {
        return false;
    }
    if shape.vram_required_bytes > 0 {
        let best_card = caps
            .gpus
            .iter()
            .map(|g| g.available_vram_bytes)
            .max()
            .unwrap_or(0);
        if best_card < shape.vram_required_bytes {
            return false;
        }
    }
    true
}

/// A coarse 0-100 score for "which device should get the whole task".
///
/// Only used to order candidates that already fit, so it can stay crude: free
/// VRAM for GPU work, free memory and cores otherwise. A wrong ordering costs a
/// little time; a wrong *fit* test breaks the task, which is why that one is
/// exact.
pub fn device_score(caps: &NodeCapabilities, shape: &TaskShape) -> u64 {
    let free_vram: u64 = caps.gpus.iter().map(|g| g.available_vram_bytes).sum();
    let cores = u64::from(caps.cpu.logical_cores.max(1));
    let mem_gib = caps.memory.available_bytes / (1024 * 1024 * 1024);
    let mut score = cores * 2 + mem_gib;
    if shape.vram_required_bytes > 0 || shape.class == Some(TaskClass::B) {
        // GPU work is dominated by VRAM, so make it dominate the score too.
        score += (free_vram / (1024 * 1024 * 1024)) * 20;
    }
    score
}

/// Decide how this task should travel, given the devices that are currently
/// registered and their capabilities.
///
/// `self_node` is the submitting device's id. `candidates` maps node id to what
/// that node reported. The local node is included when it is in the map; it is
/// never silently excluded, because "run it here" is a legitimate answer.
pub fn route(
    shape: &TaskShape,
    self_node: &str,
    candidates: &[(String, NodeCapabilities)],
) -> Result<MechanismDecision, RouteError> {
    if candidates.is_empty() {
        return Err(RouteError::NoCandidates);
    }

    // 1. Pinned work never moves. OS processes, anti-cheat and device-bound
    //    drivers are not tasks that can be replayed elsewhere; moving them is
    //    how a machine gets bricked.
    if shape.class == Some(TaskClass::D)
        || shape.restartability == Some(Restartability::Pinned)
    {
        return Ok(MechanismDecision {
            mode: ExecutionMode::Local,
            mechanism: "local".into(),
            target_node: Some(self_node.to_string()),
            reason: "pinned to this device by its class; it must not be replayed elsewhere".into(),
            blocked: false,
        });
    }

    // 2. Interactive GPU work.
    //
    // Streaming a session - pixels out to the origin, input back - is not part
    // of this build. The honest disposition is therefore a whole-task run on
    // the best device, labelled as one, with the limitation stated rather than
    // hidden behind a `remote_session` verdict that would imply a stream. When
    // the transport exists this branch is where it belongs.
    if shape.interactive || shape.class == Some(TaskClass::C) {
        let best = best_fitting(candidates, shape);
        return Ok(match best.first() {
            Some((id, _)) if id == self_node => MechanismDecision {
                mode: ExecutionMode::Local,
                mechanism: "local".into(),
                target_node: Some(self_node.to_string()),
                reason: "interactive workload: it runs here. Session streaming is not \
                         available in this build, so it runs as a detached process."
                    .into(),
                blocked: false,
            },
            Some((id, _)) => MechanismDecision {
                mode: ExecutionMode::RemoteSingle,
                mechanism: "remote_single".into(),
                target_node: Some(id.clone()),
                reason: format!(
                    "interactive workload: `{id}` runs it as a detached process. Session \
                     streaming is not available in this build, so no pixels are returned."
                ),
                blocked: false,
            },
            None => MechanismDecision {
                mode: ExecutionMode::Local,
                mechanism: "local".into(),
                target_node: Some(self_node.to_string()),
                reason: "interactive workload, but no device reported the capacity to run it"
                    .into(),
                blocked: true,
            },
        });
    }

    // 3. Model serving. A model that fits on one device is served there; only
    //    when it fits nowhere alone does layer splitting make sense, and that
    //    is a different mechanism with real constraints of its own.
    // Model serving is one decision however the submitter spells it:
    // `distributed_llm` is the same question as `llm` - which card holds the
    // model - and used to fall through to the generic branch, where a model no
    // device could hold was described as "runs here" while nothing ran it.
    if shape.class == Some(TaskClass::B)
        || matches!(shape.workload.as_str(), "llm" | "distributed_llm" | "model_serving")
    {
        let fits = best_fitting(candidates, shape);
        let any_single = fits.first();
        let total_vram: u64 = candidates
            .iter()
            .map(|(_, c)| c.gpus.iter().map(|g| g.available_vram_bytes).sum::<u64>())
            .sum();
        // Serving a model on one card is the mechanism the user asked for: the
        // model that fits a single device is served there, and only work that
        // fits no single device is considered for a layer split. When a
        // requirement is declared *and* no single device holds it, splitting
        // would be worse than leaving it: it implies per-layer RPC that this
        // build does not run. So the honest answer is a whole-task placement on
        // the best device, or a block when nothing can hold the model.
        // Devices that export a llama.cpp RPC device. A split needs at least
        // two: one to hold the layers and one to hold the rest.
        let split_targets: Vec<&str> = candidates
            .iter()
            .filter(|(_, c)| c.rpc_endpoint.is_some())
            .map(|(id, _)| id.as_str())
            .collect();

        // `distributed_llm` is an explicit request for a split, so it is
        // answered directly rather than inferred from a VRAM shortfall.
        if shape.workload == "distributed_llm" {
            return Ok(if split_targets.len() >= 2 {
                MechanismDecision {
                    mode: ExecutionMode::Distributed,
                    mechanism: "layer_split".into(),
                    target_node: split_targets.first().map(|id| id.to_string()),
                    reason: format!(
                        "the model is split across {} devices: layers are divided between {} \
                         over llama.cpp's RPC backend, so no single device holds the whole model",
                        split_targets.len(),
                        split_targets.join(", ")
                    ),
                    blocked: false,
                }
            } else {
                MechanismDecision {
                    mode: ExecutionMode::Distributed,
                    mechanism: "layer_split".into(),
                    target_node: None,
                    reason: format!(
                        "a layer split needs at least two devices offering an RPC device, and \
                         {} do. Start llama.cpp's RPC server on another device in this room, or \
                         run the model whole on one device.",
                        if split_targets.is_empty() {
                            "none".to_string()
                        } else {
                            format!("only {}", split_targets.join(", "))
                        }
                    ),
                    blocked: true,
                }
            });
        }

        // The mechanism is what the task needs, not what is possible right
        // now: `blocked` answers the second question. A model no card can hold
        // needs a split whether or not a second split target is online.
        let needs_layer_split = any_single.is_none()
            && shape.vram_required_bytes > 0
            && total_vram >= shape.vram_required_bytes;
        return Ok(if needs_layer_split {
            // Naming the mechanism and deciding whether it can run are separate
            // questions. Leaving an unrunnable split unblocked queued work that
            // could never be claimed: it looked planned and never ran.
            // `blocked` is now false exactly when two devices offer a target.
            MechanismDecision {
                mode: ExecutionMode::Distributed,
                mechanism: "layer_split".into(),
                target_node: None,
                reason: format!(
                    "the model needs {} and fits no single card. Together the room has {} of \
                     VRAM, but a split needs two devices that offer an RPC device and {} do. \
                     Use a smaller model, or start llama.cpp's RPC server on another device.",
                    human_bytes(shape.vram_required_bytes),
                    human_bytes(total_vram),
                    split_targets.len()
                ),
                blocked: split_targets.len() < 2,
            }
        } else {
            match any_single {
                Some((id, _)) => MechanismDecision {
                    mode: if id == self_node {
                        ExecutionMode::Local
                    } else {
                        ExecutionMode::RemoteSingle
                    },
                    mechanism: if id == self_node { "local" } else { "remote_single" }.to_string(),
                    target_node: Some(id.clone()),
                    reason: format!(
                        "the model fits entirely on `{id}`, so it is served there rather than split"
                    ),
                    blocked: false,
                },
                None => MechanismDecision {
                    mode: ExecutionMode::Local,
                    mechanism: "local".into(),
                    target_node: Some(self_node.to_string()),
                    // A model no card holds cannot start anywhere in this
                    // room. State the size it needs so the user knows what to
                    // shrink or which GPU would be enough.
                    reason: if shape.vram_required_bytes > 0 {
                        format!(
                            "the model needs {} of VRAM and no device in this room has that much, \
                             so it cannot start until one joins that does",
                            human_bytes(shape.vram_required_bytes)
                        )
                    } else {
                        "no device reported capacity; the task runs here".to_string()
                    },
                    blocked: shape.vram_required_bytes > 0,
                },
            }
        });
    }

    // 4. Work with a real chunk plan is distributed. The plan must actually
    //    exist: a `Chunkable` verdict alone is a hint from the classifier, and
    //    claiming to distribute work that was never cut into parts would report
    //    parallelism that does not exist.
    if let Some(Restartability::Chunkable(kind)) = shape.restartability {
        if shape.has_chunk_plan {
            let capable: Vec<&(String, NodeCapabilities)> = candidates
                .iter()
                .filter(|(_, c)| device_fits(c, shape))
                .collect();
            return Ok(if capable.len() >= 2 {
                MechanismDecision {
                    mode: ExecutionMode::Distributed,
                    mechanism: "distributed".into(),
                    target_node: None,
                    reason: format!(
                        "splits into mergeable parts; {} devices fit and will share the work",
                        capable.len()
                    ),
                    blocked: false,
                }
            } else if let Some((id, _)) = capable.first() {
                // One fitting device is a whole-task assignment, not a split.
                MechanismDecision {
                    mode: ExecutionMode::RemoteSingle,
                    mechanism: "remote_single".into(),
                    target_node: Some(id.clone()),
                    reason: "chunkable work, but only one device fits: the whole task goes there"
                        .into(),
                    blocked: false,
                }
            } else {
                MechanismDecision {
                    mode: ExecutionMode::Local,
                    mechanism: "local".into(),
                    target_node: Some(self_node.to_string()),
                    reason: "chunkable work, but no device can hold it".into(),
                    blocked: true,
                }
            });
        }
        // Fall through: a chunkable verdict with no plan is a single task.
        let _ = kind;
    }

    // 5. Everything else is one unit of work that moves whole. This is the
    //    general case, and it is the answer for scripts, compilers, framework
    //    jobs and anything the classifier does not recognise.
    let best = best_fitting(candidates, shape);
    Ok(match best.first() {
        Some((id, _)) if id == self_node => MechanismDecision {
            mode: ExecutionMode::Local,
            mechanism: "local".into(),
            target_node: Some(self_node.to_string()),
            reason: "this device is the best fit, so the task runs here".into(),
            blocked: false,
        },
        Some((id, _)) => MechanismDecision {
            mode: ExecutionMode::RemoteSingle,
            mechanism: "remote_single".into(),
            target_node: Some(id.clone()),
            reason: format!(
                "a single indivisible unit of work: the whole task moves to `{id}`, the best fit"
            ),
            blocked: false,
        },
        None => MechanismDecision {
            mode: ExecutionMode::Local,
            mechanism: "local".into(),
            target_node: None,
            // `blocked` means nothing can run it, here or elsewhere. Saying
            // "so it runs here" would be the opposite of what happens.
            reason: "no device in this room, including this one, reported the capacity to \
                     run this task, so it cannot start until one joins that can"
                .into(),
            blocked: true,
        },
    })
}

/// Every candidate that can hold the task, best first.
fn best_fitting<'a>(
    candidates: &'a [(String, NodeCapabilities)],
    shape: &TaskShape,
) -> Vec<&'a (String, NodeCapabilities)> {
    let mut fitting: Vec<&(String, NodeCapabilities)> = candidates
        .iter()
        .filter(|(_, c)| device_fits(c, shape))
        .collect();
    fitting.sort_by_key(|(id, c)| (std::cmp::Reverse(device_score(c, shape)), id.clone()));
    fitting
}

/// The single best candidate by score, ignoring requirements.
fn pick_best<'a>(
    candidates: &'a [(String, NodeCapabilities)],
    shape: &TaskShape,
) -> Option<&'a (String, NodeCapabilities)> {
    candidates
        .iter()
        .max_by_key(|(_, c)| device_score(c, shape))
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mesh_types::{CpuResources, GpuResources, MemoryResources};

    fn device(id: &str, cores: u32, free_mem_gib: u64) -> (String, NodeCapabilities) {
        (
            id.to_string(),
            NodeCapabilities {
                cpu: CpuResources {
                    logical_cores: cores,
                    ..Default::default()
                },
                memory: MemoryResources {
                    available_bytes: free_mem_gib * 1024 * 1024 * 1024,
                    ..Default::default()
                },
                ..Default::default()
            },
        )
    }

    fn gpu_device(id: &str, cores: u32, free_mem_gib: u64, free_vram_gib: u64) -> (String, NodeCapabilities) {
        let (_, mut caps) = device(id, cores, free_mem_gib);
        caps.gpus = vec![GpuResources {
            backend: "cuda".into(),
            available_vram_bytes: free_vram_gib * 1024 * 1024 * 1024,
            total_vram_bytes: free_vram_gib * 1024 * 1024 * 1024,
            ..Default::default()
        }];
        (id.to_string(), caps)
    }

    #[test]
    fn a_pinned_task_never_leaves_its_device() {
        let cands = vec![device("origin", 4, 8), gpu_device("lab-1", 32, 64, 24)];
        let shape = TaskShape {
            class: Some(TaskClass::D),
            workload: "native".into(),
            ..Default::default()
        };
        let d = route(&shape, "origin", &cands).unwrap();
        assert_eq!(d.mode, ExecutionMode::Local);
        assert_eq!(d.target_node.as_deref(), Some("origin"));
    }

    #[test]
    fn an_indivisible_task_goes_whole_to_the_best_fit() {
        // The user's rule: if it cannot be split, give the whole thing to
        // whichever device can run it.
        let cands = vec![device("origin", 4, 8), device("lab-1", 32, 64)];
        let shape = TaskShape {
            class: Some(TaskClass::A1),
            workload: "native".into(),
            ..Default::default()
        };
        let d = route(&shape, "origin", &cands).unwrap();
        assert_eq!(d.mode, ExecutionMode::RemoteSingle);
        assert_eq!(d.mechanism, "remote_single");
        assert_eq!(d.target_node.as_deref(), Some("lab-1"));
        assert!(!d.blocked);
    }

    #[test]
    fn an_indivisible_task_too_large_for_the_peer_stays_home() {
        let cands = vec![device("origin", 32, 64), device("lab-1", 4, 2)];
        let shape = TaskShape {
            class: Some(TaskClass::A1),
            workload: "native".into(),
            memory_required_bytes: 32 * 1024 * 1024 * 1024,
            ..Default::default()
        };
        let d = route(&shape, "origin", &cands).unwrap();
        assert_eq!(d.mode, ExecutionMode::Local);
        assert_eq!(d.target_node.as_deref(), Some("origin"));
    }

    #[test]
    fn a_chunkable_verdict_without_a_plan_is_treated_as_one_task() {
        // Claiming to distribute work that was never cut into parts would report
        // parallelism that does not exist.
        let cands = vec![device("origin", 4, 8), device("lab-1", 32, 64)];
        let shape = TaskShape {
            class: Some(TaskClass::A2),
            restartability: Some(Restartability::Chunkable(PlannerKind::Ffmpeg)),
            has_chunk_plan: false,
            workload: "render".into(),
            ..Default::default()
        };
        let d = route(&shape, "origin", &cands).unwrap();
        assert_eq!(d.mechanism, "remote_single");
    }

    #[test]
    fn a_real_chunk_plan_across_two_fitting_devices_is_distributed() {
        let cands = vec![
            device("origin", 8, 16),
            device("lab-1", 32, 64),
            device("lab-2", 32, 64),
        ];
        let shape = TaskShape {
            class: Some(TaskClass::A2),
            restartability: Some(Restartability::Chunkable(PlannerKind::Ffmpeg)),
            has_chunk_plan: true,
            workload: "render".into(),
            ..Default::default()
        };
        let d = route(&shape, "origin", &cands).unwrap();
        assert_eq!(d.mode, ExecutionMode::Distributed);
        assert!(d.reason.contains('3'), "{}", d.reason);
    }

    #[test]
    fn a_chunk_plan_with_one_fitting_device_is_whole_task_placement() {
        let cands = vec![device("origin", 4, 4), device("lab-1", 32, 64)];
        let shape = TaskShape {
            class: Some(TaskClass::A2),
            restartability: Some(Restartability::Chunkable(PlannerKind::Ffmpeg)),
            has_chunk_plan: true,
            workload: "render".into(),
            memory_required_bytes: 32 * 1024 * 1024 * 1024,
            ..Default::default()
        };
        let d = route(&shape, "origin", &cands).unwrap();
        assert_eq!(d.mechanism, "remote_single");
        assert_eq!(d.target_node.as_deref(), Some("lab-1"));
    }

    #[test]
    fn an_interactive_task_is_placed_whole_without_pretending_to_stream() {
        let cands = vec![device("origin", 4, 8), gpu_device("lab-1", 16, 32, 12)];
        let shape = TaskShape {
            class: Some(TaskClass::C),
            interactive: true,
            workload: "remote_session".into(),
            ..Default::default()
        };
        let d = route(&shape, "origin", &cands).unwrap();
        // Streaming is not implemented, so the task is an ordinary remote run.
        // Claiming `remote_session` here would promise pixels that never arrive.
        assert_eq!(d.mode, ExecutionMode::RemoteSingle);
        assert_eq!(d.mechanism, "remote_single");
        assert_eq!(d.target_node.as_deref(), Some("lab-1"));
        assert!(!d.blocked);
        assert!(
            d.reason.contains("streaming is not available"),
            "the reason must state the limitation: {}",
            d.reason
        );
    }

    #[test]
    fn an_interactive_task_with_no_capable_device_is_blocked() {
        // Not an empty candidate list: `route` refuses that outright with
        // `NoCandidates`. The case that matters is a room whose devices are
        // present but too small, which must come back blocked rather than
        // queued.
        let cands = vec![device("origin", 2, 2)];
        let shape = TaskShape {
            class: Some(TaskClass::C),
            interactive: true,
            workload: "remote_session".into(),
            memory_required_bytes: 128 * 1024 * 1024 * 1024,
            ..Default::default()
        };
        let d = route(&shape, "origin", &cands).unwrap();
        assert!(d.blocked, "no device fits, so the task must be blocked");
        assert!(
            d.reason.contains("no device reported the capacity"),
            "the reason must explain why: {}",
            d.reason
        );
    }

    #[test]
    fn a_model_that_fits_one_device_is_served_there() {
        let cands = vec![
            device("origin", 8, 32),
            gpu_device("lab-1", 16, 64, 24),
            gpu_device("lab-2", 16, 64, 24),
        ];
        let shape = TaskShape {
            class: Some(TaskClass::B),
            workload: "llm".into(),
            vram_required_bytes: 8 * 1024 * 1024 * 1024,
            ..Default::default()
        };
        let d = route(&shape, "origin", &cands).unwrap();
        assert_eq!(d.mechanism, "remote_single");
        assert!(d.reason.contains("fits entirely"), "{}", d.reason);
    }

    #[test]
    fn distributed_llm_is_routed_as_model_serving_not_as_a_generic_task() {
        // The workload key a submitter actually sends. When this fell into the
        // generic branch the task was reported as "runs here" and never ran.
        let cands = vec![gpu_device("origin", 8, 32, 8), gpu_device("lab-1", 16, 64, 8)];
        let shape = TaskShape {
            workload: "distributed_llm".into(),
            vram_required_bytes: 60 * 1024 * 1024 * 1024,
            ..Default::default()
        };
        let d = route(&shape, "origin", &cands).unwrap();
        assert!(
            d.mechanism != "local" || d.blocked,
            "a model no card holds must not be answered as a plain local run: {d:?}"
        );
        // No device here exports an RPC device, so there is nothing to split
        // onto and the task must be blocked rather than queued forever.
        assert!(d.blocked, "no split target exists, so it must be blocked");
        assert!(
            d.reason.contains("RPC device"),
            "the reason must say what is missing: {}",
            d.reason
        );
    }

    #[test]
    fn a_blocked_generic_task_never_claims_it_runs_here() {
        let cands = vec![device("origin", 2, 2)];
        let shape = TaskShape {
            workload: "native".into(),
            memory_required_bytes: 512 * 1024 * 1024 * 1024,
            ..Default::default()
        };
        let d = route(&shape, "origin", &cands).unwrap();
        assert!(d.blocked);
        assert!(
            !d.reason.contains("runs here"),
            "a blocked task does not run: {}",
            d.reason
        );
    }

    #[test]
    fn a_model_too_large_for_one_device_is_blocked_when_no_device_offers_a_split() {
        let cands = vec![
            gpu_device("origin", 8, 32, 8),
            gpu_device("lab-1", 16, 64, 8),
            gpu_device("lab-2", 16, 64, 8),
        ];
        let shape = TaskShape {
            class: Some(TaskClass::B),
            workload: "llm".into(),
            vram_required_bytes: 20 * 1024 * 1024 * 1024,
            ..Default::default()
        };
        let d = route(&shape, "origin", &cands).unwrap();
        // Blocked, and for the real reason: an unblocked `layer_split` queued
        // work that `claim_fits` then refused, so it sat in PENDING for ever.
        assert_eq!(d.mechanism, "layer_split");
        assert_eq!(d.mode, ExecutionMode::Distributed);
        assert!(d.blocked, "no device offers an RPC device, so it must be blocked");
        assert!(
            d.reason.contains("RPC device"),
            "the reason must explain why: {}",
            d.reason
        );
    }

    #[test]
    fn distributed_llm_splits_across_two_devices_that_offer_an_rpc_device() {
        // The mechanism verified on real hardware: layers 0-12 on one RPC
        // device, 13-24 on another. Two devices that publish an endpoint are
        // enough, and the decision must name them.
        let mut a = gpu_device("origin", 8, 32, 8);
        a.1.rpc_endpoint = Some("10.0.0.2:50052".into());
        let mut b = gpu_device("lab-1", 16, 64, 8);
        b.1.rpc_endpoint = Some("10.0.0.3:50052".into());
        let cands = vec![a, b];

        let shape = TaskShape {
            workload: "distributed_llm".into(),
            vram_required_bytes: 60 * 1024 * 1024 * 1024,
            ..Default::default()
        };
        let d = route(&shape, "origin", &cands).unwrap();

        assert!(!d.blocked, "two split targets exist, so it can run: {}", d.reason);
        assert_eq!(d.mechanism, "layer_split");
        assert_eq!(d.mode, ExecutionMode::Distributed);
        assert!(d.reason.contains("origin"), "{}", d.reason);
        assert!(d.reason.contains("lab-1"), "{}", d.reason);
    }

    #[test]
    fn a_single_device_cannot_be_called_a_layer_split() {
        // One device holding every layer is a whole-task run, not a split, and
        // saying otherwise would claim parallelism that does not exist.
        let mut only = gpu_device("origin", 8, 32, 8);
        only.1.rpc_endpoint = Some("10.0.0.2:50052".into());
        let cands = vec![only];

        let shape = TaskShape {
            workload: "distributed_llm".into(),
            vram_required_bytes: 60 * 1024 * 1024 * 1024,
            ..Default::default()
        };
        let d = route(&shape, "origin", &cands).unwrap();

        assert!(d.blocked, "a split onto one device is not a split");
        assert!(
            d.reason.contains("only origin"),
            "the reason must name the single device: {}",
            d.reason
        );
    }

    #[test]
    fn a_model_that_fits_nowhere_at_all_is_blocked_not_faked() {
        let cands = vec![gpu_device("origin", 8, 32, 4), gpu_device("lab-1", 8, 32, 4)];
        let shape = TaskShape {
            class: Some(TaskClass::B),
            workload: "llm".into(),
            vram_required_bytes: 40 * 1024 * 1024 * 1024,
            ..Default::default()
        };
        let d = route(&shape, "origin", &cands).unwrap();
        assert!(d.blocked);
    }

    #[test]
    fn two_cards_are_measured_separately_not_pooled() {
        // A model needs one contiguous device. Two cards with 6 GiB free each
        // are not a place for an 8 GiB model, even though the sum is 12 GiB.
        let cands = vec![(
            "lab-1".to_string(),
            NodeCapabilities {
                gpus: vec![
                    GpuResources { available_vram_bytes: 6 * 1024 * 1024 * 1024, ..Default::default() },
                    GpuResources { available_vram_bytes: 6 * 1024 * 1024 * 1024, ..Default::default() },
                ],
                memory: MemoryResources { available_bytes: 64 * 1024 * 1024 * 1024, ..Default::default() },
                ..Default::default()
            },
        )];
        let shape = TaskShape {
            workload: "llm".into(),
            vram_required_bytes: 8 * 1024 * 1024 * 1024,
            ..Default::default()
        };
        assert!(!device_fits(&cands[0].1, &shape));
    }

    #[test]
    fn a_single_card_large_enough_still_fits() {
        let cands = vec![gpu_device("lab-1", 16, 64, 12)];
        let shape = TaskShape {
            workload: "llm".into(),
            vram_required_bytes: 8 * 1024 * 1024 * 1024,
            ..Default::default()
        };
        assert!(device_fits(&cands[0].1, &shape));
    }

    #[test]
    fn routing_with_no_devices_is_an_error_not_a_guess() {
        let shape = TaskShape::default();
        assert_eq!(route(&shape, "origin", &[]), Err(RouteError::NoCandidates));
    }

    #[test]
    fn an_unknown_workload_still_gets_a_whole_task_placement() {
        // "Any task on any platform" means unrecognised work must not dead-end.
        let cands = vec![device("origin", 4, 8), device("lab-1", 16, 32)];
        let shape = TaskShape {
            workload: "something-new".into(),
            ..Default::default()
        };
        let d = route(&shape, "origin", &cands).unwrap();
        assert_eq!(d.mode, ExecutionMode::RemoteSingle);
        assert!(!d.blocked);
    }
}
