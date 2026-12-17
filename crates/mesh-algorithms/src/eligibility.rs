use mesh_types::{EligibilityResult, NodeCandidate, TaskProfile};

#[derive(Debug, Default, Clone)]
pub struct EligibilityFilter {
    pub require_trusted: bool,
}

impl EligibilityFilter {
    pub fn new(require_trusted: bool) -> Self {
        Self { require_trusted }
    }

    pub fn is_eligible(&self, task: &TaskProfile, node: &NodeCandidate) -> EligibilityResult {
        let mut reasons = Vec::new();

        // Trust check
        if self.require_trusted && node.trust_state != mesh_types::TrustState::Trusted {
            reasons.push("node not trusted".into());
        }

        // Status check
        if node.status != mesh_types::NodeStatus::Online {
            reasons.push("node not online".into());
        }

        // Resource hard requirements
        let avail = &node.available;
        if task.requirements.cpu_millis > avail.cpu_millis {
            reasons.push(format!(
                "insufficient CPU: need {} have {}",
                task.requirements.cpu_millis, avail.cpu_millis
            ));
        }
        if task.requirements.memory_bytes > avail.memory_bytes {
            reasons.push(format!(
                "insufficient RAM: need {} have {}",
                task.requirements.memory_bytes, avail.memory_bytes
            ));
        }
        if task.requirements.vram_bytes > avail.vram_bytes {
            reasons.push(format!(
                "insufficient VRAM: need {} have {}",
                task.requirements.vram_bytes, avail.vram_bytes
            ));
        }
        if task.requirements.storage_bytes > avail.storage_bytes {
            reasons.push(format!(
                "insufficient storage: need {} have {}",
                task.requirements.storage_bytes, avail.storage_bytes
            ));
        }

        // GPU backend
        if task.requirements.gpu_required {
            let has_backend = node
                .capabilities
                .gpus
                .iter()
                .any(|g| {
                    task.requirements
                        .gpu_backend
                        .as_ref()
                        .map(|b| g.backend == *b)
                        .unwrap_or(true)
                });
            if !has_backend {
                reasons.push("required GPU backend not available".into());
            }
        }

        // OS / arch
        if !task.requirements.os_requirements.is_empty()
            && !task
                .requirements
                .os_requirements
                .iter()
                .any(|o| o == &node.capabilities.platform.os_name)
        {
            reasons.push("OS requirement not satisfied".into());
        }
        if !task.requirements.arch_requirements.is_empty()
            && !task
                .requirements
                .arch_requirements
                .iter()
                .any(|a| a == &node.capabilities.platform.architecture)
        {
            reasons.push("architecture requirement not satisfied".into());
        }

        // Runtime
        if let Some(rt) = &task.requirements.runtime_id {
            if !node.capabilities.runtimes.iter().any(|r| r == rt) {
                reasons.push(format!("runtime {} not available", rt));
            }
        }

        if reasons.is_empty() {
            EligibilityResult::eligible()
        } else {
            EligibilityResult {
                eligible: false,
                reasons,
            }
        }
    }
}
