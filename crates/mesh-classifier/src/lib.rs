//! Phase 1 workload classification pipeline for Mesh-Compute v2 (§7.2).
//!
//! Implements a deterministic first-match-wins pipeline:
//! 1. User overrides
//! 2. Default Class D exclusions (OS/session, security, anti-cheat, Mesh itself, protected)
//! 3. Known tools & applications (A2 chunkable, B model servers, C games/3D)
//! 4. Static PE subsystem / import inspection (`d3d11`/`d3d12`/`vulkan`/`opengl`/`nvcuda`/`ggml`)
//! 5. Dynamic traits (window/fullscreen/stdin/fan-out/sustained GPU)
//! 6. Learned resource profile
//! 7. Default (`console -> A1`, `window -> D`)

pub mod pe;

use std::path::Path;

use mesh_types::v2::{PlannerKind, Restartability, TaskClass};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::debug;

use crate::pe::{PeInfo, PeSubsystem};

#[derive(Debug, Error)]
pub enum ClassifierError {
    #[error("PE inspection failed: {0}")]
    Pe(#[from] pe::PeError),
}

/// Stage in the classification pipeline that produced the verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClassificationStage {
    UserOverride,
    DefaultExclusion,
    KnownTool,
    PeInspection,
    DynamicTraits,
    LearnedProfile,
    DefaultFallback,
}

/// User-configured override action for a specific executable or rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum UserOverrideKind {
    AlwaysLocal,
    AlwaysOffloadA1,
    AlwaysChunkA2(PlannerKind),
    AlwaysStreamC,
    Explicit {
        class: TaskClass,
        restartability: Restartability,
    },
}

/// Per-executable or pattern user override entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserOverrideRule {
    /// Executable stem or filename (case-insensitive, e.g. `"blender.exe"` or `"my_solver"`).
    pub exe_pattern: String,
    pub action: UserOverrideKind,
}

/// Dynamic traits observed during the launch window (first ~3 s).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DynamicTraits {
    pub created_window: bool,
    pub is_fullscreen: bool,
    pub stdin_interactive: bool,
    pub child_fanout: u32,
    pub large_cwd_writes_bytes: u64,
    pub sustained_gpu_3d: bool,
    pub sustained_gpu_compute: bool,
}

/// High-confidence classification hint learned from prior executions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LearnedProfileHint {
    pub class: TaskClass,
    pub restartability: Restartability,
    pub confidence: f32,
}

/// Input context fed into [`classify`].
#[derive(Debug, Clone, Default)]
pub struct ClassifyInput {
    pub exe_name: String,
    pub exe_path: Option<String>,
    pub args: Vec<String>,
    pub is_protected_ppl: bool,
    pub requires_higher_privilege: bool,
    pub has_anti_cheat_marker: bool,
    pub user_marked_streamable: bool,
    pub pe: Option<PeInfo>,
    pub dynamic: DynamicTraits,
    pub learned: Option<LearnedProfileHint>,
}

impl ClassifyInput {
    pub fn for_exe(exe_name: impl Into<String>) -> Self {
        Self {
            exe_name: exe_name.into(),
            ..Default::default()
        }
    }

    pub fn with_args(mut self, args: Vec<String>) -> Self {
        self.args = args;
        self
    }

    pub fn with_pe(mut self, pe: PeInfo) -> Self {
        self.pe = Some(pe);
        self
    }

    pub fn with_dynamic(mut self, dynamic: DynamicTraits) -> Self {
        self.dynamic = dynamic;
        self
    }

    /// Reads PE traits from `path` if readable; missing/unreadable files are ignored safely.
    pub fn try_populate_pe_from_disk(&mut self) {
        if self.pe.is_some() {
            return;
        }
        if let Some(ref p) = self.exe_path {
            if let Ok(info) = PeInfo::from_path(Path::new(p)) {
                self.pe = Some(info);
            }
        }
    }
}

/// Policy and rule configuration for [`Classifier`].
#[derive(Debug, Clone)]
pub struct ClassifierConfig {
    pub user_overrides: Vec<UserOverrideRule>,
    pub extra_exclusions: Vec<String>,
    pub learned_confidence_threshold: f32,
}

impl Default for ClassifierConfig {
    fn default() -> Self {
        Self {
            user_overrides: Vec::new(),
            extra_exclusions: Vec::new(),
            learned_confidence_threshold: 0.80,
        }
    }
}

/// Final classification result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClassificationResult {
    pub class: TaskClass,
    pub restartability: Restartability,
    pub stage: ClassificationStage,
    pub reason: String,
}

/// Stateless/configured classifier implementing the §7.2 first-match-wins pipeline.
#[derive(Debug, Clone, Default)]
pub struct Classifier {
    config: ClassifierConfig,
}

impl Classifier {
    pub fn new(config: ClassifierConfig) -> Self {
        Self { config }
    }

    pub fn classify(&self, input: &ClassifyInput) -> ClassificationResult {
        let stem = normalize_exe_stem(&input.exe_name);
        let full_name_lower = normalize_exe_filename(&input.exe_name);

        // 1. User overrides
        if let Some(res) = self.match_user_override(&stem, &full_name_lower) {
            debug!(exe = %input.exe_name, class = ?res.class, "classified by user override");
            return res;
        }

        // 2. Default Class D exclusions
        if let Some(reason) = self.match_default_exclusion(input, &stem) {
            debug!(exe = %input.exe_name, reason, "classified as D by default exclusion");
            return ClassificationResult {
                class: TaskClass::D,
                restartability: Restartability::Pinned,
                stage: ClassificationStage::DefaultExclusion,
                reason,
            };
        }

        // 3. Known tools registry
        if let Some(res) = match_known_tool(&stem, input) {
            debug!(exe = %input.exe_name, class = ?res.class, "classified by known tool registry");
            return res;
        }

        // 4. Static PE subsystem / import inspection
        if let Some(ref pe_info) = input.pe {
            if let Some(res) = match_pe_inspection(pe_info) {
                debug!(exe = %input.exe_name, class = ?res.class, "classified by PE inspection");
                return res;
            }
        }

        // 5. Dynamic traits (first 3 s)
        if let Some(res) = match_dynamic_traits(input) {
            debug!(exe = %input.exe_name, class = ?res.class, "classified by dynamic traits");
            return res;
        }

        // 6. Learned profile (overrides defaults when confidence >= threshold)
        if let Some(ref learned) = input.learned {
            if learned.confidence >= self.config.learned_confidence_threshold {
                return ClassificationResult {
                    class: learned.class,
                    restartability: learned.restartability,
                    stage: ClassificationStage::LearnedProfile,
                    reason: format!("learned profile (confidence {:.2})", learned.confidence),
                };
            }
        }

        // 7. Default fallback: console -> A1, window -> D (or C if user_marked_streamable)
        let is_windowed = input.dynamic.created_window
            || matches!(
                input.pe.as_ref().map(|p| p.subsystem),
                Some(PeSubsystem::Gui)
            );
        if is_windowed {
            if input.user_marked_streamable {
                ClassificationResult {
                    class: TaskClass::C,
                    restartability: Restartability::StreamOnly,
                    stage: ClassificationStage::DefaultFallback,
                    reason: "windowed app marked streamable by user".to_string(),
                }
            } else {
                ClassificationResult {
                    class: TaskClass::D,
                    restartability: Restartability::Pinned,
                    stage: ClassificationStage::DefaultFallback,
                    reason: "unknown windowed process defaults to conservative Class D".to_string(),
                }
            }
        } else {
            ClassificationResult {
                class: TaskClass::A1,
                restartability: Restartability::Restartable,
                stage: ClassificationStage::DefaultFallback,
                reason: "console non-interactive process defaults to Class A1".to_string(),
            }
        }
    }

    fn match_user_override(
        &self,
        stem: &str,
        full_name_lower: &str,
    ) -> Option<ClassificationResult> {
        for rule in &self.config.user_overrides {
            let pat = rule.exe_pattern.trim().to_ascii_lowercase();
            let pat_stem = normalize_exe_stem(&pat);
            if pat == full_name_lower || pat_stem == stem {
                let (class, restartability, msg) = match rule.action {
                    UserOverrideKind::AlwaysLocal => (
                        TaskClass::D,
                        Restartability::Pinned,
                        "user override: always_local",
                    ),
                    UserOverrideKind::AlwaysOffloadA1 => (
                        TaskClass::A1,
                        Restartability::Restartable,
                        "user override: always_offload_a1",
                    ),
                    UserOverrideKind::AlwaysChunkA2(planner) => (
                        TaskClass::A2,
                        Restartability::Chunkable(planner),
                        "user override: always_chunk_a2",
                    ),
                    UserOverrideKind::AlwaysStreamC => (
                        TaskClass::C,
                        Restartability::StreamOnly,
                        "user override: always_stream_c",
                    ),
                    UserOverrideKind::Explicit {
                        class,
                        restartability,
                    } => (class, restartability, "user override: explicit"),
                };
                return Some(ClassificationResult {
                    class,
                    restartability,
                    stage: ClassificationStage::UserOverride,
                    reason: msg.to_string(),
                });
            }
        }
        None
    }

    fn match_default_exclusion(&self, input: &ClassifyInput, stem: &str) -> Option<String> {
        if input.is_protected_ppl {
            return Some("protected process (PPL)".to_string());
        }
        if input.requires_higher_privilege {
            return Some("higher-privilege process than agent".to_string());
        }
        if input.has_anti_cheat_marker {
            return Some("anti-cheat marker present".to_string());
        }
        if let Some(ref pe_info) = input.pe {
            if pe_info.imports_any(ANTICHEAT_DLL_MARKERS) {
                return Some("PE imports anti-cheat runtime".to_string());
            }
        }
        if CORE_OS_EXCLUSIONS.contains(&stem) {
            return Some(format!("core Windows/session process ({stem})"));
        }
        if SECURITY_AND_ANTICHEAT_EXCLUSIONS.contains(&stem) {
            return Some(format!("security or anti-cheat service ({stem})"));
        }
        if REMOTE_VPN_ACCESSIBILITY_EXCLUSIONS.contains(&stem) {
            return Some(format!(
                "remote access, VPN, password manager, or accessibility tool ({stem})"
            ));
        }
        if MESH_SELF_EXCLUSIONS.contains(&stem) {
            return Some(format!("Mesh-Compute binary ({stem})"));
        }
        if self
            .config
            .extra_exclusions
            .iter()
            .any(|e| normalize_exe_stem(e) == stem)
        {
            return Some(format!("user extra exclusion ({stem})"));
        }
        None
    }
}

/// Convenience helper using default [`ClassifierConfig`].
pub fn classify(input: &ClassifyInput) -> ClassificationResult {
    Classifier::default().classify(input)
}

fn normalize_exe_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(name);
    base.trim().to_ascii_lowercase()
}

fn normalize_exe_stem(name: &str) -> String {
    let base = normalize_exe_filename(name);
    base.strip_suffix(".exe").unwrap_or(&base).to_string()
}

const CORE_OS_EXCLUSIONS: &[&str] = &[
    "system",
    "registry",
    "smss",
    "csrss",
    "wininit",
    "winlogon",
    "services",
    "lsass",
    "lsaiso",
    "svchost",
    "dwm",
    "explorer",
    "fontdrvhost",
    "sihost",
    "taskhostw",
    "ctfmon",
    "runtimebroker",
    "applicationframehost",
    "shellexperiencehost",
    "startmenuexperiencehost",
    "searchhost",
    "searchindexer",
    "audiodg",
    "spoolsv",
    "wmiprvse",
    "dllhost",
    "conhost",
    "werfault",
    "msiexec",
    "tiworker",
    "trustedinstaller",
    "ntoskrnl",
];

const SECURITY_AND_ANTICHEAT_EXCLUSIONS: &[&str] = &[
    "msmpeng",
    "nissrv",
    "securityhealthservice",
    "securityhealthsystray",
    "mpdefendercorservice",
    "mpdefendercore",
    "csfalconservice",
    "sentinelagent",
    "bdservicehost",
    "avp",
    "ekrn",
    "egui",
    "easyanticheat",
    "easyanticheat_eos",
    "beservice",
    "bedaisy",
    "vgk",
    "vgc",
    "vgtray",
    "pnkbstra",
    "pnkbstrb",
    "gameguard",
    "nprotect",
    "xigncode",
    "mhyprot2",
    "faceitclient",
    "valorant-win64-shipping",
    "fortniteclient-win64-shipping",
];

const REMOTE_VPN_ACCESSIBILITY_EXCLUSIONS: &[&str] = &[
    "sunshine",
    "apollo",
    "parsecd",
    "parsec",
    "mstsc",
    "rdpclip",
    "anydesk",
    "teamviewer",
    "rustdesk",
    "wireguard",
    "wg",
    "openvpn",
    "tailscaled",
    "tailscale-ipn",
    "1password",
    "bitwarden",
    "keepass",
    "keepassxc",
    "narrator",
    "osk",
    "nvda",
];

const MESH_SELF_EXCLUSIONS: &[&str] = &[
    "mesh-agent",
    "mesh-agent-user",
    "mesh-daemon",
    "mesh-launch",
    "mesh-desktop",
    "mesh",
];

const ANTICHEAT_DLL_MARKERS: &[&str] = &[
    "easyanticheat",
    "beclient",
    "battleye",
    "vanguard",
    "gameguard",
    "xigncode",
];

fn match_known_tool(stem: &str, input: &ClassifyInput) -> Option<ClassificationResult> {
    let args_lower: Vec<String> = input
        .args
        .iter()
        .map(|a| a.to_ascii_lowercase())
        .collect();

    match stem {
        "ffmpeg" | "ffprobe" => Some(ClassificationResult {
            class: TaskClass::A2,
            restartability: Restartability::Chunkable(PlannerKind::Ffmpeg),
            stage: ClassificationStage::KnownTool,
            reason: format!("known chunkable media tool ({stem})"),
        }),
        "blender" => Some(ClassificationResult {
            class: TaskClass::A2,
            restartability: Restartability::Chunkable(PlannerKind::Blender),
            stage: ClassificationStage::KnownTool,
            reason: "known chunkable 3D renderer (blender)".to_string(),
        }),
        "cl" | "link" | "lib" | "msbuild" | "devenv" | "rustc" | "cargo" | "ninja" | "cmake"
        | "gcc" | "g++" | "clang" | "clang++" | "lld" | "lld-link" | "nmake" | "javac"
        | "dotnet" => {
            if stem == "cargo" && args_lower.first().is_some_and(|a| a == "test" || a == "nextest")
                || stem == "dotnet" && args_lower.first().is_some_and(|a| a == "test")
            {
                return Some(ClassificationResult {
                    class: TaskClass::A2,
                    restartability: Restartability::Chunkable(PlannerKind::TestShard),
                    stage: ClassificationStage::KnownTool,
                    reason: format!("known sharded test runner ({stem})"),
                });
            }
            Some(ClassificationResult {
                class: TaskClass::A2,
                restartability: Restartability::Chunkable(PlannerKind::Build),
                stage: ClassificationStage::KnownTool,
                reason: format!("known chunkable build/compiler tool ({stem})"),
            })
        }
        "pytest" | "py.test" | "ctest" | "cargo-nextest" | "jest" | "vitest" => {
            Some(ClassificationResult {
                class: TaskClass::A2,
                restartability: Restartability::Chunkable(PlannerKind::TestShard),
                stage: ClassificationStage::KnownTool,
                reason: format!("known sharded test runner ({stem})"),
            })
        }
        "python" | "python3" | "py" => {
            if input.dynamic.stdin_interactive {
                return None;
            }
            let is_pytest = args_lower.windows(2).any(|w| w == ["-m", "pytest"])
                || args_lower.iter().any(|a| a.ends_with("pytest.py"));
            if is_pytest {
                Some(ClassificationResult {
                    class: TaskClass::A2,
                    restartability: Restartability::Chunkable(PlannerKind::TestShard),
                    stage: ClassificationStage::KnownTool,
                    reason: "python -m pytest test runner".to_string(),
                })
            } else if args_lower.iter().any(|a| a.contains("map") || a == "--mesh-map") {
                Some(ClassificationResult {
                    class: TaskClass::A2,
                    restartability: Restartability::Chunkable(PlannerKind::PythonMap),
                    stage: ClassificationStage::KnownTool,
                    reason: "python map-style batch workload".to_string(),
                })
            } else {
                Some(ClassificationResult {
                    class: TaskClass::A1,
                    restartability: Restartability::Restartable,
                    stage: ClassificationStage::KnownTool,
                    reason: "non-interactive python batch script".to_string(),
                })
            }
        }
        "ollama" | "llama-server" | "lmstudio" | "lm-studio" | "vllm"
        | "text-generation-launcher" | "koboldcpp" => {
            // Two very different shapes share these names:
            //
            //   ollama serve                -> a long-lived server holding a model
            //   ollama run llama3 "prompt"  -> a one-shot generation that exits
            //
            // Only the second can be replayed elsewhere. Killing a server to
            // "offload" it destroys what the user was using, and a worker would
            // need the same weights already pulled. Classifying both as
            // AppCheckpoint meant the one-shot case was never offloaded either.
            let is_server = match stem {
                "ollama" => args_lower.first().is_some_and(|a| a == "serve"),
                // llama-server / vllm / koboldcpp are servers by construction;
                // there is no meaningful one-shot mode to replay.
                _ => true,
            };
            if is_server {
                Some(ClassificationResult {
                    class: TaskClass::B,
                    restartability: Restartability::AppCheckpoint,
                    stage: ClassificationStage::KnownTool,
                    reason: format!("known model-serving LLM runtime ({stem})"),
                })
            } else {
                // `ollama run ...` is a batch generation: no interactive stdin,
                // and it exits with the answer. Safe to restart on a peer.
                Some(ClassificationResult {
                    class: TaskClass::A1,
                    restartability: Restartability::Restartable,
                    stage: ClassificationStage::KnownTool,
                    reason: format!("one-shot LLM generation ({stem} run)"),
                })
            }
        }
        "cyberpunk2077" | "eldenring" | "witcher3" | "bg3" | "bg3_dx11" | "starfield"
        | "hogwartslegacy" | "rdr2" | "gta5" | "dota2" | "forzahorizon5" | "flightsimulator"
        | "factorio" | "satisfactory" | "acad" | "solidworks" | "sldworks" | "maya"
        | "3dsmax" | "houdini" | "unrealeditor" => Some(ClassificationResult {
            class: TaskClass::C,
            restartability: Restartability::StreamOnly,
            stage: ClassificationStage::KnownTool,
            reason: format!("known interactive GPU/3D game or CAD app ({stem})"),
        }),
        _ => None,
    }
}

fn match_pe_inspection(pe: &PeInfo) -> Option<ClassificationResult> {
    if pe.subsystem == PeSubsystem::Native {
        return Some(ClassificationResult {
            class: TaskClass::D,
            restartability: Restartability::Pinned,
            stage: ClassificationStage::PeInspection,
            reason: "PE Native subsystem binary pinned local".to_string(),
        });
    }

    if pe.imports_any(&["ggml", "llama"]) {
        return Some(ClassificationResult {
            class: TaskClass::B,
            restartability: Restartability::AppCheckpoint,
            stage: ClassificationStage::PeInspection,
            reason: "PE imports LLM runtime (ggml/llama)".to_string(),
        });
    }

    let has_cuda = pe.imports_any(&["nvcuda", "cudart", "cublas", "opencl"]);
    let has_3d = pe.imports_any(&["d3d11", "d3d12", "vulkan", "opengl32"]);

    if pe.subsystem == PeSubsystem::Console && has_cuda && !has_3d {
        return Some(ClassificationResult {
            class: TaskClass::A1,
            restartability: Restartability::Restartable,
            stage: ClassificationStage::PeInspection,
            reason: "console PE importing CUDA/compute libraries".to_string(),
        });
    }

    if pe.subsystem == PeSubsystem::Gui && has_3d {
        return Some(ClassificationResult {
            class: TaskClass::C,
            restartability: Restartability::StreamOnly,
            stage: ClassificationStage::PeInspection,
            reason: "GUI PE importing D3D11/D3D12/Vulkan/OpenGL".to_string(),
        });
    }

    None
}

fn match_dynamic_traits(input: &ClassifyInput) -> Option<ClassificationResult> {
    let d = &input.dynamic;
    if d.stdin_interactive {
        return Some(ClassificationResult {
            class: TaskClass::D,
            restartability: Restartability::Pinned,
            stage: ClassificationStage::DynamicTraits,
            reason: "interactive terminal reading stdin".to_string(),
        });
    }
    if d.child_fanout >= 3 {
        return Some(ClassificationResult {
            class: TaskClass::A2,
            restartability: Restartability::Chunkable(PlannerKind::Build),
            stage: ClassificationStage::DynamicTraits,
            reason: format!("high child-process fan-out ({})", d.child_fanout),
        });
    }
    if (d.is_fullscreen || d.sustained_gpu_3d) && d.created_window {
        return Some(ClassificationResult {
            class: TaskClass::C,
            restartability: Restartability::StreamOnly,
            stage: ClassificationStage::DynamicTraits,
            reason: "windowed app with fullscreen or sustained 3D GPU load".to_string(),
        });
    }
    if d.sustained_gpu_compute && !d.created_window {
        return Some(ClassificationResult {
            class: TaskClass::A1,
            restartability: Restartability::Restartable,
            stage: ClassificationStage::DynamicTraits,
            reason: "headless sustained GPU compute workload".to_string(),
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a minimal valid PE32+ image in memory with the requested subsystem and imported DLLs.
    fn build_synthetic_pe64(subsystem: u16, dlls: &[&str]) -> Vec<u8> {
        let mut buf = vec![0u8; 0x400];
        buf[0..2].copy_from_slice(b"MZ");
        let pe_off = 0x80usize;
        buf[0x3C..0x40].copy_from_slice(&(pe_off as u32).to_le_bytes());
        buf[pe_off..pe_off + 4].copy_from_slice(b"PE\0\0");

        let coff = pe_off + 4;
        buf[coff..coff + 2].copy_from_slice(&0x8664u16.to_le_bytes()); // Machine AMD64
        buf[coff + 2..coff + 4].copy_from_slice(&1u16.to_le_bytes()); // NumberOfSections = 1
        let opt_size = 240u16;
        buf[coff + 16..coff + 18].copy_from_slice(&opt_size.to_le_bytes());

        let opt = coff + 20;
        buf[opt..opt + 2].copy_from_slice(&0x020Bu16.to_le_bytes()); // PE32+ magic
        buf[opt + 68..opt + 70].copy_from_slice(&subsystem.to_le_bytes());

        // Single .rdata section at RVA 0x1000, RawOffset 0x200, Size 0x200
        let sec = opt + opt_size as usize;
        buf[sec..sec + 6].copy_from_slice(b".rdata");
        buf[sec + 8..sec + 12].copy_from_slice(&0x200u32.to_le_bytes()); // VirtualSize
        buf[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes()); // VirtualAddress
        buf[sec + 16..sec + 20].copy_from_slice(&0x200u32.to_le_bytes()); // SizeOfRawData
        buf[sec + 20..sec + 24].copy_from_slice(&0x200u32.to_le_bytes()); // PointerToRawData

        if !dlls.is_empty() {
            // DataDirectory[1] (Import) at opt + 112 + 8 = opt + 120
            buf[opt + 120..opt + 124].copy_from_slice(&0x1000u32.to_le_bytes());
            buf[opt + 124..opt + 128].copy_from_slice(&0x100u32.to_le_bytes());

            let desc_base = 0x200usize;
            let mut str_cursor = desc_base + (dlls.len() + 1) * 20;
            for (i, dll) in dlls.iter().enumerate() {
                let d_off = desc_base + i * 20;
                let name_rva = 0x1000u32 + (str_cursor - 0x200) as u32;
                buf[d_off + 12..d_off + 16].copy_from_slice(&name_rva.to_le_bytes());
                buf[d_off + 16..d_off + 20].copy_from_slice(&0x1180u32.to_le_bytes());
                let bytes = dll.as_bytes();
                buf[str_cursor..str_cursor + bytes.len()].copy_from_slice(bytes);
                buf[str_cursor + bytes.len()] = 0;
                str_cursor += bytes.len() + 1;
            }
        }
        buf
    }

    #[test]
    fn pe_parser_inspects_subsystems_and_imports() {
        let pe_gui =
            PeInfo::parse_bytes(&build_synthetic_pe64(2, &["d3d12.dll", "kernel32.dll"]))
                .expect("parse gui pe");
        assert!(pe_gui.is_64bit);
        assert_eq!(pe_gui.subsystem, PeSubsystem::Gui);
        assert!(pe_gui.imports_any(&["d3d12"]));

        let pe_cui =
            PeInfo::parse_bytes(&build_synthetic_pe64(3, &["nvcuda.dll"])).expect("parse cui pe");
        assert_eq!(pe_cui.subsystem, PeSubsystem::Console);
        assert!(pe_cui.imports_any(&["nvcuda"]));

        // Live Windows cmd.exe smoke check if present.
        let cmd_path = Path::new(r"C:\Windows\System32\cmd.exe");
        if cmd_path.exists() {
            let real_pe = PeInfo::from_path(cmd_path).expect("parse cmd.exe");
            assert_eq!(real_pe.subsystem, PeSubsystem::Console);
        }
    }

    #[test]
    fn pipeline_precedence_overrides_learned_and_dynamic() {
        let cfg = ClassifierConfig {
            user_overrides: vec![UserOverrideRule {
                exe_pattern: "blender.exe".to_string(),
                action: UserOverrideKind::AlwaysLocal,
            }],
            extra_exclusions: vec!["corp_secret_tool.exe".to_string()],
            learned_confidence_threshold: 0.80,
        };
        let c = Classifier::new(cfg);

        // User override beats known tool blender -> D/Pinned.
        let r = c.classify(&ClassifyInput::for_exe("blender.exe"));
        assert_eq!(r.class, TaskClass::D);
        assert_eq!(r.restartability, Restartability::Pinned);
        assert_eq!(r.stage, ClassificationStage::UserOverride);

        // Extra exclusion -> D/Pinned.
        let r2 = c.classify(&ClassifyInput::for_exe("corp_secret_tool.exe"));
        assert_eq!(r2.class, TaskClass::D);
        assert_eq!(r2.stage, ClassificationStage::DefaultExclusion);

        // High-confidence learned profile beats default fallback.
        let mut learned_in = ClassifyInput::for_exe("custom_unknown_solver.exe");
        learned_in.learned = Some(LearnedProfileHint {
            class: TaskClass::A2,
            restartability: Restartability::Chunkable(PlannerKind::GenericShard),
            confidence: 0.92,
        });
        let r3 = c.classify(&learned_in);
        assert_eq!(r3.class, TaskClass::A2);
        assert_eq!(
            r3.restartability,
            Restartability::Chunkable(PlannerKind::GenericShard)
        );
        assert_eq!(r3.stage, ClassificationStage::LearnedProfile);
    }

    #[test]
    fn corpus_of_at_least_50_executables() {
        let gui_d3d11 = PeInfo::parse_bytes(&build_synthetic_pe64(2, &["d3d11.dll"])).unwrap();
        let gui_d3d12 = PeInfo::parse_bytes(&build_synthetic_pe64(2, &["d3d12.dll"])).unwrap();
        let gui_vulkan = PeInfo::parse_bytes(&build_synthetic_pe64(2, &["vulkan-1.dll"])).unwrap();
        let gui_opengl = PeInfo::parse_bytes(&build_synthetic_pe64(2, &["opengl32.dll"])).unwrap();
        let cui_cuda = PeInfo::parse_bytes(&build_synthetic_pe64(3, &["nvcuda.dll"])).unwrap();
        let cui_ggml = PeInfo::parse_bytes(&build_synthetic_pe64(3, &["ggml.dll"])).unwrap();
        let native_sys = PeInfo::parse_bytes(&build_synthetic_pe64(1, &[])).unwrap();
        let gui_plain = PeInfo::parse_bytes(&build_synthetic_pe64(2, &["user32.dll"])).unwrap();
        let cui_plain = PeInfo::parse_bytes(&build_synthetic_pe64(3, &["kernel32.dll"])).unwrap();

        let cases: Vec<(ClassifyInput, TaskClass, Restartability)> = vec![
            // --- Core OS / Session / Security / Anti-cheat exclusions (Class D, Pinned) ---
            (ClassifyInput::for_exe("System"), TaskClass::D, Restartability::Pinned),
            (ClassifyInput::for_exe("smss.exe"), TaskClass::D, Restartability::Pinned),
            (ClassifyInput::for_exe("csrss.exe"), TaskClass::D, Restartability::Pinned),
            (ClassifyInput::for_exe("wininit.exe"), TaskClass::D, Restartability::Pinned),
            (ClassifyInput::for_exe("winlogon.exe"), TaskClass::D, Restartability::Pinned),
            (ClassifyInput::for_exe("services.exe"), TaskClass::D, Restartability::Pinned),
            (ClassifyInput::for_exe("lsass.exe"), TaskClass::D, Restartability::Pinned),
            (ClassifyInput::for_exe("svchost.exe"), TaskClass::D, Restartability::Pinned),
            (ClassifyInput::for_exe("dwm.exe"), TaskClass::D, Restartability::Pinned),
            (ClassifyInput::for_exe("explorer.exe"), TaskClass::D, Restartability::Pinned),
            (ClassifyInput::for_exe("fontdrvhost.exe"), TaskClass::D, Restartability::Pinned),
            (ClassifyInput::for_exe("MsMpEng.exe"), TaskClass::D, Restartability::Pinned),
            (ClassifyInput::for_exe("SecurityHealthService.exe"), TaskClass::D, Restartability::Pinned),
            (ClassifyInput::for_exe("EasyAntiCheat_EOS.exe"), TaskClass::D, Restartability::Pinned),
            (ClassifyInput::for_exe("BEService.exe"), TaskClass::D, Restartability::Pinned),
            (ClassifyInput::for_exe("vgc.exe"), TaskClass::D, Restartability::Pinned),
            (ClassifyInput::for_exe("VALORANT-Win64-Shipping.exe"), TaskClass::D, Restartability::Pinned),
            (ClassifyInput::for_exe("sunshine.exe"), TaskClass::D, Restartability::Pinned),
            (ClassifyInput::for_exe("1Password.exe"), TaskClass::D, Restartability::Pinned),
            (ClassifyInput::for_exe("wireguard.exe"), TaskClass::D, Restartability::Pinned),
            (ClassifyInput::for_exe("mesh-agent.exe"), TaskClass::D, Restartability::Pinned),
            (ClassifyInput::for_exe("mesh-daemon.exe"), TaskClass::D, Restartability::Pinned),
            (
                ClassifyInput {
                    exe_name: "protected_tool.exe".into(),
                    is_protected_ppl: true,
                    ..Default::default()
                },
                TaskClass::D,
                Restartability::Pinned,
            ),
            (
                ClassifyInput {
                    exe_name: "game_with_eac.exe".into(),
                    has_anti_cheat_marker: true,
                    ..Default::default()
                },
                TaskClass::D,
                Restartability::Pinned,
            ),
            // --- Known Class A2 Chunkable Tools ---
            (ClassifyInput::for_exe("ffmpeg.exe"), TaskClass::A2, Restartability::Chunkable(PlannerKind::Ffmpeg)),
            (ClassifyInput::for_exe("blender.exe"), TaskClass::A2, Restartability::Chunkable(PlannerKind::Blender)),
            (ClassifyInput::for_exe("cl.exe"), TaskClass::A2, Restartability::Chunkable(PlannerKind::Build)),
            (ClassifyInput::for_exe("link.exe"), TaskClass::A2, Restartability::Chunkable(PlannerKind::Build)),
            (ClassifyInput::for_exe("MSBuild.exe"), TaskClass::A2, Restartability::Chunkable(PlannerKind::Build)),
            (ClassifyInput::for_exe("rustc.exe"), TaskClass::A2, Restartability::Chunkable(PlannerKind::Build)),
            (ClassifyInput::for_exe("cargo.exe").with_args(vec!["build".into()]), TaskClass::A2, Restartability::Chunkable(PlannerKind::Build)),
            (ClassifyInput::for_exe("cargo.exe").with_args(vec!["test".into()]), TaskClass::A2, Restartability::Chunkable(PlannerKind::TestShard)),
            (ClassifyInput::for_exe("ninja.exe"), TaskClass::A2, Restartability::Chunkable(PlannerKind::Build)),
            (ClassifyInput::for_exe("cmake.exe"), TaskClass::A2, Restartability::Chunkable(PlannerKind::Build)),
            (ClassifyInput::for_exe("clang++.exe"), TaskClass::A2, Restartability::Chunkable(PlannerKind::Build)),
            (ClassifyInput::for_exe("pytest.exe"), TaskClass::A2, Restartability::Chunkable(PlannerKind::TestShard)),
            (ClassifyInput::for_exe("python.exe").with_args(vec!["-m".into(), "pytest".into()]), TaskClass::A2, Restartability::Chunkable(PlannerKind::TestShard)),
            (ClassifyInput::for_exe("python.exe").with_args(vec!["train.py".into()]), TaskClass::A1, Restartability::Restartable),
            (ClassifyInput::for_exe("python.exe").with_args(vec!["--mesh-map".into(), "process.py".into()]), TaskClass::A2, Restartability::Chunkable(PlannerKind::PythonMap)),
            // --- Known Class B Model Servers ---
            // `ollama serve` holds a model in memory: restarted elsewhere it would
            // need the same weights and would lose warm state, so it stays local.
            (ClassifyInput::for_exe("ollama.exe").with_args(vec!["serve".into()]), TaskClass::B, Restartability::AppCheckpoint),
            // `ollama run ...` is a one-shot generation that exits with the
            // answer, so it *can* be replayed on a peer. Both used to be
            // AppCheckpoint, which meant no LLM work was ever offloaded.
            (ClassifyInput::for_exe("ollama.exe").with_args(vec!["run".into(), "llama3".into(), "hi".into()]), TaskClass::A1, Restartability::Restartable),
            (ClassifyInput::for_exe("llama-server.exe"), TaskClass::B, Restartability::AppCheckpoint),
            (ClassifyInput::for_exe("lmstudio.exe"), TaskClass::B, Restartability::AppCheckpoint),
            (ClassifyInput::for_exe("vllm.exe"), TaskClass::B, Restartability::AppCheckpoint),
            // --- Known Class C Games / 3D CAD ---
            (ClassifyInput::for_exe("cyberpunk2077.exe"), TaskClass::C, Restartability::StreamOnly),
            (ClassifyInput::for_exe("eldenring.exe"), TaskClass::C, Restartability::StreamOnly),
            (ClassifyInput::for_exe("witcher3.exe"), TaskClass::C, Restartability::StreamOnly),
            (ClassifyInput::for_exe("factorio.exe"), TaskClass::C, Restartability::StreamOnly),
            (ClassifyInput::for_exe("acad.exe"), TaskClass::C, Restartability::StreamOnly),
            // --- PE Inspection ---
            (ClassifyInput::for_exe("dx11_viewer.exe").with_pe(gui_d3d11), TaskClass::C, Restartability::StreamOnly),
            (ClassifyInput::for_exe("dx12_sim.exe").with_pe(gui_d3d12), TaskClass::C, Restartability::StreamOnly),
            (ClassifyInput::for_exe("vk_engine.exe").with_pe(gui_vulkan), TaskClass::C, Restartability::StreamOnly),
            (ClassifyInput::for_exe("gl_cad.exe").with_pe(gui_opengl), TaskClass::C, Restartability::StreamOnly),
            (ClassifyInput::for_exe("cuda_bench.exe").with_pe(cui_cuda), TaskClass::A1, Restartability::Restartable),
            (ClassifyInput::for_exe("ggml_runner.exe").with_pe(cui_ggml), TaskClass::B, Restartability::AppCheckpoint),
            (ClassifyInput::for_exe("autochk.exe").with_pe(native_sys), TaskClass::D, Restartability::Pinned),
            // --- Dynamic Traits & Conservative Defaults ---
            (
                ClassifyInput::for_exe("interactive_repl.exe").with_dynamic(DynamicTraits {
                    stdin_interactive: true,
                    ..Default::default()
                }),
                TaskClass::D,
                Restartability::Pinned,
            ),
            (
                ClassifyInput::for_exe("custom_make.exe").with_dynamic(DynamicTraits {
                    child_fanout: 8,
                    ..Default::default()
                }),
                TaskClass::A2,
                Restartability::Chunkable(PlannerKind::Build),
            ),
            (
                ClassifyInput::for_exe("notepad_clone.exe").with_pe(gui_plain.clone()),
                TaskClass::D,
                Restartability::Pinned,
            ),
            (
                ClassifyInput {
                    exe_name: "streamable_gui.exe".into(),
                    pe: Some(gui_plain.clone()),
                    user_marked_streamable: true,
                    ..Default::default()
                },
                TaskClass::C,
                Restartability::StreamOnly,
            ),
            (
                ClassifyInput::for_exe("generic_cli_tool.exe").with_pe(cui_plain),
                TaskClass::A1,
                Restartability::Restartable,
            ),
        ];

        assert!(
            cases.len() >= 50,
            "expected >= 50 corpus executables, got {}",
            cases.len()
        );

        let classifier = Classifier::default();
        for (idx, (input, expected_class, expected_restart)) in cases.iter().enumerate() {
            let result = classifier.classify(input);
            assert_eq!(
                result.class, *expected_class,
                "case #{idx} ({}) class mismatch: got {:?} ({})",
                input.exe_name, result.class, result.reason
            );
            assert_eq!(
                result.restartability, *expected_restart,
                "case #{idx} ({}) restartability mismatch: got {:?} ({})",
                input.exe_name, result.restartability, result.reason
            );
        }
    }
}
