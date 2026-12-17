use anyhow::Result;
use clap::Parser;
use mesh_config::MeshConfig;
use mesh_daemon::worker::{start_agent, AgentConfig};
use mesh_daemon::{ControlOptions, ControlPlane};
use std::path::PathBuf;
use tokio::sync::watch;
use tracing::info;

#[derive(Parser, Debug)]
#[command(name = "mesh-daemon", about = "Mesh-Compute coordinator / worker daemon")]
struct Args {
    /// Path to a TOML config file
    #[arg(short, long)]
    config: Option<PathBuf>,

    /// Run as coordinator (default when no flags are given)
    #[arg(long)]
    coordinator: bool,

    /// Run as a remote worker that joins an existing coordinator
    #[arg(long)]
    worker: bool,

    /// Database path override
    #[arg(long)]
    db: Option<PathBuf>,

    /// Coordinator address for --worker, e.g. 192.168.1.10:8080
    #[arg(long)]
    coordinator_addr: Option<String>,

    /// Enable TLS on the gRPC control plane
    #[arg(long)]
    tls: bool,

    /// REST port (coordinator)
    #[arg(long)]
    port: Option<u16>,

    /// gRPC port (coordinator)
    #[arg(long)]
    grpc_port: Option<u16>,

    /// Display name for this node
    #[arg(long)]
    display_name: Option<String>,

    /// Room / network name for a new coordinator
    #[arg(long)]
    room: Option<String>,

    /// Disable UDP discovery announcements
    #[arg(long)]
    no_discovery: bool,

    /// Do not run a local worker on the coordinator host
    #[arg(long)]
    no_local_worker: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "mesh_daemon=info,mesh_daemon_lib=info".into()),
        )
        .init();

    let args = Args::parse();

    let mut config = if let Some(p) = &args.config {
        let raw = std::fs::read_to_string(p)?;
        MeshConfig::from_toml_str(&raw)?
    } else {
        MeshConfig::default()
    };
    config.validate()?;
    if let Some(name) = &args.display_name {
        config.node.display_name = name.clone();
    }
    if args.coordinator {
        config.node.role = "COORDINATOR".into();
    }

    let db_path = args.db.clone().unwrap_or_else(|| {
        let configured = config.database.path.trim();
        if configured.is_empty() {
            let base = std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("LOCALAPPDATA"))
                .or_else(|| std::env::var_os("HOME"))
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir);
            base.join(".mesh").join("coordinator").join("mesh.db")
        } else {
            PathBuf::from(configured)
        }
    });
    if let Some(parent) = db_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        let _ = std::fs::create_dir_all(parent);
    }

    // Remote worker mode: no local servers, only an agent against a coordinator.
    if args.worker && !args.coordinator {
        let addr = args.coordinator_addr.clone().ok_or_else(|| {
            anyhow::anyhow!("--worker requires --coordinator-addr http://host:port")
        })?;
        let url = if addr.starts_with("http") {
            addr
        } else {
            format!("http://{addr}")
        };
        let (tx, rx) = watch::channel(false);
        let mut agent = AgentConfig::new(url.clone(), config.node.display_name.clone());
        agent.node_id = Some(
            config
                .node
                .display_name
                .clone()
                .replace(' ', "-")
                .to_lowercase(),
        );
        // Export the RPC device before registering: the capability report is
        // what tells the room this machine can hold part of a model.
        let _ = mesh_daemon::rpc_device::start();
        let handle = start_agent(agent, rx).await?;
        info!("worker registered as {} against {}", handle.node_id, url);
        let mut left = handle.left.clone();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            // The host deleted the room. Leaving is not a crash: say so, then
            // stop, so a person is not left with a worker that is not in any
            // room but still running.
            _ = left.changed() => {
                info!("the host closed this room; worker disconnected");
            }
        }
        let _ = tx.send(true);
        info!("worker stopped");
        return Ok(());
    }

    let opts = ControlOptions {
        http_port: args.port.unwrap_or(config.harness.port),
        grpc_port: args.grpc_port.unwrap_or(config.network.control_tcp_port),
        discovery_port: config.network.discovery_udp_port,
        enable_discovery: !args.no_discovery,
        tls: args.tls,
        run_local_worker: !args.no_local_worker,
        bind_public: true,
    };

    // The coordinator is also a worker on this machine, so its layers belong
    // in a split as much as any joined device's.
    let _ = mesh_daemon::rpc_device::start();

    let mut plane = ControlPlane::start(config.clone(), db_path.clone(), opts).await?;

    let cluster = plane.state.cluster_view();
    let code = plane.state.create_pairing_code();
    info!("──────────────────────────────────────────────");
    info!("Mesh-Compute coordinator online");
    info!("network      : {}", cluster.room_name);
    info!("cluster id   : {}", cluster.cluster_id);
    info!("REST         : {}", plane.http_url());
    info!("gRPC         : 0.0.0.0:{}", plane.grpc_port);
    info!("pairing code : {}", code.code);
    info!("database     : {}", db_path.display());
    info!("──────────────────────────────────────────────");

    tokio::signal::ctrl_c().await?;
    info!("shutting down");
    plane.shutdown().await;
    Ok(())
}
