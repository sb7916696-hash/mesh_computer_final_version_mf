//! Capability Discovery and Compatibility Questionnaire.
//!
//! Provides an interactive capability assessment for users to explore their
//! workload requirements and automatically generates a comprehensive 11-field
//! Capability Gap Report for unsupported or complex features.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GapClassification {
    ImplementableWithExistingIntegration,
    RequiresNewAdapter,
    RequiresNewExecutionProtocol,
    RequiresApplicationLevelDistributedSupport,
    HardwareLimited,
    OperatingSystemLimited,
    NotRealisticallyAchievable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapabilityGap {
    pub requested_capability: String,
    pub current_limitation_reason: String,
    pub technical_feasibility: String,
    pub required_integration: String,
    pub required_protocol_infrastructure: String,
    pub required_hardware: String,
    pub required_os_support: String,
    pub implementation_complexity: String,
    pub limitations_and_risks: String,
    pub recommended_phases: Vec<String>,
    pub concrete_verification_test: String,
    pub classification: GapClassification,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuestionItem {
    pub id: String,
    pub category: String,
    pub title: String,
    pub description: String,
    pub default_value: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserAnswer {
    pub question_id: String,
    pub enabled: bool,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapabilityGapReport {
    pub generated_at_ms: i64,
    pub total_questions: usize,
    pub supported_features_count: usize,
    pub gap_count: usize,
    pub gaps: Vec<CapabilityGap>,
}

pub fn standard_questions() -> Vec<QuestionItem> {
    vec![
        QuestionItem {
            id: "interactive_stream".into(),
            category: "Interactive Workloads".into(),
            title: "Remote Application / Game Interactive Streaming".into(),
            description: "Control and view high-FPS 3D games or CAD applications running remotely on another machine with ultra-low latency.".into(),
            default_value: true,
        },
        QuestionItem {
            id: "viewport_render".into(),
            category: "Rendering".into(),
            title: "Real-Time 3D Viewport Rendering".into(),
            description: "Interact with live Blender/Unreal 3D viewports hosted on a high-end GPU node while displaying on a thin client.".into(),
            default_value: true,
        },
        QuestionItem {
            id: "distributed_blender".into(),
            category: "Rendering".into(),
            title: "Offline Animation Rendering Distributed Across Devices".into(),
            description: "Partition animation frame ranges across multiple computers simultaneously and aggregate output frames.".into(),
            default_value: true,
        },
        QuestionItem {
            id: "scientific_simulation".into(),
            category: "Simulation & Engineering".into(),
            title: "Physics, Finite-Element (FEA) or Fluid (CFD) Simulations".into(),
            description: "Offload compute-heavy engineering calculations (CalculiX, OpenFOAM, GROMACS) to high-core CPU or GPU nodes.".into(),
            default_value: true,
        },
        QuestionItem {
            id: "mpi_distributed".into(),
            category: "Simulation & Engineering".into(),
            title: "MPI-Based Multi-Node Distributed Simulation".into(),
            description: "Execute tightly-coupled simulations using OpenMPI or MPICH across a local cluster with synchronized node state.".into(),
            default_value: false,
        },
        QuestionItem {
            id: "vm_remote_desktop".into(),
            category: "Virtualization".into(),
            title: "Virtual Machines or Full Remote Desktop Sessions".into(),
            description: "Stream full guest OS virtual machines (QEMU/KVM/Hyper-V) or full Windows desktop sessions.".into(),
            default_value: true,
        },
        QuestionItem {
            id: "dev_server_offload".into(),
            category: "Development & Frameworks".into(),
            title: "Backend Dev Server & Framework Offload with Port Forwarding".into(),
            description: "Run heavy Node.js, Python, or Docker backend servers on a lab machine while accessing http://localhost:PORT locally.".into(),
            default_value: true,
        },
        QuestionItem {
            id: "remote_build".into(),
            category: "Development & Frameworks".into(),
            title: "Remote Compilation & Software Builds".into(),
            description: "Offload massive Rust (cargo), C++ (cmake), or TypeScript builds to high-performance multi-threaded nodes.".into(),
            default_value: true,
        },
        QuestionItem {
            id: "cpu_only_offload".into(),
            category: "Hardware Flexibility".into(),
            title: "CPU-Only Systems Participation".into(),
            description: "Allow laptops without discrete GPUs to offload and accept heavy CPU calculations and data processing jobs.".into(),
            default_value: true,
        },
        QuestionItem {
            id: "igpu_acceleration".into(),
            category: "Hardware Flexibility".into(),
            title: "Integrated GPU (Intel Iris Xe / AMD Radeon) Acceleration".into(),
            description: "Use integrated graphics for video encoding (QuickSync/AMF) and compute rather than treating them as unaccelerated.".into(),
            default_value: true,
        },
        QuestionItem {
            id: "android_node".into(),
            category: "Platform Expansion".into(),
            title: "Mobile / Android Device Node Participation".into(),
            description: "Enroll Android tablets or smartphones as compute donors or interactive streaming viewers in the cluster.".into(),
            default_value: false,
        },
        QuestionItem {
            id: "usb_peripheral".into(),
            category: "Peripherals & Input".into(),
            title: "Remote USB and Hardware Peripheral Forwarding".into(),
            description: "Forward raw USB devices (webcams, drawing tablets, gamepads, dongles) over LAN to the remote host.".into(),
            default_value: false,
        },
        QuestionItem {
            id: "persistent_session".into(),
            category: "Session Management".into(),
            title: "Persistent Headless Background Workloads".into(),
            description: "Allow offloaded tasks and servers to keep running even after the client disconnects or sleeps.".into(),
            default_value: true,
        },
        QuestionItem {
            id: "multi_user_share".into(),
            category: "Collaboration".into(),
            title: "Multi-User Collaborative Shared Sessions".into(),
            description: "Allow multiple users on different laptops to view and interact with the same remote session simultaneously.".into(),
            default_value: false,
        },
    ]
}

/// Generate a comprehensive 11-field Capability Gap Report from user questionnaire answers.
pub fn evaluate_questionnaire(answers: &[UserAnswer]) -> CapabilityGapReport {
    let questions = standard_questions();
    let mut gaps = Vec::new();
    let mut supported_count = 0;

    for q in &questions {
        let user_ans = answers.iter().find(|a| a.question_id == q.id);
        let requested = user_ans.map(|a| a.enabled).unwrap_or(q.default_value);

        match q.id.as_str() {
            "mpi_distributed" if requested => {
                gaps.push(CapabilityGap {
                    requested_capability: "MPI-Based Multi-Node Distributed Simulation".into(),
                    current_limitation_reason: "Mesh-Compute currently partitions offline batch tasks; native MPI requires low-latency InfiniBand/RDMA or cluster SSH key orchestration not configured by default.".into(),
                    technical_feasibility: "Technically possible via MS-MPI on Windows or OpenMPI on Linux workers.".into(),
                    required_integration: "OpenMPI / MS-MPI daemon wrapper with hostfile generation.".into(),
                    required_protocol_infrastructure: "Cluster-internal authenticated TCP socket mesh or InfiniBand fabric.".into(),
                    required_hardware: "Gigabit Ethernet minimum; 10GbE or InfiniBand recommended for non-trivial domain decomposition.".into(),
                    required_os_support: "Windows 10/11 with MS-MPI redistributable or Linux with OpenMPI.".into(),
                    implementation_complexity: "High (requires MPI ranks coordination and network barrier synchronization).".into(),
                    limitations_and_risks: "Node dropouts in non-fault-tolerant MPI solvers crash the entire simulation rank set.".into(),
                    recommended_phases: vec![
                        "Phase A: Implement static 2-node MS-MPI coordinator wrapper.".into(),
                        "Phase B: Automate hostfile injection and process launcher.".into(),
                        "Phase C: Implement solver checkpoint recovery on worker failure.".into(),
                    ],
                    concrete_verification_test: "Run mpiexec.exe -n 4 across 2 laptops executing a standard matrix transposition benchmark.".into(),
                    classification: GapClassification::RequiresApplicationLevelDistributedSupport,
                });
            }
            "usb_peripheral" if requested => {
                gaps.push(CapabilityGap {
                    requested_capability: "Remote USB and Hardware Peripheral Forwarding".into(),
                    current_limitation_reason: "Virtual USB bus redirection requires kernel-mode filter drivers (e.g. USB/IP or VirtualHere) which cannot be loaded without administrative driver signing.".into(),
                    technical_feasibility: "Technically possible using open-source USB/IP kernel drivers on Windows/Linux.".into(),
                    required_integration: "USB/IP client/server subsystem integration in mesh-agent.".into(),
                    required_protocol_infrastructure: "Encapsulated USB Request Block (URB) protocol over TCP.".into(),
                    required_hardware: "USB 2.0/3.0 physical controller.".into(),
                    required_os_support: "Windows with test-signing or WHQL driver; Linux kernel usbip module.".into(),
                    implementation_complexity: "Very High (kernel-mode driver installation and potential blue-screen risk).".into(),
                    limitations_and_risks: "Isochronous USB endpoints (high-bandwidth 4K webcams/audio) suffer jitter over Wi-Fi.".into(),
                    recommended_phases: vec![
                        "Phase A: Support standard HID gamepad/keyboard forwarding via user-space input injection (implemented).".into(),
                        "Phase B: Optional USB/IP daemon installation for advanced devices.".into(),
                    ],
                    concrete_verification_test: "Plug a USB Flash drive into Laptop 2 and mount as a virtual disk on Laptop 1.".into(),
                    classification: GapClassification::RequiresNewExecutionProtocol,
                });
            }
            "android_node" if requested => {
                gaps.push(CapabilityGap {
                    requested_capability: "Mobile / Android Device Node Participation".into(),
                    current_limitation_reason: "The current mesh-agent is compiled for x86_64 and aarch64 native desktop environments; Android imposes battery and background process execution restrictions (Doze mode).".into(),
                    technical_feasibility: "Feasible as a lightweight viewer client (WebRTC/Moonlight) or foreground compute worker.".into(),
                    required_integration: "Android NDK Rust agent build with Android Foreground Service lifecycle.".into(),
                    required_protocol_infrastructure: "WebSocket / WebRTC streaming transport.".into(),
                    required_hardware: "ARM64 Android device (Snapdragon 8 / Dimensity / Tensor) with minimum 6 GB RAM.".into(),
                    required_os_support: "Android 10+ with foreground execution permission.".into(),
                    implementation_complexity: "Medium (requires Kotlin/Java wrapper with Rust JNI bindings).".into(),
                    limitations_and_risks: "Android OS terminates background compute threads aggressively during screen off.".into(),
                    recommended_phases: vec![
                        "Phase A: Android Web viewer for monitoring and task submission via web portal.".into(),
                        "Phase B: Lightweight client app with touch-screen input forwarding.".into(),
                        "Phase C: Foreground worker for small compute tasks when plugged into AC power.".into(),
                    ],
                    concrete_verification_test: "Compile mesh-agent for aarch64-linux-android and execute SHA-256 test in Termux.".into(),
                    classification: GapClassification::RequiresNewAdapter,
                });
            }
            "multi_user_share" if requested => {
                gaps.push(CapabilityGap {
                    requested_capability: "Multi-User Collaborative Shared Sessions".into(),
                    current_limitation_reason: "Sunshine/Moonlight streaming sessions are 1-to-1 point-to-point connections; simultaneous multi-cursor input arbitration is not built into standard display drivers.".into(),
                    technical_feasibility: "Possible using WebRTC multi-peer broadcasting with software cursor overlays.".into(),
                    required_integration: "WebRTC SFU (Selective Forwarding Unit) or dual-stream encoding pipeline.".into(),
                    required_protocol_infrastructure: "WebRTC peer connection with multi-cast data channel for input conflict resolution.".into(),
                    required_hardware: "Hardware encoder capable of multi-stream sessions or high-bitrate single stream.".into(),
                    required_os_support: "Any supported desktop OS.".into(),
                    implementation_complexity: "Medium-High (input arbitration and dual-control permission locking).".into(),
                    limitations_and_risks: "Concurrent input conflicts (two users fighting for cursor focus).".into(),
                    recommended_phases: vec![
                        "Phase A: Read-only spectator stream for secondary viewers.".into(),
                        "Phase B: Turn-taking control handover toggle.".into(),
                    ],
                    concrete_verification_test: "Stream remote desktop to 2 distinct browser tabs simultaneously over WebSockets.".into(),
                    classification: GapClassification::RequiresNewExecutionProtocol,
                });
            }
            _ => {
                supported_count += 1;
            }
        }
    }

    CapabilityGapReport {
        generated_at_ms: chrono::Utc::now().timestamp_millis(),
        total_questions: questions.len(),
        supported_features_count: supported_count,
        gap_count: gaps.len(),
        gaps,
    }
}
