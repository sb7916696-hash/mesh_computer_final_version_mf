//! Universal Application Adapter Architecture for Mesh-Compute.
//!
//! Provides a standardized contract for detecting workloads, estimating resource
//! demands, validating hardware compatibility, managing execution strategies
//! (Local, Remote, Distributed, Streaming, ServerOffload), and coordinating
//! port forwarding for offloaded server applications.

use std::collections::HashMap;
use std::sync::Arc;

use mesh_types::{
    AdmissionDecision, ExecutionStrategy, NodeCapabilities, TaskRequirements, WorkloadType,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

pub mod questionnaire;

#[derive(Debug, Error)]
pub enum AdapterError {
    #[error("adapter error: {0}")]
    General(String),
    #[error("workload not supported by adapter `{adapter}`: {reason}")]
    Unsupported { adapter: String, reason: String },
    #[error("validation failed: {0}")]
    ValidationFailed(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

/// Unified task specification passed into adapters.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSpec {
    pub task_id: String,
    pub title: String,
    pub command: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub input_files: Vec<String>,
    pub output_globs: Vec<String>,
    pub environment: HashMap<String, String>,
    pub requested_strategy: Option<ExecutionStrategy>,
    pub port_forwarding: Option<PortForwardingSpec>,
    pub parameters: HashMap<String, String>,
}

impl Default for TaskSpec {
    fn default() -> Self {
        Self {
            task_id: Uuid::new_v4().to_string(),
            title: "Task".to_string(),
            command: String::new(),
            args: Vec::new(),
            cwd: ".".to_string(),
            input_files: Vec::new(),
            output_globs: vec!["**/*".to_string()],
            environment: HashMap::new(),
            requested_strategy: None,
            port_forwarding: None,
            parameters: HashMap::new(),
        }
    }
}

/// Specification for forwarding network ports for offloaded servers / services.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PortForwardingSpec {
    /// Remote port on the node executing the server (e.g. 3000, 8000, 5000).
    pub remote_port: u16,
    /// Local loopback port bound on the client machine (e.g. 3000).
    pub local_port: u16,
    /// Protocol: TCP (default) or UDP.
    pub protocol: String,
    /// Human-readable service label (e.g. "Node.js Backend", "FastAPI Service").
    pub service_label: String,
}

/// Unified execution plan returned by adapters.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionPlan {
    pub task_id: String,
    pub adapter_name: String,
    pub workload_type: WorkloadType,
    pub strategy: ExecutionStrategy,
    pub executable: String,
    pub args: Vec<String>,
    pub requirements: TaskRequirements,
    pub port_forwarding: Option<PortForwardingSpec>,
    pub checkpoint_supported: bool,
    pub distributed_partitions: Option<u32>,
    pub output_globs: Vec<String>,
    pub notes: Vec<String>,
}

/// Universal Adapter contract.
pub trait UniversalAdapter: Send + Sync {
    /// Distinct identifier of the adapter (e.g. "blender", "ffmpeg", "server_framework").
    fn name(&self) -> &str;

    /// Workload category this adapter governs.
    fn workload_type(&self) -> WorkloadType;

    /// Detect whether a task specification matches this adapter.
    fn detect(&self, spec: &TaskSpec) -> bool;

    /// Inspect and estimate required CPU, RAM, GPU, VRAM, and storage.
    fn inspect_requirements(&self, spec: &TaskSpec) -> TaskRequirements;

    /// Validate whether a candidate node meets hardware and runtime prerequisites.
    fn validate_compatibility(&self, spec: &TaskSpec, node: &NodeCapabilities) -> AdmissionDecision;

    /// Build a concrete execution plan for the selected execution strategy.
    fn build_plan(&self, spec: &TaskSpec, strategy: ExecutionStrategy) -> Result<ExecutionPlan, AdapterError>;
}

// ---------------------------------------------------------------------------
// 1. Blender Adapter (Rendering & 3D Animation)
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct BlenderAdapter;

impl UniversalAdapter for BlenderAdapter {
    fn name(&self) -> &str {
        "blender"
    }

    fn workload_type(&self) -> WorkloadType {
        WorkloadType::Render
    }

    fn detect(&self, spec: &TaskSpec) -> bool {
        spec.command.to_lowercase().contains("blender")
            || spec.args.iter().any(|a| a.ends_with(".blend"))
            || spec.input_files.iter().any(|f| f.ends_with(".blend"))
    }

    fn inspect_requirements(&self, spec: &TaskSpec) -> TaskRequirements {
        let is_gpu = spec.parameters.get("engine").map(|e| e.to_lowercase() == "cycles").unwrap_or(true);
        TaskRequirements {
            cpu_millis: 4000,
            memory_bytes: 4 * 1024 * 1024 * 1024, // 4 GiB
            vram_bytes: if is_gpu { 2 * 1024 * 1024 * 1024 } else { 0 }, // 2 GiB
            storage_bytes: 2 * 1024 * 1024 * 1024,
            gpu_required: is_gpu,
            gpu_backend: Some("optix, cuda, hip, oneapi".to_string()),
            os_requirements: Vec::new(),
            arch_requirements: Vec::new(),
            runtime_id: Some("render".to_string()),
            timeout_ms: Some(3600 * 1000),
        }
    }

    fn validate_compatibility(&self, spec: &TaskSpec, node: &NodeCapabilities) -> AdmissionDecision {
        let req = self.inspect_requirements(spec);
        if req.gpu_required && node.gpus.is_empty() {
            return AdmissionDecision::conditional(
                "No GPU available; fallback to CPU Cycles/EEVEE rendering",
                "Render will run using CPU cores with longer duration",
            );
        }
        if let Some(gpu) = node.gpus.first() {
            if gpu.is_integrated {
                return AdmissionDecision::conditional(
                    "Rendering on integrated GPU (Intel/AMD iGPU)",
                    "Shared system RAM will be utilized for scene geometry and textures",
                );
            }
        }
        AdmissionDecision::pass("Blender render compatible with host hardware")
    }

    fn build_plan(&self, spec: &TaskSpec, strategy: ExecutionStrategy) -> Result<ExecutionPlan, AdapterError> {
        let is_distributed = strategy == ExecutionStrategy::Distributed || strategy == ExecutionStrategy::OfflineBatch;
        let partitions = if is_distributed { Some(spec.parameters.get("frame_chunks").and_then(|c| c.parse().ok()).unwrap_or(4)) } else { None };

        Ok(ExecutionPlan {
            task_id: spec.task_id.clone(),
            adapter_name: self.name().to_string(),
            workload_type: self.workload_type(),
            strategy,
            executable: "blender".to_string(),
            args: spec.args.clone(),
            requirements: self.inspect_requirements(spec),
            port_forwarding: None,
            checkpoint_supported: true,
            distributed_partitions: partitions,
            output_globs: vec!["*.png".to_string(), "*.exr".to_string(), "*.mp4".to_string()],
            notes: vec![
                "Offline rendering supports contiguous frame partitioning".to_string(),
                "Output verification validates frame checksums and dimension consistency".to_string(),
            ],
        })
    }
}

// ---------------------------------------------------------------------------
// 2. FFmpeg Adapter (Video Transcoding & Processing)
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct FfmpegAdapter;

impl UniversalAdapter for FfmpegAdapter {
    fn name(&self) -> &str {
        "ffmpeg"
    }

    fn workload_type(&self) -> WorkloadType {
        WorkloadType::Render
    }

    fn detect(&self, spec: &TaskSpec) -> bool {
        spec.command.to_lowercase().contains("ffmpeg") || spec.command.to_lowercase().contains("handbrake")
    }

    fn inspect_requirements(&self, spec: &TaskSpec) -> TaskRequirements {
        let req_gpu = spec.args.iter().any(|a| a.contains("nvenc") || a.contains("qsv") || a.contains("amf"));
        TaskRequirements {
            cpu_millis: 2000,
            memory_bytes: 2 * 1024 * 1024 * 1024,
            vram_bytes: if req_gpu { 512 * 1024 * 1024 } else { 0 },
            storage_bytes: 5 * 1024 * 1024 * 1024,
            gpu_required: req_gpu,
            gpu_backend: None,
            os_requirements: Vec::new(),
            arch_requirements: Vec::new(),
            runtime_id: None,
            timeout_ms: Some(1800 * 1000),
        }
    }

    fn validate_compatibility(&self, _spec: &TaskSpec, node: &NodeCapabilities) -> AdmissionDecision {
        let has_qsv = node.gpus.iter().any(|g| g.hardware_encoders.iter().any(|e| e == "qsv"));
        let has_nvenc = node.gpus.iter().any(|g| g.hardware_encoders.iter().any(|e| e == "nvenc"));
        let has_amf = node.gpus.iter().any(|g| g.hardware_encoders.iter().any(|e| e == "amf"));

        if has_nvenc || has_qsv || has_amf {
            AdmissionDecision::pass("Hardware video encoder acceleration available")
        } else {
            AdmissionDecision::conditional(
                "Hardware encoder unavailable; using multi-threaded CPU libx264/libx265",
                "Video transcoding will proceed via CPU SIMD instructions",
            )
        }
    }

    fn build_plan(&self, spec: &TaskSpec, strategy: ExecutionStrategy) -> Result<ExecutionPlan, AdapterError> {
        Ok(ExecutionPlan {
            task_id: spec.task_id.clone(),
            adapter_name: self.name().to_string(),
            workload_type: self.workload_type(),
            strategy,
            executable: "ffmpeg".to_string(),
            args: spec.args.clone(),
            requirements: self.inspect_requirements(spec),
            port_forwarding: None,
            checkpoint_supported: false,
            distributed_partitions: None,
            output_globs: vec!["*.mp4".to_string(), "*.mkv".to_string(), "*.webm".to_string()],
            notes: vec!["Hardware video acceleration automatically maps to host vendor encoders".to_string()],
        })
    }
}

// ---------------------------------------------------------------------------
// 3. Framework & Server Offload Adapter (Node.js, Python, Docker, Web/APIs)
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct ServerFrameworkAdapter;

impl UniversalAdapter for ServerFrameworkAdapter {
    fn name(&self) -> &str {
        "server_framework"
    }

    fn workload_type(&self) -> WorkloadType {
        WorkloadType::FrameworkServer
    }

    fn detect(&self, spec: &TaskSpec) -> bool {
        let cmd = spec.command.to_lowercase();
        cmd.contains("npm")
            || cmd.contains("node")
            || cmd.contains("yarn")
            || cmd.contains("pnpm")
            || cmd.contains("uvicorn")
            || cmd.contains("gunicorn")
            || cmd.contains("flask")
            || cmd.contains("fastapi")
            || cmd.contains("docker")
            || cmd.contains("cargo run")
            || spec.port_forwarding.is_some()
    }

    fn inspect_requirements(&self, spec: &TaskSpec) -> TaskRequirements {
        let mem = spec.parameters.get("memory_mb").and_then(|m| m.parse().ok()).unwrap_or(2048) * 1024 * 1024;
        TaskRequirements {
            cpu_millis: 2000,
            memory_bytes: mem,
            vram_bytes: 0,
            storage_bytes: 2 * 1024 * 1024 * 1024,
            gpu_required: false,
            gpu_backend: None,
            os_requirements: Vec::new(),
            arch_requirements: Vec::new(),
            runtime_id: None,
            timeout_ms: None, // servers run persistently
        }
    }

    fn validate_compatibility(&self, spec: &TaskSpec, node: &NodeCapabilities) -> AdmissionDecision {
        let mem_free = node.memory.available_bytes;
        let req_mem = self.inspect_requirements(spec).memory_bytes;
        if mem_free < req_mem {
            AdmissionDecision::offload("memory", "Host RAM below reserve; offload dev server to available cluster node")
        } else {
            AdmissionDecision::pass("Node has sufficient headroom for background dev server")
        }
    }

    fn build_plan(&self, spec: &TaskSpec, _strategy: ExecutionStrategy) -> Result<ExecutionPlan, AdapterError> {
        let port_spec = spec.port_forwarding.clone().unwrap_or_else(|| {
            let detected_port = if spec.command.contains("uvicorn") || spec.command.contains("fastapi") {
                8000
            } else if spec.command.contains("flask") {
                5000
            } else {
                3000
            };
            PortForwardingSpec {
                remote_port: detected_port,
                local_port: detected_port,
                protocol: "tcp".to_string(),
                service_label: "Application Service".to_string(),
            }
        });

        Ok(ExecutionPlan {
            task_id: spec.task_id.clone(),
            adapter_name: self.name().to_string(),
            workload_type: self.workload_type(),
            strategy: ExecutionStrategy::ServerOffload,
            executable: spec.command.clone(),
            args: spec.args.clone(),
            requirements: self.inspect_requirements(spec),
            port_forwarding: Some(port_spec),
            checkpoint_supported: false,
            distributed_partitions: None,
            output_globs: vec!["logs/*.log".to_string()],
            notes: vec![
                "Service port securely tunneled over TCP from remote worker to client localhost".to_string(),
                "Client accesses http://localhost:<port> transparently while worker executes server".to_string(),
            ],
        })
    }
}

// ---------------------------------------------------------------------------
// 4. Scientific Simulation Adapter (FEA, CFD, Physics, Monte Carlo)
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct SimulationAdapter;

impl UniversalAdapter for SimulationAdapter {
    fn name(&self) -> &str {
        "simulation"
    }

    fn workload_type(&self) -> WorkloadType {
        WorkloadType::Simulation
    }

    fn detect(&self, spec: &TaskSpec) -> bool {
        let cmd = spec.command.to_lowercase();
        cmd.contains("calculix")
            || cmd.contains("ccx")
            || cmd.contains("openfoam")
            || cmd.contains("gromacs")
            || cmd.contains("gmx")
            || cmd.contains("lammps")
            || cmd.contains("simulation")
            || spec.parameters.contains_key("solver")
    }

    fn inspect_requirements(&self, spec: &TaskSpec) -> TaskRequirements {
        let cores = spec.parameters.get("cores").and_then(|c| c.parse().ok()).unwrap_or(8);
        TaskRequirements {
            cpu_millis: cores * 1000,
            memory_bytes: 8 * 1024 * 1024 * 1024, // 8 GiB RAM
            vram_bytes: 0,
            storage_bytes: 10 * 1024 * 1024 * 1024,
            gpu_required: false,
            gpu_backend: None,
            os_requirements: Vec::new(),
            arch_requirements: Vec::new(),
            runtime_id: None,
            timeout_ms: Some(7200 * 1000),
        }
    }

    fn validate_compatibility(&self, _spec: &TaskSpec, node: &NodeCapabilities) -> AdmissionDecision {
        if node.cpu.logical_cores < 4 {
            return AdmissionDecision::offload(
                "cpu",
                "Simulation requires high core density; host CPU insufficient for numerical solver convergence",
            );
        }
        AdmissionDecision::pass("High-performance CPU cores verified for scientific numerical simulation")
    }

    fn build_plan(&self, spec: &TaskSpec, strategy: ExecutionStrategy) -> Result<ExecutionPlan, AdapterError> {
        let use_mpi = spec.parameters.get("mpi").map(|m| m == "true").unwrap_or(false);
        Ok(ExecutionPlan {
            task_id: spec.task_id.clone(),
            adapter_name: self.name().to_string(),
            workload_type: self.workload_type(),
            strategy,
            executable: spec.command.clone(),
            args: spec.args.clone(),
            requirements: self.inspect_requirements(spec),
            port_forwarding: None,
            checkpoint_supported: true,
            distributed_partitions: if use_mpi { Some(2) } else { None },
            output_globs: vec!["*.dat".to_string(), "*.frd".to_string(), "*.csv".to_string(), "*.vtk".to_string()],
            notes: vec![
                "Solver supports periodic state checkpointing and restart".to_string(),
                "Output verification validates finite-element convergence and residual bounds".to_string(),
            ],
        })
    }
}

// ---------------------------------------------------------------------------
// 5. Interactive Streaming & Remote Gaming Adapter
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct InteractiveStreamingAdapter;

impl UniversalAdapter for InteractiveStreamingAdapter {
    fn name(&self) -> &str {
        "interactive_streaming"
    }

    fn workload_type(&self) -> WorkloadType {
        WorkloadType::Interactive3D
    }

    fn detect(&self, spec: &TaskSpec) -> bool {
        let cmd = spec.command.to_lowercase();
        cmd.contains("game")
            || cmd.contains("sunshine")
            || cmd.contains("moonlight")
            || cmd.contains("stream")
            || cmd.contains(".exe")
            || spec.requested_strategy == Some(ExecutionStrategy::InteractiveStreaming)
    }

    fn inspect_requirements(&self, _spec: &TaskSpec) -> TaskRequirements {
        TaskRequirements {
            cpu_millis: 4000,
            memory_bytes: 8 * 1024 * 1024 * 1024,
            vram_bytes: 4 * 1024 * 1024 * 1024, // 4 GiB VRAM
            storage_bytes: 20 * 1024 * 1024 * 1024,
            gpu_required: true,
            gpu_backend: Some("directx, vulkan, cuda".to_string()),
            os_requirements: vec!["windows".to_string()],
            arch_requirements: Vec::new(),
            runtime_id: Some("streaming".to_string()),
            timeout_ms: None,
        }
    }

    fn validate_compatibility(&self, _spec: &TaskSpec, node: &NodeCapabilities) -> AdmissionDecision {
        if node.gpus.is_empty() {
            return AdmissionDecision::offload(
                "gpu",
                "Interactive 3D/Gaming requires GPU rendering and hardware video capture; offloading to remote GPU host",
            );
        }
        if let Some(gpu) = node.gpus.first() {
            if gpu.is_integrated {
                return AdmissionDecision::conditional(
                    "Integrated GPU detected: stream set to 720p/1080p 30-60 FPS with hardware encoder",
                    "Target resolution adapted for shared memory GPU bandwidth",
                );
            }
        }
        AdmissionDecision::pass("Discrete GPU with low-latency hardware video encoder ready for interactive streaming")
    }

    fn build_plan(&self, spec: &TaskSpec, _strategy: ExecutionStrategy) -> Result<ExecutionPlan, AdapterError> {
        Ok(ExecutionPlan {
            task_id: spec.task_id.clone(),
            adapter_name: self.name().to_string(),
            workload_type: self.workload_type(),
            strategy: ExecutionStrategy::InteractiveStreaming,
            executable: spec.command.clone(),
            args: spec.args.clone(),
            requirements: self.inspect_requirements(spec),
            port_forwarding: Some(PortForwardingSpec {
                remote_port: 47989, // Sunshine HTTP
                local_port: 47989,
                protocol: "tcp".to_string(),
                service_label: "Sunshine Game Streaming Host".to_string(),
            }),
            checkpoint_supported: false,
            distributed_partitions: None,
            output_globs: Vec::new(),
            notes: vec![
                "Low-latency H.264/HEVC stream with microsecond mouse/keyboard forwarding".to_string(),
                "Adaptive bitrate controller dynamically adjusts stream to network latency".to_string(),
            ],
        })
    }
}

// ---------------------------------------------------------------------------
// 6. Generic CLI Adapter (Fallback & Sandboxed Command Line)
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct GenericCliAdapter;

impl UniversalAdapter for GenericCliAdapter {
    fn name(&self) -> &str {
        "generic_cli"
    }

    fn workload_type(&self) -> WorkloadType {
        WorkloadType::Native
    }

    fn detect(&self, _spec: &TaskSpec) -> bool {
        true // Fallback for any standard process/command
    }

    fn inspect_requirements(&self, spec: &TaskSpec) -> TaskRequirements {
        let mem = spec.parameters.get("memory_mb").and_then(|m| m.parse().ok()).unwrap_or(512) * 1024 * 1024;
        let cpu = spec.parameters.get("cpus").and_then(|c| c.parse().ok()).unwrap_or(1) * 1000;
        TaskRequirements {
            cpu_millis: cpu,
            memory_bytes: mem,
            vram_bytes: 0,
            storage_bytes: 1024 * 1024 * 1024,
            gpu_required: false,
            gpu_backend: None,
            os_requirements: Vec::new(),
            arch_requirements: Vec::new(),
            runtime_id: None,
            timeout_ms: Some(3600 * 1000),
        }
    }

    fn validate_compatibility(&self, spec: &TaskSpec, node: &NodeCapabilities) -> AdmissionDecision {
        let req = self.inspect_requirements(spec);
        if node.memory.available_bytes < req.memory_bytes {
            AdmissionDecision::offload("memory", "Host RAM below reserve floor")
        } else {
            AdmissionDecision::pass("Local resources sufficient for execution")
        }
    }

    fn build_plan(&self, spec: &TaskSpec, strategy: ExecutionStrategy) -> Result<ExecutionPlan, AdapterError> {
        Ok(ExecutionPlan {
            task_id: spec.task_id.clone(),
            adapter_name: self.name().to_string(),
            workload_type: self.workload_type(),
            strategy,
            executable: spec.command.clone(),
            args: spec.args.clone(),
            requirements: self.inspect_requirements(spec),
            port_forwarding: spec.port_forwarding.clone(),
            checkpoint_supported: false,
            distributed_partitions: None,
            output_globs: spec.output_globs.clone(),
            notes: vec!["Sandboxed CLI execution with stdout/stderr capture".to_string()],
        })
    }
}

// ---------------------------------------------------------------------------
// Adapter Registry
// ---------------------------------------------------------------------------

/// Registry managing all available application adapters.
pub struct AdapterRegistry {
    adapters: Vec<Arc<dyn UniversalAdapter>>,
}

impl Default for AdapterRegistry {
    fn default() -> Self {
        let mut registry = Self { adapters: Vec::new() };
        // Priority order: specific application adapters before generic fallback
        registry.register(Arc::new(InteractiveStreamingAdapter));
        registry.register(Arc::new(BlenderAdapter));
        registry.register(Arc::new(FfmpegAdapter));
        registry.register(Arc::new(ServerFrameworkAdapter));
        registry.register(Arc::new(SimulationAdapter));
        registry.register(Arc::new(GenericCliAdapter));
        registry
    }
}

impl AdapterRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, adapter: Arc<dyn UniversalAdapter>) {
        self.adapters.push(adapter);
    }

    /// Match the best adapter for the given task specification.
    pub fn find_adapter(&self, spec: &TaskSpec) -> Option<Arc<dyn UniversalAdapter>> {
        self.adapters.iter().find(|a| a.detect(spec)).cloned()
    }

    /// List all registered adapter names.
    pub fn list_adapters(&self) -> Vec<&str> {
        self.adapters.iter().map(|a| a.name()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_blender_task() {
        let registry = AdapterRegistry::default();
        let spec = TaskSpec {
            command: "blender".to_string(),
            args: vec!["-b".into(), "scene.blend".into(), "-f".into(), "1..50".into()],
            ..Default::default()
        };
        let adapter = registry.find_adapter(&spec).expect("matched adapter");
        assert_eq!(adapter.name(), "blender");
        assert_eq!(adapter.workload_type(), WorkloadType::Render);
    }

    #[test]
    fn detects_server_framework_task() {
        let registry = AdapterRegistry::default();
        let spec = TaskSpec {
            command: "uvicorn".to_string(),
            args: vec!["main:app".into(), "--port".into(), "8000".into()],
            ..Default::default()
        };
        let adapter = registry.find_adapter(&spec).expect("matched adapter");
        assert_eq!(adapter.name(), "server_framework");
        assert_eq!(adapter.workload_type(), WorkloadType::FrameworkServer);
    }

    #[test]
    fn detects_simulation_task() {
        let registry = AdapterRegistry::default();
        let spec = TaskSpec {
            command: "calculix".to_string(),
            args: vec!["-i".into(), "fea_beam.inp".into()],
            ..Default::default()
        };
        let adapter = registry.find_adapter(&spec).expect("matched adapter");
        assert_eq!(adapter.name(), "simulation");
        assert_eq!(adapter.workload_type(), WorkloadType::Simulation);
    }

    #[test]
    fn detects_interactive_game_task() {
        let registry = AdapterRegistry::default();
        let spec = TaskSpec {
            command: "sunshine".to_string(),
            requested_strategy: Some(ExecutionStrategy::InteractiveStreaming),
            ..Default::default()
        };
        let adapter = registry.find_adapter(&spec).expect("matched adapter");
        assert_eq!(adapter.name(), "interactive_streaming");
        assert_eq!(adapter.workload_type(), WorkloadType::Interactive3D);
    }
}
