//! Synthetic & recorded workload trace definitions for `mesh-sim`.

use mesh_types::{
    Arch, Capability, CpuAd, DiskAd, GpuAd, LinkType, MemAd, NetAd, NodeAd, NodeId, OwnerAd,
    PeerLinkStat, Reserves, TaskClass, TaskId, TaskPriorityTier, TaskSpec, ContributionMode,
};
use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use serde::{Deserialize, Serialize};

const GIB: u64 = 1024 * 1024 * 1024;

/// Initial simulated node specification.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimNodeSpec {
    pub ad: NodeAd,
    pub allow_on_battery: bool,
}

/// Discrete event payload inside a simulation trace.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SimEventKind {
    TaskArrive {
        task: Box<TaskSpec>,
        true_compute_ms: u64,
        input_bytes: u64,
        output_bytes: u64,
    },
    OwnerArrive {
        node_id: NodeId,
        fullscreen: bool,
    },
    OwnerLeave {
        node_id: NodeId,
    },
    NodeOffline {
        node_id: NodeId,
    },
    NodeOnline {
        node_id: NodeId,
    },
    LinkChange {
        from: NodeId,
        to: NodeId,
        rtt_ms: f32,
        bandwidth_bps: u64,
    },
}

/// Timestamped trace event.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimEvent {
    pub at_ms: u64,
    pub kind: SimEventKind,
}

/// Complete simulation trace (serializable for replaying recorded runs).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimTrace {
    pub name: String,
    pub seed: u64,
    pub nodes: Vec<SimNodeSpec>,
    pub events: Vec<SimEvent>,
}

impl SimTrace {
    pub fn from_json_str(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }

    pub fn to_json_string(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

struct SimNodeParams<'a> {
    id: &'a str,
    cores: u32,
    ram_gb: u64,
    vram_gb: u64,
    link_type: LinkType,
    speed_mult: f32,
    idle_secs: u64,
    peer_links: Vec<PeerLinkStat>,
}

fn make_sim_node(p: SimNodeParams<'_>) -> SimNodeSpec {
    let SimNodeParams {
        id,
        cores,
        ram_gb,
        vram_gb,
        link_type,
        speed_mult,
        idle_secs,
        peer_links,
    } = p;
    SimNodeSpec {
        ad: NodeAd {
            node_id: NodeId(id.into()),
            room_id: "lab-room".into(),
            os_build: 22631,
            arch: Arch::X86_64,
            cpu: CpuAd {
                logical_cores: cores,
                utility_percent: 5.0,
                perf_percent_of_max: 100.0,
            },
            mem: MemAd {
                total_bytes: ram_gb * GIB,
                available_bytes: ram_gb * GIB,
                commit_used_bytes: 2 * GIB,
                commit_limit_bytes: ram_gb * GIB * 2,
            },
            gpus: if vram_gb > 0 {
                vec![GpuAd {
                    luid: format!("gpu-{id}"),
                    name: "NVIDIA RTX 4050".into(),
                    vram_total_bytes: vram_gb * GIB,
                    vram_used_bytes: 0,
                    engine_util_percent: 0.0,
                    encoders: vec!["nvenc".into()],
                    compute_capability: Some("8.9".into()),
                }]
            } else {
                Vec::new()
            },
            disk: DiskAd {
                cas_free_bytes: 200 * GIB,
                queue_length: 0.0,
            },
            net: NetAd {
                link_type,
                wifi_band_ghz: match link_type {
                    LinkType::Wifi5Ghz => Some(5.0),
                    LinkType::Wifi24Ghz => Some(2.4),
                    _ => None,
                },
                peer_links,
            },
            owner: OwnerAd {
                idle_secs,
                fullscreen: false,
                locked: false,
                contribution_mode: ContributionMode::Always,
                allow_stream_sessions: true,
            },
            capabilities: vec![
                Capability {
                    name: "native".into(),
                    version: "1".into(),
                    hash: "h1".into(),
                },
                Capability {
                    name: "python".into(),
                    version: "3.12".into(),
                    hash: "h2".into(),
                },
                Capability {
                    name: "ffmpeg".into(),
                    version: "7".into(),
                    hash: "h3".into(),
                },
                Capability {
                    name: "ollama".into(),
                    version: "0.5".into(),
                    hash: "h4".into(),
                },
            ],
            speed: mesh_types::SpeedFactors {
                a1: speed_mult,
                a2: speed_mult,
                b: speed_mult,
                c: speed_mult,
            },
            reserves: Reserves {
                cpu_busy_threshold_percent: 90.0,
                reserve_memory_bytes: 2 * GIB,
                reserve_vram_bytes: 512 * 1024 * 1024,
                adaptive: true,
            },
            ts_mono: 0,
            online: true,
            trusted: true,
            quarantined: false,
            reliability: 0.99,
            ..Default::default()
        },
        allow_on_battery: false,
    }
}

/// Generate a deterministic contested mixed A1/A2/B/C trace with:
/// - slow Wi-Fi vs fast wired links
/// - owner arrival/departure events
/// - node churn (offline + recovery)
/// - multiple users (alice, bob, carol)
pub fn synthetic_mixed_trace(seed: u64) -> SimTrace {
    let mut rng = ChaCha8Rng::seed_from_u64(seed);

    let origin_links = vec![
        PeerLinkStat {
            peer_id: NodeId("desktop-wired".into()),
            rtt_ms: 1.0,
            bandwidth_bps: 1_000_000_000,
        },
        PeerLinkStat {
            peer_id: NodeId("workstation-wired".into()),
            rtt_ms: 2.0,
            bandwidth_bps: 1_000_000_000,
        },
        PeerLinkStat {
            peer_id: NodeId("wifi-spare".into()),
            rtt_ms: 25.0,
            bandwidth_bps: 35_000_000, // slow 2.4 GHz Wi-Fi
        },
    ];

    let nodes = vec![
        make_sim_node(SimNodeParams {
            id: "laptop-origin",
            cores: 8,
            ram_gb: 16,
            vram_gb: 0,
            link_type: LinkType::Wifi5Ghz,
            speed_mult: 0.8,
            idle_secs: 0,
            peer_links: origin_links.clone(),
        }),
        make_sim_node(SimNodeParams {
            id: "desktop-wired",
            cores: 16,
            ram_gb: 64,
            vram_gb: 16,
            link_type: LinkType::Wired,
            speed_mult: 1.6,
            idle_secs: 600,
            peer_links: vec![PeerLinkStat {
                peer_id: NodeId("laptop-origin".into()),
                rtt_ms: 1.0,
                bandwidth_bps: 1_000_000_000,
            }],
        }),
        make_sim_node(SimNodeParams {
            id: "workstation-wired",
            cores: 12,
            ram_gb: 32,
            vram_gb: 12,
            link_type: LinkType::Wired,
            speed_mult: 1.3,
            idle_secs: 600,
            peer_links: vec![PeerLinkStat {
                peer_id: NodeId("laptop-origin".into()),
                rtt_ms: 2.0,
                bandwidth_bps: 1_000_000_000,
            }],
        }),
        make_sim_node(SimNodeParams {
            id: "wifi-spare",
            cores: 8,
            ram_gb: 16,
            vram_gb: 0,
            link_type: LinkType::Wifi24Ghz,
            speed_mult: 0.9,
            idle_secs: 300,
            peer_links: vec![PeerLinkStat {
                peer_id: NodeId("laptop-origin".into()),
                rtt_ms: 25.0,
                bandwidth_bps: 35_000_000,
            }],
        }),
    ];

    let mut events = Vec::new();
    let users = ["alice", "bob", "carol"];

    // 36 mixed workload tasks arriving over 180 seconds
    for i in 0..36u64 {
        let at_ms = 1_000 + i * 4_500 + rng.gen_range(0..800);
        let user = users[(i as usize) % users.len()];
        let (class, priority, cpu, ram_gb, vram_gb, true_ms, in_mb, out_mb, allow_stream) =
            match i % 6 {
                0 => (
                    TaskClass::A1,
                    TaskPriorityTier::Batch,
                    4.0,
                    4,
                    0,
                    22_000,
                    128,
                    16,
                    false,
                ),
                1 => (
                    TaskClass::A1,
                    TaskPriorityTier::Interactive,
                    2.0,
                    2,
                    0,
                    8_000,
                    32,
                    8,
                    false,
                ),
                2 => (
                    TaskClass::A2,
                    TaskPriorityTier::Normal,
                    4.0,
                    4,
                    0,
                    18_000,
                    256,
                    64,
                    false,
                ),
                3 => (
                    TaskClass::B,
                    TaskPriorityTier::Normal,
                    2.0,
                    4,
                    6,
                    14_000,
                    16,
                    2,
                    false,
                ),
                4 => (
                    TaskClass::C,
                    TaskPriorityTier::Interactive,
                    2.0,
                    4,
                    4,
                    12_000,
                    4,
                    4,
                    true,
                ),
                _ => (
                    TaskClass::A1,
                    TaskPriorityTier::Scavenger,
                    2.0,
                    2,
                    0,
                    15_000,
                    96,
                    8,
                    false,
                ),
            };

        let mut task = TaskSpec {
            task_id: TaskId(format!("sim-task-{i:03}")),
            origin_node_id: NodeId("laptop-origin".into()),
            submitted_by: user.to_string(),
            class,
            priority,
            ..Default::default()
        };
        task.resources.cpu_cores = cpu;
        task.resources.mem_bytes = ram_gb * GIB;
        task.resources.commit_bytes = ram_gb * GIB;
        task.resources.vram_bytes = vram_gb * GIB;
        task.resources.gpu_time_share = if vram_gb > 0 { 0.5 } else { 0.0 };
        task.resources.disk_bytes = 2 * GIB;
        task.resources.wall_hint_ms = true_ms;
        task.policy.allow_remote = true;
        task.policy.allow_queue = true;
        task.policy.allow_stream = allow_stream;

        if class == TaskClass::B {
            task.platform.gpu = Some(mesh_types::GpuReq {
                min_vram_bytes: vram_gb * GIB,
                preferred_vendor: None,
                require_hw_encoder: false,
            });
        } else if class == TaskClass::C {
            task.platform.gpu = Some(mesh_types::GpuReq {
                min_vram_bytes: vram_gb * GIB,
                preferred_vendor: None,
                require_hw_encoder: true,
            });
        }

        events.push(SimEvent {
            at_ms,
            kind: SimEventKind::TaskArrive {
                task: Box::new(task),
                true_compute_ms: true_ms,
                input_bytes: in_mb * 1024 * 1024,
                output_bytes: out_mb * 1024 * 1024,
            },
        });
    }

    // Owner arrives on wifi-spare mid-run, then leaves later
    events.push(SimEvent {
        at_ms: 35_000,
        kind: SimEventKind::OwnerArrive {
            node_id: NodeId("wifi-spare".into()),
            fullscreen: false,
        },
    });
    events.push(SimEvent {
        at_ms: 95_000,
        kind: SimEventKind::OwnerLeave {
            node_id: NodeId("wifi-spare".into()),
        },
    });

    // Owner arrives briefly on workstation-wired
    events.push(SimEvent {
        at_ms: 55_000,
        kind: SimEventKind::OwnerArrive {
            node_id: NodeId("workstation-wired".into()),
            fullscreen: true,
        },
    });
    events.push(SimEvent {
        at_ms: 85_000,
        kind: SimEventKind::OwnerLeave {
            node_id: NodeId("workstation-wired".into()),
        },
    });

    // Node churn: wifi-spare drops offline and comes back
    events.push(SimEvent {
        at_ms: 110_000,
        kind: SimEventKind::NodeOffline {
            node_id: NodeId("wifi-spare".into()),
        },
    });
    events.push(SimEvent {
        at_ms: 145_000,
        kind: SimEventKind::NodeOnline {
            node_id: NodeId("wifi-spare".into()),
        },
    });

    // Link degradation on wifi-spare early on
    events.push(SimEvent {
        at_ms: 20_000,
        kind: SimEventKind::LinkChange {
            from: NodeId("laptop-origin".into()),
            to: NodeId("wifi-spare".into()),
            rtt_ms: 45.0,
            bandwidth_bps: 15_000_000,
        },
    });

    events.sort_by_key(|e| e.at_ms);

    SimTrace {
        name: format!("mixed-contested-seed-{seed}"),
        seed,
        nodes,
        events,
    }
}
