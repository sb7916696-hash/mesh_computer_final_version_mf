//! `quinn` 0.11 QUIC endpoint + mTLS builder supporting ALPNs
//! `mesh/cas/1`, `mesh/stream/1`, and `mesh/rpc/1`, plus [`LinkMatrix`]
//! passive EWMA RTT/bandwidth tracking.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use mesh_types::v2::{LinkType, PeerLinkStat};
use mesh_types::NodeId;
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rustls::pki_types::CertificateDer;
use thiserror::Error;
use tracing::debug;

use crate::ca::{extract_peer_identity, CaError, NodeCertificate};

/// ALPN for Content-Addressed Store transfers.
pub const ALPN_CAS: &[u8] = b"mesh/cas/1";
/// ALPN for interactive stream / control forwarding.
pub const ALPN_STREAM: &[u8] = b"mesh/stream/1";
/// ALPN for llama.cpp RPC mTLS tunneling and mesh RPC.
pub const ALPN_RPC: &[u8] = b"mesh/rpc/1";

/// EWMA smoothing factor (alpha = 0.2) for passive RTT and bandwidth updates.
pub const EWMA_ALPHA: f64 = 0.2;

/// Conservative default bandwidth for Wi-Fi / unknown links: 20 MB/s (in bits/s).
pub const DEFAULT_WIFI_BPS: u64 = 20 * 1024 * 1024 * 8;

/// Conservative default bandwidth for wired Ethernet links: 100 MB/s (in bits/s).
pub const DEFAULT_WIRED_BPS: u64 = 100 * 1024 * 1024 * 8;

/// Pairwise RTT probe cadence (10 seconds).
pub const RTT_PROBE_INTERVAL: Duration = Duration::from_secs(10);

/// Active bandwidth probe minimum interval when idle (5 minutes).
pub const ACTIVE_BW_PROBE_INTERVAL: Duration = Duration::from_secs(300);

/// All standard Mesh-Compute v2 QUIC data-plane ALPN protocols.
pub fn all_alpns() -> Vec<Vec<u8>> {
    vec![
        ALPN_CAS.to_vec(),
        ALPN_STREAM.to_vec(),
        ALPN_RPC.to_vec(),
    ]
}

/// Errors raised by QUIC endpoint setup, connections, or peer identity checks.
#[derive(Debug, Error)]
pub enum QuicError {
    #[error("CA/TLS error: {0}")]
    Ca(#[from] CaError),
    #[error("QUIC crypto config error: {0}")]
    Crypto(#[from] quinn::crypto::rustls::NoInitialCipherSuite),
    #[error("QUIC connect error: {0}")]
    Connect(#[from] quinn::ConnectError),
    #[error("QUIC connection error: {0}")]
    Connection(#[from] quinn::ConnectionError),
    #[error("socket I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("peer certificate missing or invalid")]
    MissingPeerIdentity,
}

/// Build a `quinn::ServerConfig` with mandatory mTLS client verification.
pub fn build_quinn_server_config(
    node_cert: &NodeCertificate,
    alpns: Vec<Vec<u8>>,
) -> Result<quinn::ServerConfig, QuicError> {
    let tls_server = node_cert.server_config(alpns)?;
    let quic_crypto = QuicServerConfig::try_from(tls_server)?;
    let mut server_config = quinn::ServerConfig::with_crypto(Arc::new(quic_crypto));
    let mut transport = quinn::TransportConfig::default();
    transport.keep_alive_interval(Some(Duration::from_secs(5)));
    server_config.transport_config(Arc::new(transport));
    Ok(server_config)
}

/// Build a `quinn::ClientConfig` with Room CA verification and node mTLS auth.
pub fn build_quinn_client_config(
    node_cert: &NodeCertificate,
    alpns: Vec<Vec<u8>>,
) -> Result<quinn::ClientConfig, QuicError> {
    let tls_client = node_cert.client_config(alpns)?;
    let quic_crypto = QuicClientConfig::try_from(tls_client)?;
    let mut client_config = quinn::ClientConfig::new(Arc::new(quic_crypto));
    let mut transport = quinn::TransportConfig::default();
    transport.keep_alive_interval(Some(Duration::from_secs(5)));
    client_config.transport_config(Arc::new(transport));
    Ok(client_config)
}

/// Wrapper around a `quinn::Endpoint` configured for Mesh-Compute mTLS.
pub struct MeshQuicEndpoint {
    endpoint: quinn::Endpoint,
    node_cert: NodeCertificate,
    links: Arc<LinkMatrix>,
}

impl MeshQuicEndpoint {
    /// Bind a QUIC server+client endpoint (dual-role peer) on `bind_addr`.
    pub fn bind_dual(
        bind_addr: SocketAddr,
        node_cert: NodeCertificate,
        alpns: Vec<Vec<u8>>,
    ) -> Result<Self, QuicError> {
        let server_cfg = build_quinn_server_config(&node_cert, alpns.clone())?;
        let client_cfg = build_quinn_client_config(&node_cert, alpns)?;
        let mut endpoint = quinn::Endpoint::server(server_cfg, bind_addr)?;
        endpoint.set_default_client_config(client_cfg);
        Ok(Self {
            endpoint,
            node_cert,
            links: Arc::new(LinkMatrix::new()),
        })
    }

    /// Bind a client-only QUIC endpoint on `bind_addr`.
    pub fn bind_client(
        bind_addr: SocketAddr,
        node_cert: NodeCertificate,
        alpns: Vec<Vec<u8>>,
    ) -> Result<Self, QuicError> {
        let client_cfg = build_quinn_client_config(&node_cert, alpns)?;
        let mut endpoint = quinn::Endpoint::client(bind_addr)?;
        endpoint.set_default_client_config(client_cfg);
        Ok(Self {
            endpoint,
            node_cert,
            links: Arc::new(LinkMatrix::new()),
        })
    }

    /// Connect to a remote Mesh peer using the default ALPN list.
    pub async fn connect(
        &self,
        addr: SocketAddr,
        server_name: &str,
    ) -> Result<quinn::Connection, QuicError> {
        let connecting = self.endpoint.connect(addr, server_name)?;
        let conn = connecting.await?;
        debug!(remote = %addr, server_name = %server_name, "mTLS QUIC connection established");
        Ok(conn)
    }

    /// Connect to a remote Mesh peer proposing specific ALPN protocols.
    pub async fn connect_with_alpn(
        &self,
        addr: SocketAddr,
        server_name: &str,
        alpns: Vec<Vec<u8>>,
    ) -> Result<quinn::Connection, QuicError> {
        let client_cfg = build_quinn_client_config(&self.node_cert, alpns)?;
        let connecting = self
            .endpoint
            .connect_with(client_cfg, addr, server_name)?;
        let conn = connecting.await?;
        Ok(conn)
    }

    /// Accept the next incoming QUIC connection.
    pub fn accept(&self) -> quinn::Accept<'_> {
        self.endpoint.accept()
    }

    /// Local UDP socket address bound by this endpoint.
    pub fn local_addr(&self) -> Result<SocketAddr, QuicError> {
        Ok(self.endpoint.local_addr()?)
    }

    /// Reference to the underlying `quinn::Endpoint`.
    pub fn inner(&self) -> &quinn::Endpoint {
        &self.endpoint
    }

    /// Reference to this endpoint's node certificate.
    pub fn node_cert(&self) -> &NodeCertificate {
        &self.node_cert
    }

    /// Shared [`LinkMatrix`] tracking peer RTT and throughput.
    pub fn link_matrix(&self) -> &Arc<LinkMatrix> {
        &self.links
    }
}

/// Extract `(NodeId, RoomId)` from an authenticated `quinn::Connection`'s peer
/// certificate chain.
pub fn peer_identity_from_connection(
    conn: &quinn::Connection,
) -> Result<(NodeId, String), QuicError> {
    let identity = conn
        .peer_identity()
        .ok_or(QuicError::MissingPeerIdentity)?;
    let certs = identity
        .downcast::<Vec<CertificateDer<'static>>>()
        .map_err(|_| QuicError::MissingPeerIdentity)?;
    let leaf = certs.first().ok_or(QuicError::MissingPeerIdentity)?;
    Ok(extract_peer_identity(leaf.as_ref())?)
}

/// Negotiated ALPN protocol on an established QUIC connection, if any.
pub fn negotiated_alpn(conn: &quinn::Connection) -> Option<Vec<u8>> {
    let hs = conn.handshake_data()?;
    let tls_hs = hs.downcast::<quinn::crypto::rustls::HandshakeData>().ok()?;
    tls_hs.protocol
}

#[derive(Debug, Clone)]
struct LinkEntry {
    link_type: LinkType,
    rtt_ms: Option<f32>,
    bandwidth_bps: Option<u64>,
    last_rtt_probe: Option<Instant>,
    last_bw_probe: Option<Instant>,
    rtt_samples: u64,
    bw_samples: u64,
}

impl Default for LinkEntry {
    fn default() -> Self {
        Self {
            link_type: LinkType::Unknown,
            rtt_ms: None,
            bandwidth_bps: None,
            last_rtt_probe: None,
            last_bw_probe: None,
            rtt_samples: 0,
            bw_samples: 0,
        }
    }
}

/// Tracks per-peer RTT and bandwidth with passive EWMA (`alpha = 0.2`) and
/// conservative pre-measurement defaults (20 MB/s Wi-Fi, 100 MB/s wired).
#[derive(Debug, Default)]
pub struct LinkMatrix {
    peers: RwLock<HashMap<NodeId, LinkEntry>>,
}

impl LinkMatrix {
    pub fn new() -> Self {
        Self::default()
    }

    /// Conservative pre-measurement bandwidth in bits per second for `link_type`.
    pub fn default_bandwidth_bps(link_type: LinkType) -> u64 {
        match link_type {
            LinkType::Wired => DEFAULT_WIRED_BPS,
            LinkType::Wifi5Ghz | LinkType::Wifi24Ghz | LinkType::Unknown => DEFAULT_WIFI_BPS,
        }
    }

    /// Record the known physical link type for `peer_id`.
    pub fn set_link_type(&self, peer_id: &NodeId, link_type: LinkType) {
        if let Ok(mut guard) = self.peers.write() {
            let entry = guard.entry(peer_id.clone()).or_default();
            entry.link_type = link_type;
        }
    }

    /// Record an RTT observation using EWMA (`alpha = 0.2`).
    pub fn record_rtt(&self, peer_id: &NodeId, rtt: Duration) {
        self.record_rtt_at(peer_id, rtt, Instant::now());
    }

    /// Record an RTT observation at an explicit `Instant`.
    pub fn record_rtt_at(&self, peer_id: &NodeId, rtt: Duration, now: Instant) {
        let sample_ms = rtt.as_secs_f64() * 1000.0;
        if let Ok(mut guard) = self.peers.write() {
            let entry = guard.entry(peer_id.clone()).or_default();
            let updated = match entry.rtt_ms {
                Some(prev) => EWMA_ALPHA * sample_ms + (1.0 - EWMA_ALPHA) * (prev as f64),
                None => sample_ms,
            };
            entry.rtt_ms = Some(updated as f32);
            entry.last_rtt_probe = Some(now);
            entry.rtt_samples += 1;
        }
    }

    /// Record a completed data transfer observation (`bytes` in `duration`)
    /// using passive EWMA (`alpha = 0.2`).
    pub fn record_transfer(&self, peer_id: &NodeId, bytes: u64, duration: Duration) {
        self.record_transfer_at(peer_id, bytes, duration, Instant::now(), false);
    }

    /// Record a transfer observation at an explicit `Instant`.
    pub fn record_transfer_at(
        &self,
        peer_id: &NodeId,
        bytes: u64,
        duration: Duration,
        now: Instant,
        is_active_probe: bool,
    ) {
        let secs = duration.as_secs_f64();
        if bytes == 0 || secs <= 0.0 {
            return;
        }
        let sample_bps = ((bytes as f64) * 8.0) / secs;
        if let Ok(mut guard) = self.peers.write() {
            let entry = guard.entry(peer_id.clone()).or_default();
            let updated = match entry.bandwidth_bps {
                Some(prev) => EWMA_ALPHA * sample_bps + (1.0 - EWMA_ALPHA) * (prev as f64),
                None => sample_bps,
            };
            entry.bandwidth_bps = Some(updated.round().max(1.0) as u64);
            entry.bw_samples += 1;
            if is_active_probe {
                entry.last_bw_probe = Some(now);
            }
        }
    }

    /// Record the current QUIC-measured RTT from an active `quinn::Connection`.
    pub fn record_quic_connection_rtt(&self, peer_id: &NodeId, conn: &quinn::Connection) {
        self.record_rtt(peer_id, conn.rtt());
    }

    /// Return the current [`PeerLinkStat`] for `peer_id`, falling back to
    /// conservative defaults if no measurement exists yet.
    pub fn stat(&self, peer_id: &NodeId) -> PeerLinkStat {
        if let Ok(guard) = self.peers.read() {
            if let Some(entry) = guard.get(peer_id) {
                return PeerLinkStat {
                    peer_id: peer_id.clone(),
                    rtt_ms: entry.rtt_ms.unwrap_or(5.0),
                    bandwidth_bps: entry
                        .bandwidth_bps
                        .unwrap_or_else(|| Self::default_bandwidth_bps(entry.link_type)),
                };
            }
        }
        PeerLinkStat {
            peer_id: peer_id.clone(),
            rtt_ms: 5.0,
            bandwidth_bps: DEFAULT_WIFI_BPS,
        }
    }

    /// Whether an RTT probe is due for `peer_id` (10 s cadence).
    pub fn should_probe_rtt(&self, peer_id: &NodeId, now: Instant) -> bool {
        if let Ok(guard) = self.peers.read() {
            if let Some(entry) = guard.get(peer_id) {
                return match entry.last_rtt_probe {
                    Some(last) => now.duration_since(last) >= RTT_PROBE_INTERVAL,
                    None => true,
                };
            }
        }
        true
    }

    /// Whether an active idle bandwidth probe is allowed for `peer_id` (5 min cap).
    pub fn should_probe_bandwidth(&self, peer_id: &NodeId, now: Instant) -> bool {
        if let Ok(guard) = self.peers.read() {
            if let Some(entry) = guard.get(peer_id) {
                return match entry.last_bw_probe {
                    Some(last) => now.duration_since(last) >= ACTIVE_BW_PROBE_INTERVAL,
                    None => true,
                };
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_matrix_defaults_and_ewma_updates() {
        let matrix = LinkMatrix::new();
        let wifi_peer = NodeId("wifi-node".into());
        let wired_peer = NodeId("wired-node".into());

        matrix.set_link_type(&wifi_peer, LinkType::Wifi5Ghz);
        matrix.set_link_type(&wired_peer, LinkType::Wired);

        assert_eq!(matrix.stat(&wifi_peer).bandwidth_bps, DEFAULT_WIFI_BPS);
        assert_eq!(matrix.stat(&wired_peer).bandwidth_bps, DEFAULT_WIRED_BPS);

        // Initial RTT sample sets baseline directly.
        let t0 = Instant::now();
        matrix.record_rtt_at(&wifi_peer, Duration::from_millis(10), t0);
        assert!((matrix.stat(&wifi_peer).rtt_ms - 10.0).abs() < 0.01);

        // Second RTT sample applies EWMA alpha = 0.2: 0.2*20 + 0.8*10 = 12.0 ms.
        matrix.record_rtt_at(&wifi_peer, Duration::from_millis(20), t0 + Duration::from_secs(10));
        assert!((matrix.stat(&wifi_peer).rtt_ms - 12.0).abs() < 0.01);

        // First transfer: 50 MB in 1s = 400 Mbps.
        let fifty_mb = 50 * 1024 * 1024;
        matrix.record_transfer_at(&wired_peer, fifty_mb, Duration::from_secs(1), t0, false);
        assert_eq!(matrix.stat(&wired_peer).bandwidth_bps, fifty_mb * 8);

        // Second transfer: 100 MB in 1s = 800 Mbps -> 0.2*800 + 0.8*400 = 480 Mbps (binary MB).
        let hundred_mb = 100 * 1024 * 1024;
        matrix.record_transfer_at(
            &wired_peer,
            hundred_mb,
            Duration::from_secs(1),
            t0 + Duration::from_secs(5),
            true,
        );
        let expected = (0.2 * (hundred_mb as f64 * 8.0) + 0.8 * (fifty_mb as f64 * 8.0)).round() as u64;
        assert_eq!(matrix.stat(&wired_peer).bandwidth_bps, expected);

        // Probe intervals enforced.
        assert!(!matrix.should_probe_rtt(&wifi_peer, t0 + Duration::from_secs(15)));
        assert!(matrix.should_probe_rtt(&wifi_peer, t0 + Duration::from_secs(20)));
        assert!(!matrix.should_probe_bandwidth(&wired_peer, t0 + Duration::from_secs(60)));
        assert!(matrix.should_probe_bandwidth(&wired_peer, t0 + Duration::from_secs(306)));
    }
}
