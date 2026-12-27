//! Mesh-Compute telemetry subsystem.
//!
//! Collects hardware and resource metrics from the local machine and reports
//! them to a coordinator over gRPC.
//!
//! Sampling runs at two speeds. [`TelemetryCollector::sample`] is cheap: it
//! refreshes CPU/memory from `sysinfo` and returns cached battery, thermal and
//! GPU state, so it is safe on a 5-second heartbeat. The state that requires
//! shelling out to platform tools is refreshed by
//! [`TelemetryCollector::refresh_slow`], which the agent runs on a blocking
//! thread roughly every 30 seconds.
//!
//! Nothing here is estimated. A probe that fails (no battery, locked-down CIM,
//! driver not installed) leaves the corresponding field `None` or empty.

pub mod gpu;
pub mod power;
pub mod thermal;

use mesh_proto::common::NodeId;
use mesh_proto::worker::worker_service_client::WorkerServiceClient;
use mesh_proto::worker::{CapabilitiesRequest, CapabilitiesResponse};
use mesh_types::{
    CpuResources, GpuResources, MemoryResources, NodeCapabilities, PlatformInfo, PowerState,
    StorageResources, ThermalState,
};
use std::time::Duration;
use sysinfo::System;
use tracing::debug;

/// Runs a platform probe and kills it if it outlives `timeout`.
///
/// `powershell`, `nvidia-smi` and `pmset` are all capable of hanging on a
/// wedged driver or service. Blocking forever would take the agent's telemetry
/// with it, so every probe is bounded and failures become `None`.
pub(crate) fn output_with_timeout(
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> Option<std::process::Output> {
    use std::process::{Command, Stdio};
    use std::time::Instant;

    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            debug!(program, %error, "telemetry probe could not be started");
            return None;
        }
    };

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    debug!(program, ?timeout, "telemetry probe timed out");
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                debug!(program, %error, "telemetry probe wait failed");
                return None;
            }
        }
    }

    match child.wait_with_output() {
        Ok(output) => Some(output),
        Err(error) => {
            debug!(program, %error, "telemetry probe output could not be read");
            None
        }
    }
}

pub struct TelemetryCollector {
    system: System,
    /// Last successful battery reading; `None` until [`Self::refresh_slow`] has
    /// run and on machines without a battery.
    power: Option<PowerState>,
    /// Last successful thermal reading; `None` until [`Self::refresh_slow`].
    thermal: Option<ThermalState>,
    /// Last successful GPU scan; empty until [`Self::refresh_slow`].
    gpus: Vec<GpuResources>,
}

impl TelemetryCollector {
    pub fn new() -> Self {
        let system = System::new_all();
        Self {
            system,
            power: None,
            thermal: None,
            gpus: Vec::new(),
        }
    }

    /// Sample current metrics. Call periodically.
    ///
    /// Cheap by construction: CPU and memory come from `sysinfo`; battery,
    /// thermal and GPU values are whatever the last [`Self::refresh_slow`]
    /// stored.
    pub fn sample(&mut self) -> NodeCapabilities {
        self.system.refresh_cpu_all();
        self.system.refresh_memory();

        let cpus = self.system.cpus();
        let cpu_model = cpus
            .first()
            .map(|c| c.brand().to_string())
            .unwrap_or_default();
        let physical_cores = self.system.physical_core_count().unwrap_or(0) as u32;
        let logical_cores = cpus.len() as u32;
        let cpu_usage: f32 = if cpus.is_empty() {
            0.0
        } else {
            cpus.iter().map(|c| c.cpu_usage()).sum::<f32>() / cpus.len() as f32
        };

        let total_mem = self.system.total_memory();
        let used_mem = self.system.used_memory();
        let available_mem = self.system.available_memory();

        // Real free space on the fixed disks. Removable media is ignored so a
        // plugged-in USB stick cannot inflate the capacity we advertise.
        let mut storage_available: u64 = 0;
        let disks = sysinfo::Disks::new_with_refreshed_list();
        for disk in disks.list() {
            if disk.is_removable() {
                continue;
            }
            storage_available = storage_available.saturating_add(disk.available_space());
        }

        let caps = NodeCapabilities {
            cpu: CpuResources {
                model: cpu_model,
                vendor: String::new(),
                architecture: std::env::consts::ARCH.to_string(),
                physical_cores,
                logical_cores,
                available_millis: (logical_cores as u64) * 1000,
                utilization_percent: cpu_usage,
            },
            memory: MemoryResources {
                total_bytes: total_mem,
                available_bytes: available_mem,
                used_bytes: used_mem,
                reserved_bytes: 0,
                pressure_percent: if total_mem > 0 {
                    (used_mem as f32 / total_mem as f32) * 100.0
                } else {
                    0.0
                },
            },
            storage: StorageResources {
                available_bytes: storage_available,
                ..Default::default()
            },
            platform: PlatformInfo {
                os_name: std::env::consts::OS.to_string(),
                os_version: String::new(),
                architecture: std::env::consts::ARCH.to_string(),
                hostname: System::host_name().unwrap_or_default(),
            },
            // This process executes shell/native workloads directly.
            runtimes: vec!["native".to_string()],
            gpus: self.gpus.clone(),
            power: self.power.clone(),
            thermal: self.thermal.clone(),
            ..Default::default()
        };

        debug!(
            "sampled: cpu={:.1}% mem={}/{}",
            cpu_usage, used_mem, total_mem
        );
        caps
    }

    /// Re-read the slow-moving hardware state: battery, thermals and GPUs.
    ///
    /// This blocks while platform tools run, so call it from
    /// `tokio::task::spawn_blocking` (the agent does this every ~30 s). Values
    /// that cannot be read are stored as `None`/empty rather than kept stale
    /// forever, because an unplugged laptop must stop advertising "on AC".
    pub fn refresh_slow(&mut self) {
        self.power = power::sample();
        self.thermal = thermal::sample();
        self.gpus = gpu::detect();

        debug!(
            power = self.power.is_some(),
            thermal = self.thermal.is_some(),
            gpus = self.gpus.len(),
            "refreshed slow telemetry"
        );
    }

    /// Blocking sample with a delay to get accurate CPU usage.
    pub async fn sample_with_delay(&mut self, delay: Duration) -> NodeCapabilities {
        self.system.refresh_cpu_all();
        tokio::time::sleep(delay).await;
        self.sample()
    }
}

impl Default for TelemetryCollector {
    fn default() -> Self {
        Self::new()
    }
}

/// Reports sampled telemetry to a coordinator over gRPC.
pub struct TelemetryReporter {
    client: WorkerServiceClient<tonic::transport::Channel>,
    collector: TelemetryCollector,
    node_id: String,
    interval: Duration,
}

impl TelemetryReporter {
    /// Connect to a coordinator endpoint.
    pub async fn connect(
        endpoint: &str,
        node_id: impl Into<String>,
    ) -> Result<Self, tonic::transport::Error> {
        let client = WorkerServiceClient::connect(endpoint.to_string()).await?;
        Ok(Self {
            client,
            collector: TelemetryCollector::new(),
            node_id: node_id.into(),
            interval: Duration::from_secs(5),
        })
    }

    pub fn with_interval(mut self, interval: Duration) -> Self {
        self.interval = interval;
        self
    }

    /// Sample and report capabilities once. Returns the coordinator's `ok` flag.
    pub async fn report_once(&mut self) -> Result<bool, tonic::Status> {
        let caps = self.collector.sample();
        let capabilities_json = serde_json::to_string(&caps).unwrap_or_default();
        let req = CapabilitiesRequest {
            node_id: Some(NodeId {
                value: self.node_id.clone(),
            }),
            capabilities_json,
        };
        let resp: tonic::Response<CapabilitiesResponse> =
            self.client.report_capabilities(req).await?;
        Ok(resp.into_inner().ok)
    }

    /// Run the reporting loop indefinitely.
    pub async fn run(&mut self) {
        let mut ticker = tokio::time::interval(self.interval);
        loop {
            ticker.tick().await;
            if let Err(e) = self.report_once().await {
                tracing::warn!("telemetry report failed: {}", e);
            }
        }
    }
}

/// Start reporting telemetry to a coordinator in a loop.
pub async fn start_reporting(endpoint: String, node_id: String, interval: Duration) {
    match TelemetryReporter::connect(&endpoint, node_id).await {
        Ok(mut reporter) => {
            reporter = reporter.with_interval(interval);
            reporter.run().await;
        }
        Err(e) => {
            tracing::error!("telemetry reporter connect failed: {}", e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mesh_proto::worker::worker_service_server::{WorkerService, WorkerServiceServer};
    use tonic::{Request, Response, Status};

    #[test]
    fn sampled_capabilities_serialize() {
        let mut collector = TelemetryCollector::new();
        let caps = collector.sample();
        let json = serde_json::to_string(&caps).unwrap();
        assert!(!json.is_empty());
        assert!(json.contains("logical_cores"));
    }

    #[test]
    fn fresh_collector_reports_no_cached_hardware() {
        // The cache is filled by refresh_slow(), never by the constructor or by
        // the heartbeat path, so a caller that never refreshes sees "unknown".
        let mut collector = TelemetryCollector::new();
        let caps = collector.sample();
        assert!(caps.power.is_none());
        assert!(caps.thermal.is_none());
        assert!(caps.gpus.is_empty());
    }

    #[test]
    fn power_and_thermal_and_gpus_serialize_when_set() {
        let caps = NodeCapabilities {
            power: Some(PowerState {
                on_battery: true,
                charging: false,
                battery_percent: Some(42.5),
                seconds_remaining: Some(3_600),
                source: "linux-sysfs".to_string(),
            }),
            thermal: Some(ThermalState {
                max_temp_c: Some(61.5),
                throttled: true,
                source: "linux-sysfs".to_string(),
            }),
            gpus: vec![GpuResources {
                vendor: "nvidia".to_string(),
                model: "NVIDIA GeForce RTX 4090".to_string(),
                device_id: "0".to_string(),
                backend: "cuda".to_string(),
                total_vram_bytes: 24 * 1024 * 1024 * 1024,
                available_vram_bytes: 20 * 1024 * 1024 * 1024,
                utilization_percent: 7.0,
                ..Default::default()
            }],
            ..Default::default()
        };

        let json = serde_json::to_string(&caps).unwrap();
        assert!(json.contains("\"power\""));
        assert!(json.contains("\"thermal\""));
        assert!(json.contains("linux-sysfs"));
        assert!(json.contains("42.5"));
        assert!(json.contains("61.5"));
        assert!(json.contains("cuda"));

        let back: NodeCapabilities = serde_json::from_str(&json).unwrap();
        assert_eq!(back.power.expect("power").battery_percent, Some(42.5));
        assert_eq!(back.thermal.expect("thermal").max_temp_c, Some(61.5));
        assert_eq!(back.gpus.len(), 1);
        assert_eq!(back.gpus[0].backend, "cuda");
    }

    #[test]
    fn refresh_slow_populates_only_real_readings() {
        // Exercises the real probes. Every accepted value must carry a source
        // that proves where it came from and stay inside a physical range;
        // `None` is a valid outcome on headless machines.
        let mut collector = TelemetryCollector::new();
        collector.refresh_slow();
        let caps = collector.sample();

        if let Some(power) = &caps.power {
            assert!(
                matches!(
                    power.source.as_str(),
                    "windows-cim" | "linux-sysfs" | "macos-pmset"
                ),
                "unexpected power source {}",
                power.source
            );
            if let Some(percent) = power.battery_percent {
                assert!((0.0..=100.0).contains(&percent));
            }
        }

        if let Some(thermal) = &caps.thermal {
            assert!(
                matches!(
                    thermal.source.as_str(),
                    "windows-cim" | "linux-sysfs" | "macos-pmset"
                ),
                "unexpected thermal source {}",
                thermal.source
            );
            if let Some(celsius) = thermal.max_temp_c {
                assert!((0.0..=150.0).contains(&celsius));
            }
        }

        // Real GPU detectors cover NVIDIA (nvidia-smi) and Windows CIM Intel/AMD adapters.
        for gpu in &caps.gpus {
            assert!(
                matches!(gpu.vendor.as_str(), "nvidia" | "intel" | "amd" | "generic" | "unknown"),
                "unexpected GPU vendor {}",
                gpu.vendor
            );
            assert!(!gpu.backend.is_empty());
            assert!(gpu.available_vram_bytes <= gpu.total_vram_bytes);
        }
    }

    #[derive(Default)]
    struct TestSvc;

    #[tonic::async_trait]
    impl WorkerService for TestSvc {
        async fn register(
            &self,
            _request: Request<mesh_proto::worker::RegisterRequest>,
        ) -> Result<Response<mesh_proto::worker::RegisterResponse>, Status> {
            Ok(Response::new(mesh_proto::worker::RegisterResponse {
                accepted: true,
                reason: String::new(),
                lease_duration_ms: 0,
            }))
        }

        async fn heartbeat(
            &self,
            _request: Request<mesh_proto::worker::HeartbeatRequest>,
        ) -> Result<Response<mesh_proto::worker::HeartbeatResponse>, Status> {
            Ok(Response::new(mesh_proto::worker::HeartbeatResponse {
                ok: true,
                server_time_ms: 0,
            }))
        }

        async fn report_capabilities(
            &self,
            request: Request<mesh_proto::worker::CapabilitiesRequest>,
        ) -> Result<Response<mesh_proto::worker::CapabilitiesResponse>, Status> {
            let req = request.into_inner();
            assert!(!req.capabilities_json.is_empty());
            Ok(Response::new(mesh_proto::worker::CapabilitiesResponse {
                ok: true,
            }))
        }

        async fn assign_task(
            &self,
            _request: Request<mesh_proto::worker::AssignTaskRequest>,
        ) -> Result<Response<mesh_proto::worker::AssignTaskResponse>, Status> {
            Ok(Response::new(mesh_proto::worker::AssignTaskResponse {
                accepted: true,
                reason: String::new(),
            }))
        }
    }

    #[tokio::test]
    async fn report_once_to_coordinator() {
        let addr: std::net::SocketAddr = "127.0.0.1:15432".parse().unwrap();
        let svc = TestSvc::default();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(WorkerServiceServer::new(svc))
                .serve(addr)
                .await
                .unwrap();
        });
        tokio::time::sleep(Duration::from_millis(200)).await;

        let mut reporter = TelemetryReporter::connect("http://127.0.0.1:15432", "node-1")
            .await
            .unwrap();
        let ok = reporter.report_once().await.unwrap();
        assert!(ok);
    }
}
