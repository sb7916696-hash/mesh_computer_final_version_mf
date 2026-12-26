//! Mesh-Compute resident device agent.
//!
//! One process per machine. It owns the loopback control API (`mesh run`, the
//! desktop shell), the telemetry sampler, the coordinator registration and — when
//! the donation policy allows it — the worker duty. Everything it reports is a
//! measurement or an explicitly declared value; nothing is simulated.

use anyhow::{Context, Result};
use clap::Parser;
use mesh_agent::config::{self, AgentConfig};
use mesh_agent::{control, coordinator, identity, notifications, worker};
use mesh_telemetry::TelemetryCollector;
use mesh_types::NodeCapabilities;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// Fast telemetry cadence: CPU and memory are the numbers the scheduler needs.
const SAMPLE_INTERVAL: Duration = Duration::from_secs(5);
/// Slow cadence: hardware inventory that does not move between samples.
const SLOW_REFRESH_INTERVAL: Duration = Duration::from_secs(30);
/// Granularity of the sampler's sleep, so shutdown does not wait a full cadence.
const SLEEP_SLICE: Duration = Duration::from_millis(250);
/// How long shutdown waits for a task to wind down before giving up on it.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(10);

/// How many times a crashing auto-offload watcher is restarted before it is
/// left stopped. A few restarts ride out a transient fault; more than that is
/// a real bug, and endless retries would hide it.
const MAX_WATCHER_RESTARTS: u32 = 5;

#[derive(Parser, Debug)]
#[command(name = "mesh-agent", version, about = "Mesh-Compute resident device agent")]
struct Args {
    /// Room coordinator, e.g. http://192.168.1.10:8080. Omit for standalone mode.
    #[arg(long)]
    coordinator: Option<String>,

    /// Directory for identity, journals and staged files.
    #[arg(long)]
    data_dir: Option<PathBuf>,

    /// Display name shown to other devices.
    #[arg(long)]
    name: Option<String>,

    /// Loopback control port used by `mesh run`.
    #[arg(long)]
    control_port: Option<u16>,

    /// Do not accept workloads from other devices.
    #[arg(long)]
    no_donation: bool,

    /// Allow accepting remote workloads while running on battery.
    #[arg(long)]
    allow_on_battery: bool,

    /// Do not pull remote work even when donation is allowed.
    #[arg(long)]
    no_worker_loop: bool,

    /// Print the effective configuration as JSON and exit.
    #[arg(long)]
    print_config: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "mesh_agent=info,mesh_guest=info".into()),
        )
        .init();

    let args = Args::parse();

    // Precedence: file, then environment, then flags.
    let data_dir = args
        .data_dir
        .clone()
        .unwrap_or_else(config::default_data_dir);
    let mut config = AgentConfig::load(data_dir)?;
    config.apply_env();
    if let Some(coordinator) = &args.coordinator {
        config.set_coordinator(coordinator.clone());
    }
    if let Some(name) = args.name {
        config.display_name = name;
    }
    if let Some(port) = args.control_port {
        config.control_port = port;
    }
    if args.no_donation {
        config.accept_remote_work = false;
    }
    if args.allow_on_battery {
        config.donation.allow_on_battery = true;
        config.policy.allow_on_battery = true;
    }
    if args.no_worker_loop {
        config.run_worker_loop = false;
    }
    if config.control_port == 0 {
        config.control_port = config::DEFAULT_CONTROL_PORT;
    }

    if args.print_config {
        println!("{}", config.to_json()?);
        return Ok(());
    }

    let identity = identity::Identity::load_or_create(&config.data_dir)?;
    tracing::info!(
        node = %identity.node_id,
        name = %config.display_name,
        data = %config.data_dir.display(),
        coordinator = ?config.coordinator_url,
        port = config.control_port,
        "mesh-agent starting"
    );

    // The first sample is taken before anything advertises capabilities, so a
    // registration can never claim resources the agent has not measured. The
    // collector is built here and then moved into the sampler thread, so the
    // slow probes (battery, thermal, GPU) run once, not once per module.
    let (collector, first_sample) = tokio::task::spawn_blocking(|| {
        let mut collector = TelemetryCollector::new();
        collector.refresh_slow();
        let caps = collector.sample();
        (collector, caps)
    })
    .await
    .context("telemetry sampler panicked during the first sample")?;
    tracing::info!(
        cores = first_sample.cpu.logical_cores,
        memory_mib = first_sample.memory.total_bytes / (1024 * 1024),
        "initial telemetry sample taken"
    );

    // The outbox is the durable half of "one offload, one notification". It is
    // opened before the control API so a notification can never be announced
    // without a row that survives a restart.
    let outbox = Arc::new(
        mesh_agent::notifications::open_outbox(&config.outbox_path()).with_context(|| {
            format!(
                "opening the notification outbox at {}",
                config.outbox_path().display()
            )
        })?,
    );

    let config = Arc::new(config);
    let identity = Arc::new(identity);
    let runtime = Arc::new(control::Runtime::with_outbox(
        first_sample.clone(),
        outbox.clone(),
    ));
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    // Bind before spawning: a port clash must fail the start-up, not a task that
    // nobody is watching.
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], config.control_port));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("binding the loopback control port {addr}"))?;
    tracing::info!(
        addr = %listener.local_addr()?,
        "control API listening (loopback only)"
    );
    let state = control::ControlState::new(config.clone(), identity.clone(), runtime.clone());
    // Launch decisions and the llama.cpp split belong to the running agent only.
    tokio::spawn(mesh_agent::launch::serve_pipe(state.clone()));
    tokio::spawn(mesh_agent::launch::keep_llama_split(state.clone()));
    let control_task = tokio::spawn(control::serve_listener(
        listener,
        state.clone(),
        shutdown_rx.clone(),
    ));

    // Supervised, not fire-and-forget: an always-on watcher that dies must not
    // take "automatic" quietly with it, leaving a node that reports healthy and
    // never offloads anything again.
    let auto_offload_task = {
        let watch_config = config.clone();
        let watch_state = state.clone();
        let watch_shutdown = shutdown_rx.clone();
        tokio::spawn(async move {
            if !watch_config.auto_offload.enabled {
                tracing::info!("auto_offload disabled in configuration; watcher not started");
                return;
            }
            let mut restarts: u32 = 0;
            loop {
                let outcome = mesh_agent::auto_offload::spawn(
                    watch_config.clone(),
                    watch_state.clone(),
                    watch_shutdown.clone(),
                )
                .await;
                if *watch_shutdown.borrow() {
                    break;
                }
                restarts = restarts.saturating_add(1);
                match outcome {
                    Ok(()) => tracing::error!(
                        restarts,
                        "auto-offload watcher stopped without being asked; restarting it"
                    ),
                    Err(error) => tracing::error!(
                        restarts,
                        %error,
                        "auto-offload watcher panicked; restarting it"
                    ),
                }
                if restarts >= MAX_WATCHER_RESTARTS {
                    tracing::error!(
                        restarts,
                        "auto-offload watcher keeps failing; leaving it stopped so the \
                         failure is visible instead of silently retrying for ever"
                    );
                    break;
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        })
    };

    let telemetry = Telemetry::start(collector, first_sample, runtime.clone());

    // Events left pending by a previous run are retried at start-up, not after
    // the first interval.
    let notification_task = tokio::spawn(notifications::run_retry_loop(
        outbox.clone(),
        shutdown_rx.clone(),
    ));

    let coordinator_task = match config.coordinator_url.clone() {
        Some(url) => {
            let capabilities = runtime.capabilities_handle();
            let registered = runtime.registered_handle();
            registered.store(false, Ordering::Relaxed);
            let handle = coordinator::Coordinator::new(url, identity.node_id.clone());
            tracing::info!(
                coordinator = %handle.base(),
                "coordinator supervisor starting (register + 5s heartbeat)"
            );
            let display_name = config.display_name.clone();
            let shutdown = shutdown_rx.clone();
            Some(tokio::spawn(async move {
                coordinator::supervise(
                    handle,
                    display_name,
                    capabilities,
                    registered,
                    shutdown,
                )
                .await;
            }))
        }
        None => {
            tracing::info!("no coordinator configured; standalone mode, offload disabled");
            None
        }
    };

    let worker_task = if config.run_worker_loop {
        tracing::info!("worker duty requested; starting it if donation allows");
        let worker_config = config.clone();
        let worker_identity = identity.clone();
        let capabilities = runtime.capabilities_handle();
        let shutdown = shutdown_rx.clone();
        Some(tokio::spawn(async move {
            match worker::start(worker_config, worker_identity, capabilities, shutdown).await {
                Ok(()) => tracing::info!("worker duty finished"),
                Err(e) => tracing::error!("worker duty failed: {e:#}"),
            }
        }))
    } else {
        tracing::info!("worker duty disabled by --no-worker-loop");
        None
    };

    tokio::signal::ctrl_c().await?;
    tracing::info!("shutdown signal received");
    let _ = shutdown_tx.send(true);
    tracing::info!("control API stopping");
    let _ = tokio::time::timeout(SHUTDOWN_GRACE, control_task).await;
    tracing::info!("background loops stopping");
    telemetry.stop().await;
    let _ = tokio::time::timeout(SHUTDOWN_GRACE, auto_offload_task).await;
    let _ = tokio::time::timeout(SHUTDOWN_GRACE, notification_task).await;
    if let Some(task) = coordinator_task {
        let _ = tokio::time::timeout(SHUTDOWN_GRACE, task).await;
    }
    if let Some(task) = worker_task {
        let _ = tokio::time::timeout(Duration::from_secs(1), task).await;
    }
    tracing::info!("mesh-agent stopped");
    Ok(())
}

/// The persistent telemetry sampler.
///
/// One [`TelemetryCollector`] lives for the whole process on a dedicated
/// `std::thread`, because the probes behind it are blocking calls into WMI and
/// `sysinfo`. It publishes samples over a `watch` channel and the async pump
/// copies each one into the shared capability cell that the control API and the
/// heartbeat read. A fresh collector per tick would report battery, thermal and
/// GPU as unknown on every heartbeat, because those are only read by
/// `refresh_slow`.
struct Telemetry {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    pump: tokio::task::JoinHandle<()>,
}

impl Telemetry {
    fn start(
        mut collector: TelemetryCollector,
        initial: NodeCapabilities,
        runtime: Arc<control::Runtime>,
    ) -> Self {
        let (samples, mut published) = watch::channel(initial);
        let stop = Arc::new(AtomicBool::new(false));

        let thread_stop = stop.clone();
        let thread = std::thread::Builder::new()
            .name("mesh-telemetry".to_string())
            .spawn(move || {
                let mut next_slow = Instant::now() + SLOW_REFRESH_INTERVAL;
                loop {
                    // Sleep in slices so shutdown does not wait a whole cadence.
                    let deadline = Instant::now() + SAMPLE_INTERVAL;
                    while Instant::now() < deadline {
                        if thread_stop.load(Ordering::Relaxed) {
                            tracing::info!("telemetry sampler stopped");
                            return;
                        }
                        std::thread::sleep(SLEEP_SLICE);
                    }

                    if Instant::now() >= next_slow {
                        collector.refresh_slow();
                        next_slow = Instant::now() + SLOW_REFRESH_INTERVAL;
                    }
                    let caps = collector.sample();
                    if samples.send(caps).is_err() {
                        // The pump is gone: nobody is reading telemetry.
                        return;
                    }
                }
            })
            .expect("spawning the telemetry sampler thread");

        let pump = tokio::spawn(async move {
            while published.changed().await.is_ok() {
                let caps = published.borrow_and_update().clone();
                runtime.set_capabilities(caps).await;
            }
        });

        Self {
            stop,
            thread: Some(thread),
            pump,
        }
    }

    /// Signal the thread and wait for it, without letting a wedged probe hold
    /// shutdown. The join runs on a blocking thread so the runtime is not parked.
    async fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.pump.abort();
        let Some(thread) = self.thread.take() else {
            return;
        };
        let joined = tokio::task::spawn_blocking(move || {
            let _ = thread.join();
        });
        if tokio::time::timeout(SHUTDOWN_GRACE, joined).await.is_err() {
            // The probe is wedged. The process is about to exit, so the thread
            // dies with it; saying so is better than pretending it stopped.
            tracing::warn!("telemetry sampler did not stop within the shutdown grace period");
        }
    }
}
