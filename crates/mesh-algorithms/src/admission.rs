//! Local admission: should this node run the workload itself, or move it?
//!
//! The rules run in a fixed order so the recorded `constraint` is stable and
//! auditable:
//!
//! 1. can this build run the workload at all (`Refuse`),
//! 2. runtime, GPU/VRAM, memory, CPU, storage, thermal, power, concurrency,
//! 3. performance,
//! 4. local by default.
//!
//! Hard facts are checked before predictions so a task is never offloaded
//! because of a bad prediction when it could not have run here anyway.
//!
//! Nothing here performs I/O, and every number that appears in a reason is a
//! value the caller supplied or a value computed from those values. A
//! percentage is only printed when it was actually calculated.

use mesh_types::{
    AdmissionDecision, AdmissionPolicy, DonationPolicy, NodeCapabilities, TaskProfile,
    TaskRequirements, ThermalState, WorkloadType,
};

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// Absorbs floating-point rounding so a prediction of exactly the configured
/// threshold (e.g. 8500 ms vs 10000 ms = 15%) is treated as reaching it.
const SPEEDUP_EPSILON: f64 = 1e-6;

/// Final decision for a task this node was asked to run itself.
#[derive(Debug, Clone)]
pub struct AdmissionEngine {
    pub policy: AdmissionPolicy,
}

impl AdmissionEngine {
    pub fn new(policy: AdmissionPolicy) -> Self {
        Self { policy }
    }

    /// Decide whether the task runs here.
    ///
    /// `ctx` carries the two predictions the estimator produced: what the task
    /// would cost on this node, and the best cost the cluster offered. Either
    /// may be `None` when nothing is known yet.
    pub fn decide(
        &self,
        task: &TaskProfile,
        local: &NodeCapabilities,
        ctx: &AdmissionContext,
    ) -> AdmissionDecision {
        let policy = &self.policy;
        let req = &task.requirements;

        // 1. Workloads this build cannot execute at all.
        if let Some(reason) = unsupported_workload_reason(task.workload_type, local) {
            return finish(AdmissionDecision::refuse(reason), task, ctx);
        }

        // 2. Explicitly required runtime.
        if let Some(runtime) = &req.runtime_id {
            if !local.runtimes.iter().any(|r| r == runtime) {
                return finish(
                    AdmissionDecision::offload(
                        "runtime",
                        format!(
                            "needs the `{}` runtime, which this node does not provide ({})",
                            runtime,
                            describe_runtimes(local)
                        ),
                    ),
                    task,
                    ctx,
                );
            }
        }

        // 3. GPU and VRAM.
        if req.gpu_required || req.vram_bytes > 0 {
            let matching: Vec<&mesh_types::GpuResources> = local
                .gpus
                .iter()
                .filter(|g| match &req.gpu_backend {
                    Some(backend) => g.backend.eq_ignore_ascii_case(backend),
                    None => true,
                })
                .collect();

            if matching.is_empty() {
                if req.gpu_required {
                    let reason = match &req.gpu_backend {
                        Some(backend) if local.gpus.is_empty() => format!(
                            "requires a `{}` GPU but this node reports no GPU at all",
                            backend
                        ),
                        Some(backend) => format!(
                            "requires a `{}` GPU; this node has {}",
                            backend,
                            describe_gpus(local)
                        ),
                        None => "requires a GPU but this node reports none".to_string(),
                    };
                    return finish(AdmissionDecision::offload("gpu", reason), task, ctx);
                }
                return finish(
                    AdmissionDecision::offload(
                        "vram",
                        format!(
                            "needs {} GiB of VRAM but this node reports no GPU",
                            gib(req.vram_bytes)
                        ),
                    ),
                    task,
                    ctx,
                );
            }

            if req.vram_bytes > 0 {
                let best_free = matching
                    .iter()
                    .map(|g| g.available_vram_bytes.saturating_sub(policy.reserve_vram_bytes))
                    .max()
                    .unwrap_or(0);
                if best_free < req.vram_bytes {
                    return finish(
                        AdmissionDecision::offload(
                            "vram",
                            format!(
                                "needs {} GiB of VRAM but only {} GiB is free after the {} GiB reserve",
                                gib(req.vram_bytes),
                                gib(best_free),
                                gib(policy.reserve_vram_bytes)
                            ),
                        ),
                        task,
                        ctx,
                    );
                }
            }
        }

        // 4. Memory.
        let memory_free = local
            .memory
            .available_bytes
            .saturating_sub(policy.reserve_memory_bytes);
        if memory_free < req.memory_bytes {
            return finish(
                AdmissionDecision::offload(
                    "memory",
                    format!(
                        "needs {} GiB of RAM but only {} GiB is free after the {} GiB kept for the user ({} GiB reported available)",
                        gib(req.memory_bytes),
                        gib(memory_free),
                        gib(policy.reserve_memory_bytes),
                        gib(local.memory.available_bytes)
                    ),
                ),
                task,
                ctx,
            );
        }

        // 5. CPU.
        let cpu_usable = available_cpu_millis(local, policy.reserve_cpu_percent);
        if req.cpu_millis > cpu_usable {
            return finish(
                AdmissionDecision::offload(
                    "cpu",
                    format!(
                        "needs {} CPU-millis but only {} of the {} this node's {} logical cores provide are usable ({:.0}% in use, {:.0}% reserved for the user)",
                        req.cpu_millis,
                        cpu_usable,
                        local.cpu.logical_cores as u64 * 1000,
                        local.cpu.logical_cores,
                        clamp_percent(local.cpu.utilization_percent),
                        clamp_percent(policy.reserve_cpu_percent)
                    ),
                ),
                task,
                ctx,
            );
        }

        // 6. Storage.
        let storage_free = local
            .storage
            .available_bytes
            .saturating_sub(policy.reserve_storage_bytes);
        if req.storage_bytes > storage_free {
            return finish(
                AdmissionDecision::offload(
                    "storage",
                    format!(
                        "needs {} GiB of disk but only {} GiB is free after the {} GiB reserve",
                        gib(req.storage_bytes),
                        gib(storage_free),
                        gib(policy.reserve_storage_bytes)
                    ),
                ),
                task,
                ctx,
            );
        }

        // 7. Thermal.
        if let Some(reason) = thermal_reason(
            local.thermal.as_ref(),
            policy.max_thermal_c,
            policy.allow_when_throttled,
        ) {
            return finish(AdmissionDecision::offload("thermal", reason), task, ctx);
        }

        // 8. Power.
        if let Some(reason) = battery_reason(
            local.power.as_ref(),
            policy.allow_on_battery,
            policy.min_battery_percent,
        ) {
            return finish(AdmissionDecision::offload("battery", reason), task, ctx);
        }

        // 9. Concurrency.
        if ctx.active_tasks >= policy.max_concurrent_tasks {
            return finish(
                AdmissionDecision::offload(
                    "busy",
                    format!(
                        "already running {} task(s) here and the limit is {}",
                        ctx.active_tasks, policy.max_concurrent_tasks
                    ),
                ),
                task,
                ctx,
            );
        }

        // 10. Performance.
        let local_ms = ctx.local_estimate_ms.or(task.estimated_local_ms);
        let remote_ms = ctx.remote_estimate_ms.or(task.estimated_remote_ms);
        if let (Some(local_ms), Some(remote_ms)) = (local_ms, remote_ms) {
            if local_ms > 0 && remote_ms < local_ms {
                let speedup = 1.0 - (remote_ms as f64 / local_ms as f64);
                if speedup + SPEEDUP_EPSILON >= policy.min_speedup as f64 {
                    let mut decision = AdmissionDecision::offload(
                        "performance",
                        format!(
                            "predicted {:.0}% faster elsewhere ({} here vs {} remote)",
                            speedup * 100.0,
                            fmt_duration(local_ms),
                            fmt_duration(remote_ms)
                        ),
                    );
                    decision.predicted_speedup = Some(speedup as f32);
                    return finish(decision, task, ctx);
                }
                let mut decision = AdmissionDecision::local(format!(
                    "runs here in {} and the best remote estimate is {} — only {:.0}% faster, under the {:.0}% needed to justify moving it",
                    fmt_duration(local_ms),
                    fmt_duration(remote_ms),
                    speedup * 100.0,
                    policy.min_speedup * 100.0
                ));
                decision.estimated_local_ms = Some(local_ms);
                return decision;
            }
        }

        // 11. Nothing predicted better: run here and say what is tightest.
        let sentence = self.headroom_sentence(req, local);
        let is_igpu_only = !local.gpus.is_empty() && local.gpus.iter().all(|g| g.is_integrated);

        let mut decision = if (task.workload_type == WorkloadType::Interactive3D || task.workload_type == WorkloadType::Gaming) && is_igpu_only {
            let limitations = "Running on integrated GPU: stream configured at 720p/1080p 30-60 FPS with hardware video encoding.";
            AdmissionDecision::conditional(limitations, sentence)
        } else {
            AdmissionDecision::local(sentence)
        };

        let strategy = match task.workload_type {
            WorkloadType::Interactive3D | WorkloadType::Gaming | WorkloadType::RemoteSession => {
                mesh_types::ExecutionStrategy::InteractiveStreaming
            }
            WorkloadType::Render => mesh_types::ExecutionStrategy::OfflineBatch,
            WorkloadType::Simulation => mesh_types::ExecutionStrategy::Local,
            WorkloadType::FrameworkServer => mesh_types::ExecutionStrategy::Local,
            _ => mesh_types::ExecutionStrategy::Local,
        };
        decision.execution_strategy = Some(strategy);

        finish(decision, task, ctx)
    }

    /// Explain the headroom that decided a local run, naming the tightest
    /// resource. Called only after every hard check passed.
    fn headroom_sentence(&self, req: &TaskRequirements, local: &NodeCapabilities) -> String {
        let policy = &self.policy;
        let memory_free = local
            .memory
            .available_bytes
            .saturating_sub(policy.reserve_memory_bytes);
        let cpu_usable = available_cpu_millis(local, policy.reserve_cpu_percent);
        let storage_free = local
            .storage
            .available_bytes
            .saturating_sub(policy.reserve_storage_bytes);
        let vram_free = local
            .gpus
            .iter()
            .map(|g| g.available_vram_bytes.saturating_sub(policy.reserve_vram_bytes))
            .max()
            .unwrap_or(0);

        let candidates = [
            (ratio(req.memory_bytes, memory_free), "memory"),
            (ratio(req.cpu_millis, cpu_usable), "CPU"),
            (ratio(req.storage_bytes, storage_free), "storage"),
            (ratio(req.vram_bytes, vram_free), "VRAM"),
        ];
        let tightest = candidates
            .iter()
            .filter(|(r, _)| *r > 0.0)
            .fold(None::<&(f64, &str)>, |best, item| match best {
                Some(b) if b.0 >= item.0 => Some(b),
                _ => Some(item),
            });

        let headroom = match tightest {
            Some((share, name)) => format!(
                "the tightest resource is {} at {:.0}% of its free space",
                name,
                share * 100.0
            ),
            None => "no resource the task asks for is tight".to_string(),
        };

        format!(
            "runs locally: {} — {} GiB of RAM free after the {} GiB reserve ({} GiB needed), {} of {} CPU-millis usable ({}% in use, {}% reserved), {} GiB of storage free, and no remote estimate predicted a faster finish",
            headroom,
            gib(memory_free),
            gib(policy.reserve_memory_bytes),
            gib(req.memory_bytes),
            cpu_usable,
            local.cpu.logical_cores as u64 * 1000,
            clamp_percent(local.cpu.utilization_percent),
            clamp_percent(policy.reserve_cpu_percent),
            gib(storage_free)
        )
    }
}

impl Default for AdmissionEngine {
    fn default() -> Self {
        Self::new(AdmissionPolicy::default())
    }
}

/// Everything `decide` needs that is not on the task or the node report.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AdmissionContext {
    /// Tasks this origin is running right now.
    pub active_tasks: u32,
    /// Predicted completion on this node, from the completion estimator.
    pub local_estimate_ms: Option<u64>,
    /// Best predicted completion the cluster offered.
    pub remote_estimate_ms: Option<u64>,
}

/// Answer to "will this donor take someone else's workload?".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DonationDecision {
    pub accept: bool,
    pub reason: String,
}

impl DonationDecision {
    fn accept(reason: impl Into<String>) -> Self {
        Self {
            accept: true,
            reason: reason.into(),
        }
    }

    fn reject(reason: impl Into<String>) -> Self {
        Self {
            accept: false,
            reason: reason.into(),
        }
    }
}

/// Check whether this node should accept a *foreign* workload.
///
/// Donation uses the donor's own stricter reserves: the owner's machine must
/// stay usable. Every rejection names the measured value that failed.
pub fn donation_check(
    policy: &DonationPolicy,
    local: &NodeCapabilities,
    active_tasks: u32,
    requirements: &TaskRequirements,
) -> DonationDecision {
    if !policy.enabled {
        return DonationDecision::reject("donation is disabled on this node");
    }

    if let Some(runtime) = &requirements.runtime_id {
        if !local.runtimes.iter().any(|r| r == runtime) {
            return DonationDecision::reject(format!(
                "would need the `{}` runtime, which this donor does not provide ({})",
                runtime,
                describe_runtimes(local)
            ));
        }
    }

    let memory_free = local
        .memory
        .available_bytes
        .saturating_sub(policy.reserve_memory_bytes);
    if requirements.memory_bytes > memory_free {
        return DonationDecision::reject(format!(
            "needs {} GiB of RAM but the donor keeps {} GiB for its owner, leaving {} GiB",
            gib(requirements.memory_bytes),
            gib(policy.reserve_memory_bytes),
            gib(memory_free)
        ));
    }

    let cpu_usable = available_cpu_millis(local, policy.reserve_cpu_percent);
    if requirements.cpu_millis > cpu_usable {
        return DonationDecision::reject(format!(
            "needs {} CPU-millis but the donor only offers {} after its {:.0}% reserve",
            requirements.cpu_millis,
            cpu_usable,
            clamp_percent(policy.reserve_cpu_percent)
        ));
    }

    if requirements.gpu_required || requirements.vram_bytes > 0 {
        let matching: Vec<&mesh_types::GpuResources> = local
            .gpus
            .iter()
            .filter(|g| match &requirements.gpu_backend {
                Some(backend) => g.backend.eq_ignore_ascii_case(backend),
                None => true,
            })
            .collect();
        if matching.is_empty() && requirements.gpu_required {
            return DonationDecision::reject(match &requirements.gpu_backend {
                Some(backend) => format!(
                    "requires a `{}` GPU; this donor has {}",
                    backend,
                    describe_gpus(local)
                ),
                None => "requires a GPU but this donor reports none".to_string(),
            });
        }
        let free = matching
            .iter()
            .map(|g| g.available_vram_bytes)
            .max()
            .unwrap_or(0);
        if requirements.vram_bytes > free {
            return DonationDecision::reject(format!(
                "needs {} GiB of VRAM but only {} GiB is free on the donor's GPU",
                gib(requirements.vram_bytes),
                gib(free)
            ));
        }
    }

    if let Some(reason) = thermal_reason(
        local.thermal.as_ref(),
        policy.max_thermal_c,
        policy.allow_when_throttled,
    ) {
        return DonationDecision::reject(format!("donor {}", reason));
    }

    if let Some(reason) = battery_reason(
        local.power.as_ref(),
        policy.allow_on_battery,
        policy.min_battery_percent,
    ) {
        return DonationDecision::reject(format!("donor {}", reason));
    }

    if active_tasks >= policy.max_concurrent_tasks {
        return DonationDecision::reject(format!(
            "donor is already running {} task(s) and its limit is {}",
            active_tasks, policy.max_concurrent_tasks
        ));
    }

    let mut reason = format!(
        "accepts: {} GiB of RAM and {} CPU-millis stay free for the owner after the {:.0}% CPU reserve",
        gib(memory_free.saturating_sub(requirements.memory_bytes)),
        cpu_usable.saturating_sub(requirements.cpu_millis),
        clamp_percent(policy.reserve_cpu_percent)
    );
    if let Some(temp) = measured_temperature(local.thermal.as_ref()) {
        reason.push_str(&format!(
            ", and {:.1} C is under the {:.1} C donor limit",
            temp, policy.max_thermal_c
        ));
    }
    DonationDecision::accept(reason)
}

/// CPU millis a task may use right now, from cores and measured utilisation,
/// minus the reserve kept for the person at the keyboard.
///
/// `logical_cores * 1000 * (1 - utilization/100) * (1 - reserve/100)`.
pub fn available_cpu_millis(local: &NodeCapabilities, reserve_cpu_percent: f32) -> u64 {
    let cores = local.cpu.logical_cores as f64;
    let util = clamp_percent(local.cpu.utilization_percent) as f64;
    let reserve = clamp_percent(reserve_cpu_percent) as f64;
    let usable = cores * 1000.0 * (1.0 - util / 100.0) * (1.0 - reserve / 100.0);
    if !usable.is_finite() || usable <= 0.0 {
        0
    } else {
        usable.round() as u64
    }
}

/// Attach whatever local estimate the caller had, so the dashboard can show it.
fn finish(
    mut decision: AdmissionDecision,
    task: &TaskProfile,
    ctx: &AdmissionContext,
) -> AdmissionDecision {
    decision.estimated_local_ms = ctx.local_estimate_ms.or(task.estimated_local_ms);
    decision
}

/// Workloads that need a runtime this build may not ship at all.
fn unsupported_workload_reason(
    workload: WorkloadType,
    local: &NodeCapabilities,
) -> Option<String> {
    let (label, runtime) = match workload {
        WorkloadType::Wasm => ("wasm", "wasm"),
        WorkloadType::RemoteSession => ("remote desktop session", "remote-session"),
        WorkloadType::Gaming => ("gaming", "gaming"),
        _ => return None,
    };
    if local.runtimes.iter().any(|r| r == runtime) {
        return None;
    }
    Some(format!(
        "{} workloads require the `{}` runtime, which this node does not provide ({})",
        label,
        runtime,
        describe_runtimes(local)
    ))
}

/// Describe a thermal problem in one sentence, or nothing when it is fine.
fn thermal_reason(
    thermal: Option<&ThermalState>,
    max_c: f32,
    allow_when_throttled: bool,
) -> Option<String> {
    let thermal = thermal?;
    if let Some(temp) = thermal.max_temp_c {
        if temp > max_c {
            return Some(format!(
                "measures {:.1} C, above the {:.1} C limit for running work here",
                temp, max_c
            ));
        }
    }
    if thermal.throttled && !allow_when_throttled {
        return Some(match thermal.max_temp_c {
            Some(temp) => format!(
                "reports CPU/GPU throttling at {:.1} C and this node does not accept work while throttled",
                temp
            ),
            None => "reports CPU/GPU throttling and this node does not accept work while throttled"
                .to_string(),
        });
    }
    None
}

/// Describe a power problem in one sentence, or nothing when it is fine.
///
/// `on_battery && !charging && (!allow_on_battery || percent < min)`.
fn battery_reason(
    power: Option<&mesh_types::PowerState>,
    allow_on_battery: bool,
    min_battery_percent: f32,
) -> Option<String> {
    let power = power?;
    if !power.on_battery || power.charging {
        return None;
    }
    if !allow_on_battery {
        return Some(match power.battery_percent {
            Some(percent) => format!(
                "is on battery at {:.0}% and this node does not accept work while unplugged",
                percent
            ),
            None => "is on battery and this node does not accept work while unplugged".to_string(),
        });
    }
    if let Some(percent) = power.battery_percent {
        if percent < min_battery_percent {
            return Some(format!(
                "is on battery at {:.0}%, below the {:.0}% floor required before accepting work",
                percent, min_battery_percent
            ));
        }
    }
    None
}

fn measured_temperature(thermal: Option<&ThermalState>) -> Option<f32> {
    thermal.and_then(|t| t.max_temp_c)
}

fn describe_runtimes(local: &NodeCapabilities) -> String {
    if local.runtimes.is_empty() {
        "it reports no runtimes".to_string()
    } else {
        format!("it provides {}", local.runtimes.join(", "))
    }
}

fn describe_gpus(local: &NodeCapabilities) -> String {
    if local.gpus.is_empty() {
        return "no GPU".to_string();
    }
    local
        .gpus
        .iter()
        .map(|g| {
            if g.model.is_empty() {
                format!("a `{}` GPU", g.backend)
            } else {
                format!("{} ({})", g.model, g.backend)
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn clamp_percent(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 100.0)
    } else {
        0.0
    }
}

fn gib(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / GIB)
}

fn ratio(needed: u64, free: u64) -> f64 {
    if needed == 0 {
        0.0
    } else if free == 0 {
        1.0
    } else {
        (needed as f64 / free as f64).min(1.0)
    }
}

fn fmt_duration(ms: u64) -> String {
    if ms >= 60_000 {
        format!("{:.1} min", ms as f64 / 60_000.0)
    } else {
        format!("{:.1} s", ms as f64 / 1000.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mesh_types::{
        ClusterId, CpuResources, GpuResources, MemoryResources, NodeId, PowerState,
        PriorityClass, StorageResources, TaskId, ThermalState,
    };

    const GB: u64 = 1024 * 1024 * 1024;

    fn task(workload: WorkloadType, requirements: TaskRequirements) -> TaskProfile {
        TaskProfile {
            task_id: TaskId("t1".into()),
            cluster_id: ClusterId("c1".into()),
            submitter_node_id: NodeId("n0".into()),
            workload_type: workload,
            priority: PriorityClass::Normal,
            requirements,
            estimated_local_ms: None,
            estimated_remote_ms: None,
            deadline_ms: None,
            max_retries: 3,
            idempotency_key: None,
            created_at_ms: 0,
        }
    }

    fn node(runtimes: &[&str]) -> NodeCapabilities {
        NodeCapabilities {
            cpu: CpuResources {
                logical_cores: 16,
                physical_cores: 8,
                utilization_percent: 0.0,
                ..Default::default()
            },
            memory: MemoryResources {
                total_bytes: 32 * GB,
                available_bytes: 16 * GB,
                ..Default::default()
            },
            storage: StorageResources {
                available_bytes: 100 * GB,
                ..Default::default()
            },
            runtimes: runtimes.iter().map(|r| r.to_string()).collect(),
            ..Default::default()
        }
    }

    fn node_with_gpu(backend: &str, available_vram: u64) -> NodeCapabilities {
        let mut caps = node(&["native"]);
        caps.gpus.push(GpuResources {
            vendor: "test".into(),
            model: "Test GPU".into(),
            backend: backend.into(),
            total_vram_bytes: available_vram,
            available_vram_bytes: available_vram,
            ..Default::default()
        });
        caps
    }

    fn engine() -> AdmissionEngine {
        AdmissionEngine::new(AdmissionPolicy::default())
    }

    fn ctx() -> AdmissionContext {
        AdmissionContext::default()
    }

    #[test]
    fn offloads_when_memory_does_not_fit_after_reserve() {
        let mut caps = node(&["native"]);
        caps.memory.available_bytes = 13 * GB; // 11 GiB after the 2 GiB reserve
        let t = task(
            WorkloadType::Native,
            TaskRequirements {
                memory_bytes: 12 * GB,
                ..Default::default()
            },
        );
        let d = engine().decide(&t, &caps, &ctx());
        assert_eq!(d.constraint.as_deref(), Some("memory"));
        assert_eq!(d.outcome, mesh_types::AdmissionOutcome::Offload);
        assert!(d.reason.contains("12.0 GiB"), "{}", d.reason);
        assert!(d.reason.contains("11.0 GiB"), "{}", d.reason);
    }

    #[test]
    fn offloads_when_cpu_is_reserved_away() {
        // 16 cores * 1000 * (1 - 0%) * (1 - 25%) = 12000 usable millis.
        let caps = node(&["native"]);
        let t = task(
            WorkloadType::Native,
            TaskRequirements {
                cpu_millis: 13_000,
                ..Default::default()
            },
        );
        let d = engine().decide(&t, &caps, &ctx());
        assert_eq!(d.constraint.as_deref(), Some("cpu"));
        assert!(d.reason.contains("13000"), "{}", d.reason);
        assert!(d.reason.contains("12000"), "{}", d.reason);
    }

    #[test]
    fn offloads_when_vram_does_not_fit_after_reserve() {
        let caps = node_with_gpu("cuda", 4 * GB); // 3.5 GiB after the 512 MiB reserve
        let t = task(
            WorkloadType::Llm,
            TaskRequirements {
                gpu_required: true,
                gpu_backend: Some("cuda".into()),
                vram_bytes: 6 * GB,
                ..Default::default()
            },
        );
        let d = engine().decide(&t, &caps, &ctx());
        assert_eq!(d.constraint.as_deref(), Some("vram"));
        assert!(d.reason.contains("6.0 GiB"), "{}", d.reason);
        assert!(d.reason.contains("3.5 GiB"), "{}", d.reason);
    }

    #[test]
    fn offloads_when_gpu_backend_is_missing() {
        let caps = node_with_gpu("metal", 16 * GB);
        let t = task(
            WorkloadType::Llm,
            TaskRequirements {
                gpu_required: true,
                gpu_backend: Some("cuda".into()),
                ..Default::default()
            },
        );
        let d = engine().decide(&t, &caps, &ctx());
        assert_eq!(d.constraint.as_deref(), Some("gpu"));
        assert!(d.reason.contains("cuda"), "{}", d.reason);
    }

    #[test]
    fn offloads_when_required_runtime_is_absent() {
        let caps = node(&["native", "python"]);
        let t = task(
            WorkloadType::Python,
            TaskRequirements {
                runtime_id: Some("cuda12".into()),
                ..Default::default()
            },
        );
        let d = engine().decide(&t, &caps, &ctx());
        assert_eq!(d.constraint.as_deref(), Some("runtime"));
        assert!(d.reason.contains("cuda12"), "{}", d.reason);
    }

    #[test]
    fn offloads_when_storage_does_not_fit_after_reserve() {
        let caps = node(&["native"]); // 100 GiB - 5 GiB reserve = 95 GiB
        let t = task(
            WorkloadType::Render,
            TaskRequirements {
                storage_bytes: 96 * GB,
                ..Default::default()
            },
        );
        let d = engine().decide(&t, &caps, &ctx());
        assert_eq!(d.constraint.as_deref(), Some("storage"));
        assert!(d.reason.contains("96.0 GiB"), "{}", d.reason);
        assert!(d.reason.contains("95.0 GiB"), "{}", d.reason);
    }

    #[test]
    fn offloads_when_measured_temperature_is_above_limit() {
        let mut caps = node(&["native"]);
        caps.thermal = Some(ThermalState {
            max_temp_c: Some(91.5),
            throttled: false,
            source: "test".into(),
        });
        let t = task(WorkloadType::Native, TaskRequirements::default());
        let d = engine().decide(&t, &caps, &ctx());
        assert_eq!(d.constraint.as_deref(), Some("thermal"));
        assert!(d.reason.contains("91.5"), "{}", d.reason);
        assert!(d.reason.contains("85.0"), "{}", d.reason);
    }

    #[test]
    fn offloads_when_throttled_and_policy_refuses_it() {
        let mut caps = node(&["native"]);
        caps.thermal = Some(ThermalState {
            max_temp_c: Some(70.0),
            throttled: true,
            source: "test".into(),
        });
        let t = task(WorkloadType::Native, TaskRequirements::default());
        let d = engine().decide(&t, &caps, &ctx());
        assert_eq!(d.constraint.as_deref(), Some("thermal"));
        assert!(d.reason.contains("throttl"), "{}", d.reason);
    }

    #[test]
    fn offloads_when_on_battery_below_floor() {
        let mut caps = node(&["native"]);
        caps.power = Some(PowerState {
            on_battery: true,
            charging: false,
            battery_percent: Some(21.0),
            seconds_remaining: Some(1200),
            source: "test".into(),
        });
        let t = task(WorkloadType::Native, TaskRequirements::default());
        let d = engine().decide(&t, &caps, &ctx());
        assert_eq!(d.constraint.as_deref(), Some("battery"));
        assert!(d.reason.contains("21%"), "{}", d.reason);
        assert!(d.reason.contains("30%"), "{}", d.reason);
    }

    #[test]
    fn charging_battery_does_not_block_work() {
        let mut caps = node(&["native"]);
        caps.power = Some(PowerState {
            on_battery: true,
            charging: true,
            battery_percent: Some(12.0),
            seconds_remaining: None,
            source: "test".into(),
        });
        let t = task(WorkloadType::Native, TaskRequirements::default());
        let d = engine().decide(&t, &caps, &ctx());
        assert_eq!(d.outcome, mesh_types::AdmissionOutcome::RunLocal);
    }

    #[test]
    fn offloads_when_concurrency_limit_is_reached() {
        let caps = node(&["native"]);
        let t = task(WorkloadType::Native, TaskRequirements::default());
        let busy = AdmissionContext {
            active_tasks: 4,
            local_estimate_ms: None,
            remote_estimate_ms: None,
        };
        let d = engine().decide(&t, &caps, &busy);
        assert_eq!(d.constraint.as_deref(), Some("busy"));
        assert!(d.reason.contains("4 task(s)"), "{}", d.reason);
    }

    #[test]
    fn refuses_workloads_this_build_cannot_run() {
        let caps = node(&["native", "python"]);
        let t = task(WorkloadType::Gaming, TaskRequirements::default());
        let d = engine().decide(&t, &caps, &ctx());
        assert_eq!(d.outcome, mesh_types::AdmissionOutcome::Refuse);
        assert!(d.reason.contains("gaming"), "{}", d.reason);
        assert!(d.reason.contains("runtime"), "{}", d.reason);
    }

    #[test]
    fn runtime_makes_wasm_runnable_instead_of_refused() {
        let caps = node(&["native", "wasm"]);
        let t = task(WorkloadType::Wasm, TaskRequirements::default());
        let d = engine().decide(&t, &caps, &ctx());
        assert_ne!(d.outcome, mesh_types::AdmissionOutcome::Refuse);
    }

    #[test]
    fn fifteen_percent_faster_offloads_and_fourteen_does_not() {
        let caps = node(&["native"]);
        let t = task(
            WorkloadType::Native,
            TaskRequirements {
                cpu_millis: 1000,
                memory_bytes: GB,
                ..Default::default()
            },
        );
        // 8500/10000 => exactly 15% faster: at the threshold, so offload.
        let at_threshold = AdmissionContext {
            active_tasks: 0,
            local_estimate_ms: Some(10_000),
            remote_estimate_ms: Some(8_500),
        };
        let d = engine().decide(&t, &caps, &at_threshold);
        assert_eq!(d.constraint.as_deref(), Some("performance"));
        let speedup = d.predicted_speedup.expect("speedup computed");
        assert!((speedup - 0.15).abs() < 1e-6, "speedup was {speedup}");
        assert!(d.reason.contains("15%"), "{}", d.reason);

        // 8600/10000 => 14% faster: below the threshold, so keep it.
        let below = AdmissionContext {
            active_tasks: 0,
            local_estimate_ms: Some(10_000),
            remote_estimate_ms: Some(8_600),
        };
        let d = engine().decide(&t, &caps, &below);
        assert_eq!(d.outcome, mesh_types::AdmissionOutcome::RunLocal);
        assert!(d.reason.contains("14%"), "{}", d.reason);
        assert!(d.reason.contains("15%"), "{}", d.reason);
        assert_eq!(d.estimated_local_ms, Some(10_000));
    }

    #[test]
    fn no_remote_estimate_runs_local_with_the_headroom_sentence() {
        let caps = node(&["native"]);
        let t = task(
            WorkloadType::Native,
            TaskRequirements {
                cpu_millis: 4000,
                memory_bytes: 8 * GB,
                ..Default::default()
            },
        );
        let d = engine().decide(&t, &caps, &ctx());
        assert_eq!(d.outcome, mesh_types::AdmissionOutcome::RunLocal);
        assert_eq!(d.constraint, None);
        assert!(d.reason.contains("tightest resource"), "{}", d.reason);
        assert!(d.reason.contains("CPU-millis"), "{}", d.reason);
        assert!(d.reason.contains("no remote estimate"), "{}", d.reason);
    }

    #[test]
    fn performance_is_ignored_when_local_is_already_cheaper() {
        let caps = node(&["native"]);
        let t = task(WorkloadType::Native, TaskRequirements::default());
        let slower_remote = AdmissionContext {
            active_tasks: 0,
            local_estimate_ms: Some(4_000),
            remote_estimate_ms: Some(9_000),
        };
        let d = engine().decide(&t, &caps, &slower_remote);
        assert_eq!(d.outcome, mesh_types::AdmissionOutcome::RunLocal);
    }

    #[test]
    fn donor_accepts_a_task_that_fits_its_stricter_reserves() {
        // 16 cores at 10% => 14400 millis, minus the 40% donor reserve = 8640.
        let mut caps = node(&["native"]);
        caps.cpu.utilization_percent = 10.0;
        let req = TaskRequirements {
            cpu_millis: 4000,
            memory_bytes: 8 * GB,
            runtime_id: Some("native".into()),
            ..Default::default()
        };
        let d = donation_check(&DonationPolicy::default(), &caps, 0, &req);
        assert!(d.accept, "{}", d.reason);
        assert!(d.reason.contains("4640"), "{}", d.reason);
    }

    #[test]
    fn donor_rejects_when_disabled_runtime_missing_busy_or_low_battery() {
        let caps = node(&["native"]);
        let req = TaskRequirements {
            runtime_id: Some("python".into()),
            ..Default::default()
        };
        let disabled = DonationPolicy {
            enabled: false,
            ..Default::default()
        };
        assert!(!donation_check(&disabled, &caps, 0, &req).accept);

        let req = TaskRequirements::default();
        let busy = donation_check(&DonationPolicy::default(), &caps, 4, &req);
        assert!(!busy.accept);
        assert!(busy.reason.contains("limit is 4"), "{}", busy.reason);

        let mut laptop = node(&["native"]);
        laptop.power = Some(PowerState {
            on_battery: true,
            charging: false,
            battery_percent: Some(45.0),
            seconds_remaining: None,
            source: "test".into(),
        });
        // Battery use is allowed by default; an owner can switch it off.
        let plugged_only = DonationPolicy {
            allow_on_battery: false,
            ..DonationPolicy::default()
        };
        let d = donation_check(&plugged_only, &laptop, 0, &req);
        assert!(!d.accept);
        assert!(d.reason.contains("45%"), "{}", d.reason);
    }

    #[test]
    fn donor_reserves_more_cpu_than_an_origin_does() {
        let caps = node(&["native"]); // 16000 millis at 0% utilisation
        let req = TaskRequirements {
            cpu_millis: 11_000,
            ..Default::default()
        };
        // Origin reserve is 25% => 12000 usable, so the origin would take it.
        let origin = AdmissionEngine::default().decide(
            &task(WorkloadType::Native, req.clone()),
            &caps,
            &ctx(),
        );
        assert_eq!(origin.outcome, mesh_types::AdmissionOutcome::RunLocal);
        // Donor reserve is 40% => 9600 usable, so the donor refuses.
        let donor = donation_check(&DonationPolicy::default(), &caps, 0, &req);
        assert!(!donor.accept);
        assert!(donor.reason.contains("9600"), "{}", donor.reason);
    }

    #[test]
    fn available_cpu_millis_uses_cores_and_measured_utilisation() {
        let mut caps = node(&["native"]);
        caps.cpu.utilization_percent = 50.0;
        // 16000 * 0.5 * 0.75 = 6000
        assert_eq!(available_cpu_millis(&caps, 25.0), 6000);
        assert_eq!(available_cpu_millis(&caps, 0.0), 8000);
    }
}
