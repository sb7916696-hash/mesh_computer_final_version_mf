//! Control-plane lifecycle: embedded coordinator servers, discovery, reaper.
//!
//! [`ControlPlane::start`] is used both by the `mesh-daemon` binary and by the
//! Tauri desktop application, which embeds the coordinator in-process.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::api;
use crate::grpc::{ClusterServiceImpl, WorkerServiceImpl};
use crate::state::AppState;
use crate::worker::{start_agent, AgentConfig};

#[derive(Debug, Clone)]
pub struct ControlOptions {
    pub http_port: u16,
    pub grpc_port: u16,
    pub discovery_port: u16,
    pub enable_discovery: bool,
    pub tls: bool,
    /// Run the local agent so a single host can execute its own tasks.
    pub run_local_worker: bool,
    /// Bind the REST API on all interfaces (used by the daemon binary) instead
    /// of loopback only (used by the desktop application).
    pub bind_public: bool,
}

impl Default for ControlOptions {
    fn default() -> Self {
        Self {
            http_port: 8080,
            grpc_port: 50051,
            discovery_port: 50000,
            enable_discovery: true,
            tls: false,
            run_local_worker: true,
            bind_public: false,
        }
    }
}

pub struct ControlPlane {
    pub state: Arc<AppState>,
    pub http_port: u16,
    pub grpc_port: u16,
    shutdown: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
}

impl ControlPlane {
    pub async fn start(
        config: mesh_config::MeshConfig,
        db_path: PathBuf,
        opts: ControlOptions,
    ) -> Result<Self> {
        let state = AppState::open(&config, &db_path)?;
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        // --- REST ---------------------------------------------------------
        let bind_ip = if opts.bind_public {
            [0, 0, 0, 0]
        } else {
            [127, 0, 0, 1]
        };
        let (listener, http_port) = bind_with_fallback(bind_ip, opts.http_port, 20).await?;
        // The LLM gateway calls back into this same task API, so it needs the
        // port that was actually bound — which can differ from the requested one.
        state
            .http_port
            .store(http_port, std::sync::atomic::Ordering::Relaxed);
        tracing::info!("REST API listening on http://{}:{}", std::net::Ipv4Addr::from(bind_ip), http_port);

        let router = api::router(state.clone());
        let mut rx_rest = shutdown_rx.clone();
        let rest_task = tokio::spawn(async move {
            let server = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                let _ = rx_rest.changed().await;
            });
            if let Err(e) = server.await {
                tracing::error!("REST server error: {e}");
            }
        });

        // --- gRPC ---------------------------------------------------------
        let (grpc_port, grpc_task) = start_grpc(state.clone(), opts.grpc_port, opts.tls).await?;

        // --- discovery ----------------------------------------------------
        if opts.enable_discovery {
            let disc_state = state.clone();
            let port = opts.discovery_port;
            let mut disc_rx = shutdown_rx.clone();
            let refresh_shutdown = shutdown_rx.clone();
            tokio::spawn(async move {
                let bound_sock = {
                    let s = socket2::Socket::new(
                        socket2::Domain::IPV4,
                        socket2::Type::DGRAM,
                        Some(socket2::Protocol::UDP),
                    )
                    .ok();
                    s.and_then(|sock| {
                        let _ = sock.set_reuse_address(true);
                        let _ = sock.set_broadcast(true);
                        let _ = sock.set_nonblocking(true);
                        let addr: SocketAddr = format!("0.0.0.0:{port}").parse().unwrap();
                        if sock.bind(&addr.into()).is_ok() {
                            Some(std::net::UdpSocket::from(sock))
                        } else {
                            None
                        }
                    })
                };
                if bound_sock.is_none() {
                    tracing::warn!("discovery UDP :{port} bind failed; continuing broadcast-only");
                }

                let nonce = uuid::Uuid::new_v4().to_string();
                let direct_sock = std::net::UdpSocket::bind("0.0.0.0:0").ok();
                if let Some(ref s) = direct_sock {
                    let _ = s.set_broadcast(true);
                }
                let mut last_broadcast = std::time::Instant::now() - Duration::from_secs(10);
                // Resolve the LAN facts from a separate blocking task. A first
                // `MESH_DISCOVER` must not wait on an OS query — that latency is
                // what made a room announce itself but never be discovered. Until
                // the snapshot lands, replies use loopback and the UDP source
                // address, which is enough for a local scan to find the room.
                let lan = Arc::new(std::sync::RwLock::new(LanInterfaces::ips_only()));
                {
                    let lan = Arc::clone(&lan);
                    let mut refresh_rx = refresh_shutdown.clone();
                    tokio::spawn(async move {
                        let mut interval = tokio::time::interval(Duration::from_secs(30));
                        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                        loop {
                            tokio::select! {
                                _ = interval.tick() => {
                                    let next = tokio::task::spawn_blocking(move || LanInterfaces::collect(port))
                                        .await
                                        .unwrap_or_default();
                                    if let Ok(mut guard) = lan.write() {
                                        if !next.announce_ips().is_empty() || !next.broadcast_addrs().is_empty() {
                                            *guard = next;
                                        }
                                    }
                                }
                                changed = refresh_rx.changed() => {
                                    if changed.is_err() || *refresh_rx.borrow() {
                                        break;
                                    }
                                }
                            }
                        }
                    });
                }
                let mut rx_buf = [0u8; 512];
                loop {
                    if *disc_rx.borrow() {
                        break;
                    }
                    let mut reply_targets: Vec<SocketAddr> = Vec::new();
                    if let Some(ref qs) = bound_sock {
                        while let Ok((n, src)) = qs.recv_from(&mut rx_buf) {
                            let msg = std::str::from_utf8(&rx_buf[..n]).unwrap_or("").trim();
                            if msg.starts_with("MESH_DISCOVER") && !reply_targets.contains(&src) {
                                reply_targets.push(src);
                            }
                        }
                    }

                    let should_broadcast = last_broadcast.elapsed() >= Duration::from_millis(1500);
                    if should_broadcast || !reply_targets.is_empty() {
                        if should_broadcast {
                            last_broadcast = std::time::Instant::now();
                        }
                        let cluster = disc_state.cluster_view();
                        let (announce_ips, bcasts) = match lan.read() {
                            Ok(snapshot) => (
                                snapshot.announce_ips().to_vec(),
                                snapshot.broadcast_addrs().to_vec(),
                            ),
                            Err(_) => (vec!["127.0.0.1".to_string()], Vec::new()),
                        };
                        let sender = bound_sock.as_ref().or(direct_sock.as_ref());
                        for ip in &announce_ips {
                            let announcement = mesh_discovery::DiscoveryAnnouncement {
                                cluster_id: cluster.cluster_id.clone(),
                                coordinator_node_id: cluster.coordinator_node_id.clone(),
                                room_name: cluster.room_name.clone(),
                                protocol_version: 1,
                                control_endpoint: format!("http://{}:{}", ip, http_port),
                                public_key_fingerprint: String::new(),
                                discovery_nonce: nonce.clone(),
                            };
                            if let (Some(sock), Ok(payload)) = (sender, serde_json::to_vec(&announcement)) {
                                for target in &reply_targets {
                                    let _ = sock.send_to(&payload, target);
                                }
                                if should_broadcast {
                                    let global_bcast: SocketAddr = format!("255.255.255.255:{port}").parse().unwrap();
                                    let _ = sock.send_to(&payload, global_bcast);
                                    for bcast in &bcasts {
                                        let _ = sock.send_to(&payload, bcast);
                                    }
                                }
                            }
                        }
                    }

                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_millis(100)) => {},
                        changed = disc_rx.changed() => {
                            if changed.is_err() || *disc_rx.borrow() {
                                break;
                            }
                        },
                    }
                }
            });
        }

        // --- maintenance loop ---------------------------------------------
        let tick_state = state.clone();
        let mut tick_rx = shutdown_rx.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            loop {
                tokio::select! {
                    changed = tick_rx.changed() => {
                        // Stop when the plane is shut down *or* dropped. Without
                        // the `is_err` branch a dropped sender makes `changed()`
                        // resolve immediately forever, which burns a core.
                        if changed.is_err() || *tick_rx.borrow() {
                            break;
                        }
                    }
                    _ = interval.tick() => {
                        tick_state.requeue_stalled_assignments();
                        tick_state.schedule_pending();
                        tick_state.reap_nodes(25_000, 75_000);
                        tick_state.fail_abandoned(None);
                    }
                }
            }
        });

        // --- events feed and automatic job intake -------------------------
        crate::events::spawn_tracker(state.clone(), shutdown_rx.clone());
        crate::jobs::spawn(state.clone(), shutdown_rx.clone());

        // --- the mesh's own LLM endpoint ----------------------------------
        //
        // Started unconditionally, with the mesh, before anyone asks for it.
        // This is what makes LLM offload automatic: a harness or chat client
        // already pointed at the well-known local port reaches the cluster
        // without being reconfigured, and without any trigger in this app.
        // If a real local server owns that port, the gateway steps aside and
        // only the stable second port comes up.
        {
            let cluster = std::sync::Arc::new(crate::llm_cluster::StateCluster::new(
                state.clone(),
            ));
            let ports = crate::llm_gateway::spawn(cluster, shutdown_rx.clone());
            tracing::info!(
                ports = ?ports,
                "mesh LLM endpoint started (Ollama + OpenAI compatible)"
            );
        }

        let tasks = vec![rest_task, grpc_task];

        // --- in-process worker --------------------------------------------
        if opts.run_local_worker {
            let mut agent = AgentConfig::new(
                format!("http://127.0.0.1:{http_port}"),
                config.node.display_name.clone(),
            );
            agent.node_id = Some(state.local_node_id.clone());
            agent.role = "HYBRID".into();
            match start_agent(agent, shutdown_rx.clone()).await {
                Ok(h) => tracing::info!("local agent online: {}", h.node_id),
                Err(e) => tracing::warn!("local agent failed to start: {e}"),
            }
        }

        Ok(Self {
            state,
            http_port,
            grpc_port,
            shutdown: shutdown_tx,
            tasks,
        })
    }

    pub fn http_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.http_port)
    }

    pub async fn shutdown(&mut self) {
        let _ = self.shutdown.send(true);
        for t in self.tasks.drain(..) {
            t.abort();
        }
    }
}

impl Drop for ControlPlane {
    fn drop(&mut self) {
        // A dropped plane (for example when a startup step after `start()`
        // fails) must not leave servers running or maintenance loops spinning.
        let _ = self.shutdown.send(true);
        for t in self.tasks.drain(..) {
            t.abort();
        }
    }
}

async fn bind_with_fallback(
    ip: [u8; 4],
    start: u16,
    attempts: u16,
) -> Result<(tokio::net::TcpListener, u16)> {
    let mut last_err = None;
    for offset in 0..attempts {
        let port = start.saturating_add(offset);
        let addr = SocketAddr::from((ip, port));
        match tokio::net::TcpListener::bind(addr).await {
            Ok(l) => return Ok((l, port)),
            Err(e) => last_err = Some(e),
        }
    }
    Err(anyhow::anyhow!(
        "could not bind a port in {}..{}: {}",
        start,
        start.saturating_add(attempts),
        last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "unknown".into())
    ))
}

async fn start_grpc(
    state: Arc<AppState>,
    start_port: u16,
    tls: bool,
) -> Result<(u16, JoinHandle<()>)> {
    let mut last_err = None;
    for offset in 0..20u16 {
        let port = start_port.saturating_add(offset);
        let addr = SocketAddr::from(([0, 0, 0, 0], port));
        let builder = tonic::transport::Server::builder();
        let mut builder = match tls {
            true => {
                let (cert, key) = generate_self_signed_cert()?;
                let identity = tonic::transport::Identity::from_pem(cert, key);
                builder.tls_config(tonic::transport::ServerTlsConfig::new().identity(identity))?
            }
            false => builder,
        };

        let router = builder
            .add_service(
                mesh_proto::cluster::cluster_service_server::ClusterServiceServer::new(
                    ClusterServiceImpl {
                        state: state.clone(),
                    },
                ),
            )
            .add_service(
                mesh_proto::worker::worker_service_server::WorkerServiceServer::new(
                    WorkerServiceImpl {
                        state: state.clone(),
                    },
                ),
            );

        match tokio::net::TcpListener::bind(addr).await {
            Ok(listener) => {
                let listener = tokio_stream::wrappers::TcpListenerStream::new(listener);
                let task = tokio::spawn(async move {
                    if let Err(e) = router.serve_with_incoming(listener).await {
                        tracing::error!("gRPC server error: {e}");
                    }
                });
                tracing::info!("gRPC control plane listening on 0.0.0.0:{}", port);
                return Ok((port, task));
            }
            Err(e) => last_err = Some(e),
        }
    }
    Err(anyhow::anyhow!(
        "could not bind gRPC port near {}: {}",
        start_port,
        last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "unknown".into())
    ))
}

/// Addresses that are known to be virtual, tunnelled, or otherwise not the
/// LAN a peer can reach. Announcing one of these made a room discoverable but
/// unjoinable, because discovery worked and the TCP connection did not.
const VIRTUAL_ADAPTER_HINTS: &[&str] = &[
    "tap-windows",
    "tap adapter",
    "v9 tap",
    "hyper-v",
    "vethernet",
    "vmware",
    "virtualbox",
    "wsl",
    "docker",
    "npcap",
    "loopback",
    "bluetooth",
    "teredo",
    "vpn",
    "wireguard",
    "openvpn",
    "zerotier",
    "tailscale",
];

/// The local address the OS would use to reach `target`, leaving `0.0.0.0`
/// out of the answer. A connected UDP socket sends nothing, so this is a
/// routing-table lookup rather than a network call.
fn route_lookup_ip(target: &str) -> Option<String> {
    use std::net::UdpSocket;
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect(target).ok()?;
    let ip = socket.local_addr().ok()?.ip().to_string();
    if ip == "0.0.0.0" || ip == "127.0.0.1" || ip.starts_with("169.254.") {
        None
    } else {
        Some(ip)
    }
}

/// Every IPv4 address on an interface the OS reports as Up and connected,
/// with virtual adapters removed.
///
/// This is the authoritative list, but it shells out to PowerShell, so it is
/// for the background refresh path only - never for a reply to a discovery
/// packet. Returns an empty vector when the query fails so callers can fall
/// back to [`local_lan_ips`].
pub fn connected_lan_ips() -> Vec<String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        // Join the address to its adapter so an address left over on a
        // disconnected TAP/VPN adapter cannot masquerade as the LAN address.
        let script = "Get-NetIPAddress -AddressFamily IPv4 | Where-Object { $_.IPAddress -notlike '127.*' -and $_.IPAddress -notlike '169.254.*' } | ForEach-Object { $ip = $_; $a = Get-NetAdapter -InterfaceIndex $ip.InterfaceIndex -ErrorAction SilentlyContinue; if ($a -and $a.Status -eq 'Up') { \"$($ip.IPAddress)|$($a.InterfaceDescription)\" } }";
        if let Ok(output) = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            if output.status.success() {
                let mut out: Vec<String> = Vec::new();
                for line in String::from_utf8_lossy(&output.stdout).lines() {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let (ip, description) = match trimmed.split_once('|') {
                        Some((ip, description)) => (ip.trim(), description.to_ascii_lowercase()),
                        None => (trimmed, String::new()),
                    };
                    if ip.parse::<std::net::Ipv4Addr>().is_err() {
                        continue;
                    }
                    if VIRTUAL_ADAPTER_HINTS
                        .iter()
                        .any(|hint| description.contains(hint))
                    {
                        continue;
                    }
                    if !out.contains(&ip.to_string()) {
                        out.push(ip.to_string());
                    }
                }
                return out;
            }
        }
        Vec::new()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Collect non-loopback LAN IPv4 addresses on this machine, best first.
///
/// The first entry is always the address the default route uses, because that
/// is the one a peer on the same LAN can actually reach. On-link probes are
/// only used when there is no default route at all: they happily select an
/// address that sits on a disconnected adapter, and announcing that address
/// is what produced "the scan finds one host but the code cannot reach it".
pub fn local_lan_ips() -> Vec<String> {
    let mut ips = Vec::new();
    for target in ["8.8.8.8:80", "1.1.1.1:80"] {
        if let Some(ip) = route_lookup_ip(target) {
            if !ips.contains(&ip) {
                ips.push(ip);
            }
        }
    }
    // No default route (a room on an isolated hotspot): fall back to the
    // on-link routes, which are the only hint the OS will give us.
    if ips.is_empty() {
        for target in ["192.168.1.1:80", "192.168.43.1:80", "10.0.0.1:80", "172.16.0.1:80"] {
            if let Some(ip) = route_lookup_ip(target) {
                if !ips.contains(&ip) {
                    ips.push(ip);
                }
            }
        }
    }
    if ips.is_empty() {
        ips.push("127.0.0.1".to_string());
    }
    ips
}

/// `"a.b.c.d/plen"` for every non-loopback IPv4 interface, via the OS.
///
/// This shells out to PowerShell, which takes seconds on Windows. Callers on a
/// latency-sensitive path must use [`LanInterfaces`] rather than calling it per
/// packet.
pub fn local_lan_cidrs() -> Vec<String> {
    let mut out = Vec::new();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        if let Ok(output) = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "Get-NetIPAddress -AddressFamily IPv4 | Where-Object { $_.IPAddress -notlike '127.*' -and $_.IPAddress -notlike '169.254.*' } | ForEach-Object { \"$($_.IPAddress)/$($_.PrefixLength)\" }",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            if output.status.success() {
                for line in String::from_utf8_lossy(&output.stdout).lines() {
                    let trimmed = line.trim();
                    if trimmed.contains('/') && !trimmed.is_empty() {
                        out.push(trimmed.to_string());
                    }
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(output) = std::process::Command::new("ip").args(["-o", "-4", "addr", "show"]).output() {
            if output.status.success() {
                for line in String::from_utf8_lossy(&output.stdout).lines() {
                    let mut parts = line.split_whitespace();
                    if parts.next().is_some() && parts.next() == Some("inet") {
                        if let Some(cidr) = parts.next() {
                            if !cidr.starts_with("127.") && !cidr.starts_with("169.254.") {
                                out.push(cidr.to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

/// LAN facts cached for discovery replies.
///
/// Discovery used to call [`local_broadcast_addrs`] while answering each
/// `MESH_DISCOVER` packet, and that function shells out to PowerShell twice
/// (via [`local_lan_cidrs`] and [`local_lan_ips`]). On Windows that is roughly
/// two seconds per packet, which is longer than a scanner listens — so a room
/// was announced but never found. The values only change when the network does,
/// so they are refreshed in the background and read from memory on the reply
/// path.
#[derive(Debug, Clone, Default)]
pub struct LanInterfaces {
    announce_ips: Vec<String>,
    broadcast_addrs: Vec<SocketAddr>,
}

impl LanInterfaces {
    /// Announce IPs only. Cheap: the route lookup binds a UDP socket and asks
    /// the OS which local address it would use, with no child process.
    pub fn ips_only() -> Self {
        let ips = local_lan_ips();
        let non_loopback: Vec<String> = ips
            .iter()
            .filter(|ip| ip.as_str() != "127.0.0.1" && !ip.starts_with("169.254."))
            .cloned()
            .collect();
        Self {
            announce_ips: if non_loopback.is_empty() {
                vec!["127.0.0.1".to_string()]
            } else {
                non_loopback
            },
            broadcast_addrs: Vec::new(),
        }
    }

    /// Build the full snapshot, including the directed broadcast addresses.
    /// This shells out to the OS, so call it off the reply path.
    pub fn collect(port: u16) -> Self {
        let mut snapshot = Self::ips_only();
        // Prefer the interfaces the OS says are Up and connected. This is the
        // one place allowed to shell out, and it runs every 30 s in the
        // background, so discovery replies stay instant.
        let connected = connected_lan_ips();
        if !connected.is_empty() {
            let mut ips: Vec<String> = Vec::new();
            for ip in &connected {
                if !ips.contains(ip) {
                    ips.push(ip.clone());
                }
            }
            for ip in &snapshot.announce_ips {
                if ip != "127.0.0.1" && !ips.contains(ip) {
                    ips.push(ip.clone());
                }
            }
            snapshot.announce_ips = ips;
        }
        snapshot.broadcast_addrs = local_broadcast_addrs(port);
        snapshot
    }

    pub fn announce_ips(&self) -> &[String] {
        &self.announce_ips
    }

    pub fn broadcast_addrs(&self) -> &[SocketAddr] {
        &self.broadcast_addrs
    }
}

pub fn local_lan_ip() -> String {
    local_lan_ips()
        .into_iter()
        .find(|ip| ip != "127.0.0.1")
        .unwrap_or_else(|| "127.0.0.1".to_string())
}

/// Compute the directed subnet broadcast address for an IPv4 CIDR string
/// (e.g. `"192.168.7.80/20"` -> `192.168.15.255:<port>`).
pub fn directed_broadcast_addr(cidr: &str, port: u16) -> Option<SocketAddr> {
    let (ip_s, plen_s) = cidr.trim().split_once('/')?;
    let v4 = ip_s.trim().parse::<std::net::Ipv4Addr>().ok()?;
    let plen = plen_s.trim().parse::<u32>().ok()?;
    if plen > 32 {
        return None;
    }
    let mask = if plen == 0 { 0u32 } else { !0u32 << (32 - plen) };
    let ip_u32 = u32::from(v4);
    let bcast = std::net::Ipv4Addr::from(ip_u32 | !mask);
    Some(SocketAddr::from((bcast, port)))
}

/// Compute directed subnet broadcast addresses using actual interface prefix lengths
/// (important for /20, /22, /16 Wi-Fi networks where .255 on a /24 misses peers).
pub fn local_broadcast_addrs(port: u16) -> Vec<SocketAddr> {
    let mut out = Vec::new();
    for cidr in local_lan_cidrs() {
        if let Some(addr) = directed_broadcast_addr(&cidr, port) {
            if !out.contains(&addr) {
                out.push(addr);
            }
        }
    }
    for ip in local_lan_ips() {
        if let Ok(v4) = ip.parse::<std::net::Ipv4Addr>() {
            let octets = v4.octets();
            let bcast24 = SocketAddr::from(([octets[0], octets[1], octets[2], 255], port));
            if !out.contains(&bcast24) {
                out.push(bcast24);
            }
        }
    }
    out
}

pub fn generate_self_signed_cert() -> Result<(String, String)> {    use rcgen::{CertificateParams, KeyPair};
    let key_pair = KeyPair::generate().context("generating key pair")?;
    let mut params = CertificateParams::new(vec!["localhost".to_string()])?;
    params.distinguished_name = rcgen::DistinguishedName::new();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "mesh-compute");
    let cert = params.self_signed(&key_pair)?;
    Ok((cert.pem(), key_pair.serialize_pem()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slash_20_directed_broadcast_reaches_cross_octet_peers() {
        // Regression test: 192.168.7.80/20 must broadcast to 192.168.15.255:50000
        // (not 192.168.7.255) so peers like 192.168.11.217 on the same /20 are reached.
        let bcast = directed_broadcast_addr("192.168.7.80/20", 50000)
            .expect("valid /20 CIDR");
        assert_eq!(bcast, "192.168.15.255:50000".parse::<SocketAddr>().unwrap());

        let peer_bcast = directed_broadcast_addr("192.168.11.217/20", 50000)
            .expect("valid peer /20 CIDR");
        assert_eq!(peer_bcast, bcast);

        // /24 and /16 sanity checks
        assert_eq!(
            directed_broadcast_addr("10.0.5.42/24", 50000).unwrap(),
            "10.0.5.255:50000".parse::<SocketAddr>().unwrap()
        );
        assert_eq!(
            directed_broadcast_addr("172.16.4.1/16", 50000).unwrap(),
            "172.16.255.255:50000".parse::<SocketAddr>().unwrap()
        );
        assert!(directed_broadcast_addr("192.168.1.1/33", 50000).is_none());
    }
}
