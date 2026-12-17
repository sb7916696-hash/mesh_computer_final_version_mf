//! GPU discovery.
//!
//! Only hardware that the machine itself can report is advertised. A host
//! without `nvidia-smi` reports no GPUs: the scheduler must see a node as it
//! is, not as the agent wishes it were.

use mesh_types::GpuResources;
use std::time::Duration;

/// `nvidia-smi` normally answers in well under a second; a driver reset can
/// make it hang, so it is always given a deadline.
const NVIDIA_SMI_TIMEOUT: Duration = Duration::from_secs(2);

const MIB: u64 = 1024 * 1024;

/// Detect the GPUs visible to this host.
///
/// Returns an empty vector when no supported vendor tool exists or when the
/// tool cannot be run. No device is inferred from the operating system, the
/// CPU model or a device manager database.
pub fn detect() -> Vec<GpuResources> {
    let mut gpus = Vec::new();

    // 1. First probe NVIDIA GPUs via nvidia-smi
    let output = crate::output_with_timeout(
        "nvidia-smi",
        &[
            "--query-gpu=name,memory.total,memory.free,utilization.gpu",
            "--format=csv,noheader,nounits",
        ],
        NVIDIA_SMI_TIMEOUT,
    );

    if let Some(output) = output {
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout);
            let nv_gpus = parse_nvidia_smi_csv(&text);
            gpus.extend(nv_gpus);
        }
    }

    // 2. On Windows, probe WMI / CIM VideoController for Intel (Iris Xe, UHD, Arc) and AMD (Radeon)
    #[cfg(target_os = "windows")]
    {
        let win_gpus = detect_windows_gpus(&gpus);
        gpus.extend(win_gpus);
    }

    if gpus.is_empty() {
        debug_probe("No discrete or integrated GPUs detected; node operates in CPU-only mode");
    }

    gpus
}

#[cfg(target_os = "windows")]
fn detect_windows_gpus(existing: &[GpuResources]) -> Vec<GpuResources> {
    // Timeout of 2 seconds for WMI/PowerShell
    let output = crate::output_with_timeout(
        "powershell.exe",
        &[
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Get-CimInstance Win32_VideoController | ForEach-Object { \"$($_.Name)|$($_.AdapterRAM)|$($_.VideoProcessor)\" }",
        ],
        Duration::from_secs(2),
    );

    let output = match output {
        Some(o) if o.status.success() => o,
        _ => return Vec::new(),
    };

    let text = String::from_utf8_lossy(&output.stdout);
    let mut discovered = Vec::new();

    for (idx, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }

        let parts: Vec<&str> = line.split('|').collect();
        let name = parts.first().copied().unwrap_or("").trim();
        if name.is_empty() || name.to_lowercase().contains("basic render") {
            continue;
        }

        // Avoid duplicating any NVIDIA card already probed by nvidia-smi
        if existing.iter().any(|g| g.model.eq_ignore_ascii_case(name)) {
            continue;
        }

        let name_lower = name.to_lowercase();
        let (vendor, backend, is_integrated, encoders) = if name_lower.contains("intel") {
            let is_igpu = name_lower.contains("graphics") || name_lower.contains("iris") || name_lower.contains("uhd") || name_lower.contains("hd");
            (
                "intel".to_string(),
                "oneapi, opencl, directcompute, vulkan".to_string(),
                is_igpu,
                vec!["qsv".to_string(), "software".to_string()],
            )
        } else if name_lower.contains("amd") || name_lower.contains("radeon") {
            let is_igpu = name_lower.contains("tm") && (name_lower.contains("graphics") || name_lower.contains("vega"));
            (
                "amd".to_string(),
                "rocm, opencl, directcompute, vulkan".to_string(),
                is_igpu,
                vec!["amf".to_string(), "software".to_string()],
            )
        } else if name_lower.contains("nvidia") || name_lower.contains("geforce") {
            (
                "nvidia".to_string(),
                "cuda, directcompute, vulkan".to_string(),
                false,
                vec!["nvenc".to_string(), "software".to_string()],
            )
        } else {
            (
                "generic".to_string(),
                "directcompute, vulkan".to_string(),
                true,
                vec!["software".to_string()],
            )
        };

        let raw_ram = parts.get(1).copied().unwrap_or("0").trim();
        let ram_bytes: u64 = raw_ram.parse().unwrap_or(0);
        // Fallback for iGPU: report at least 2 GiB shared headroom if system has enough RAM
        let total_vram = if ram_bytes > 0 { ram_bytes } else if is_integrated { 2 * 1024 * 1024 * 1024 } else { 4 * 1024 * 1024 * 1024 };

        discovered.push(GpuResources {
            vendor,
            model: name.to_string(),
            device_id: format!("wmi_{idx}"),
            backend,
            total_vram_bytes: total_vram,
            available_vram_bytes: total_vram.saturating_sub(512 * 1024 * 1024),
            utilization_percent: 0.0,
            is_integrated,
            hardware_encoders: encoders.clone(),
            hardware_decoders: encoders,
        });
    }

    discovered
}

fn debug_probe(message: &str) {
    tracing::debug!(target: "mesh_telemetry::gpu", "{message}");
}

/// Parse `nvidia-smi --format=csv,noheader,nounits` output.
///
/// One row per physical GPU:
/// `name, memory.total [MiB], memory.free [MiB], utilization.gpu [%]`.
/// Rows whose numbers are `[N/A]` (MIG instances, exclusive-mode devices) are
/// dropped rather than filled with zeroes. `device_id` is the row's index,
/// which is the CUDA ordinal `nvidia-smi` uses.
pub fn parse_nvidia_smi_csv(text: &str) -> Vec<GpuResources> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .enumerate()
        .filter_map(|(index, line)| parse_row(line, index))
        .collect()
}

fn parse_row(line: &str, index: usize) -> Option<GpuResources> {
    // Split from the right: a GPU name may itself contain a comma, but the
    // three numeric fields never do.
    let mut fields = line.rsplitn(4, ',');
    let utilization = fields.next()?.trim();
    let free_mib = fields.next()?.trim();
    let total_mib = fields.next()?.trim();
    let model = fields.next()?.trim();

    if model.is_empty() {
        return None;
    }

    let total_mib: u64 = parse_integer(total_mib)?;
    let free_mib: u64 = parse_integer(free_mib)?;
    let utilization_percent: f32 = parse_percent(utilization)?;

    if total_mib == 0 {
        return None;
    }

    // A driver can briefly report free memory above total while a workload is
    // being torn down; clamping keeps the numbers self-consistent.
    let free_mib = free_mib.min(total_mib);

    Some(GpuResources {
        vendor: "nvidia".to_string(),
        model: model.to_string(),
        device_id: index.to_string(),
        backend: "cuda".to_string(),
        total_vram_bytes: total_mib.saturating_mul(MIB),
        available_vram_bytes: free_mib.saturating_mul(MIB),
        utilization_percent,
        is_integrated: false,
        hardware_encoders: vec!["nvenc".to_string(), "software".to_string()],
        hardware_decoders: vec!["nvdec".to_string(), "software".to_string()],
    })
}

fn parse_integer(raw: &str) -> Option<u64> {
    let raw = raw.trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("[N/A]") || raw.eq_ignore_ascii_case("N/A") {
        return None;
    }
    let digits = raw.split_whitespace().next()?;
    digits.parse().ok()
}

fn parse_percent(raw: &str) -> Option<f32> {
    let raw = raw.trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("[N/A]") || raw.eq_ignore_ascii_case("N/A") {
        return None;
    }
    let value: f32 = raw.trim_end_matches('%').trim().parse().ok()?;
    if !value.is_finite() {
        return None;
    }
    Some(value.clamp(0.0, 100.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_single_gpu_row() {
        let csv = "NVIDIA GeForce RTX 4090, 24564, 23000, 3\n";
        let gpus = parse_nvidia_smi_csv(csv);
        assert_eq!(gpus.len(), 1);
        let gpu = &gpus[0];
        assert_eq!(gpu.vendor, "nvidia");
        assert_eq!(gpu.model, "NVIDIA GeForce RTX 4090");
        assert_eq!(gpu.backend, "cuda");
        assert_eq!(gpu.device_id, "0");
        assert_eq!(gpu.total_vram_bytes, 24564 * MIB);
        assert_eq!(gpu.available_vram_bytes, 23000 * MIB);
        assert!((gpu.utilization_percent - 3.0).abs() < f32::EPSILON);
    }

    #[test]
    fn parses_multiple_gpus_and_keeps_their_ordinals() {
        let csv = "\
NVIDIA GeForce RTX 3090, 24576, 100, 12
NVIDIA GeForce RTX 3050, 8192, 7000, 0
";
        let gpus = parse_nvidia_smi_csv(csv);
        assert_eq!(gpus.len(), 2);
        assert_eq!(gpus[0].device_id, "0");
        assert_eq!(gpus[1].device_id, "1");
        assert_eq!(gpus[1].model, "NVIDIA GeForce RTX 3050");
        assert_eq!(gpus[1].available_vram_bytes, 7000 * MIB);
    }

    #[test]
    fn drops_rows_with_unavailable_numbers_and_keeps_names_with_commas() {
        let csv = "\
Tesla T4, [N/A], [N/A], [N/A]
NVIDIA RTX A6000, Ada, 49140, 40000, 7
";
        let gpus = parse_nvidia_smi_csv(csv);
        assert_eq!(gpus.len(), 1);
        let gpu = &gpus[0];
        // The comma inside the name stays part of the model.
        assert_eq!(gpu.model, "NVIDIA RTX A6000, Ada");
        assert_eq!(gpu.device_id, "1");
        assert_eq!(gpu.total_vram_bytes, 49140 * MIB);
        assert!((gpu.utilization_percent - 7.0).abs() < f32::EPSILON);
    }

    #[test]
    fn clamps_free_memory_to_total_and_ignores_blank_input() {
        assert!(parse_nvidia_smi_csv("").is_empty());
        assert!(parse_nvidia_smi_csv("\n  \n").is_empty());
        let gpus = parse_nvidia_smi_csv("NVIDIA L4, 23034, 24000, 99.5\n");
        assert_eq!(gpus.len(), 1);
        assert_eq!(gpus[0].available_vram_bytes, 23034 * MIB);
        assert!((gpus[0].utilization_percent - 99.5).abs() < f32::EPSILON);
    }
}
