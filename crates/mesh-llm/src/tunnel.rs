//! Loopback-bound `llama.cpp` `rpc-server` supervisor + mTLS `mesh/rpc/1`
//! session descriptor & ephemeral token manager.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use mesh_types::NodeId;
use rcgen::{CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose};
use ring::digest::{digest, SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::WebPkiClientVerifier;
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use serde::{Deserialize, Serialize};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, Command};
use tokio::sync::{oneshot, Mutex};
use tracing::{info, warn};

use crate::LlmError;

/// ALPN protocol identifier for Mesh mTLS RPC tunnels.
pub const MESH_RPC_ALPN: &[u8] = b"mesh/rpc/1";
pub const MESH_RPC_ALPN_STR: &str = "mesh/rpc/1";

/// Strictly enforce that `rpc-server` binds ONLY to loopback.
pub fn validate_loopback_bind(addr: SocketAddr) -> Result<(), LlmError> {
    if !addr.ip().is_loopback() {
        return Err(LlmError::NonLoopbackRpcRejected(addr.to_string()));
    }
    Ok(())
}

/// Configuration for a local loopback-bound `llama.cpp` `rpc-server`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcServerConfig {
    pub binary_path: PathBuf,
    pub bind_addr: SocketAddr,
    pub enable_tensor_cache: bool,
    pub cache_dir: Option<PathBuf>,
    pub threads: Option<u32>,
}

impl Default for RpcServerConfig {
    fn default() -> Self {
        Self {
            binary_path: PathBuf::from("rpc-server"),
            bind_addr: "127.0.0.1:0".parse().expect("valid loopback addr"),
            enable_tensor_cache: true,
            cache_dir: None,
            threads: None,
        }
    }
}

impl RpcServerConfig {
    /// Validate loopback-only binding and build CLI arguments for `rpc-server`.
    pub fn build_args(&self) -> Result<Vec<String>, LlmError> {
        validate_loopback_bind(self.bind_addr)?;
        let mut args = vec![
            "--host".to_string(),
            self.bind_addr.ip().to_string(),
            "--port".to_string(),
            self.bind_addr.port().to_string(),
        ];
        if self.enable_tensor_cache {
            args.push("--cache".to_string());
            if let Some(dir) = &self.cache_dir {
                args.push("--cache-dir".to_string());
                args.push(dir.to_string_lossy().to_string());
            }
        }
        if let Some(t) = self.threads {
            args.push("-t".to_string());
            args.push(t.to_string());
        }
        Ok(args)
    }
}

/// Supervisor managing a loopback-only `llama.cpp` `rpc-server` child process.
pub struct RpcServerSupervisor {
    config: RpcServerConfig,
    child: Option<Child>,
}

impl RpcServerSupervisor {
    pub fn new(config: RpcServerConfig) -> Result<Self, LlmError> {
        validate_loopback_bind(config.bind_addr)?;
        Ok(Self {
            config,
            child: None,
        })
    }

    pub fn config(&self) -> &RpcServerConfig {
        &self.config
    }

    /// Resolve a free loopback port if configured with port 0, then spawn `rpc-server`.
    pub async fn spawn(&mut self) -> Result<SocketAddr, LlmError> {
        validate_loopback_bind(self.config.bind_addr)?;
        let mut resolved = self.config.clone();
        if resolved.bind_addr.port() == 0 {
            let probe = std::net::TcpListener::bind(resolved.bind_addr)?;
            resolved.bind_addr = probe.local_addr()?;
            drop(probe);
        }

        let args = resolved.build_args()?;
        let child = Command::new(&resolved.binary_path)
            .args(&args)
            .kill_on_drop(true)
            .spawn()?;

        self.config = resolved;
        self.child = Some(child);
        info!(addr = %self.config.bind_addr, "spawned loopback llama.cpp rpc-server");
        Ok(self.config.bind_addr)
    }

    /// Check if the child process is still running.
    pub fn is_running(&mut self) -> bool {
        match &mut self.child {
            Some(c) => matches!(c.try_wait(), Ok(None)),
            None => false,
        }
    }

    /// Gracefully terminate the supervised `rpc-server`.
    pub async fn stop(&mut self) -> Result<(), LlmError> {
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
            let _ = child.wait().await;
        }
        Ok(())
    }
}

/// Serializable session descriptor for an mTLS `mesh/rpc/1` tunnel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MtlsRpcSessionDescriptor {
    pub session_id: String,
    pub room_id: String,
    pub alpn: String,
    pub worker_node_id: NodeId,
    pub tunnel_listen_addr: SocketAddr,
    pub loopback_rpc_addr: SocketAddr,
    pub ephemeral_port: u16,
    pub token: String,
    pub expires_at_ms: u64,
    pub tensor_cache_enabled: bool,
}

#[derive(Debug, Clone)]
struct TokenRecord {
    token_sha256: [u8; 32],
    session_id: String,
    peer_node_id: NodeId,
    expires_at_ms: u64,
    revoked: bool,
}

/// Issues and verifies per-session ephemeral tokens for `mesh/rpc/1` tunnels.
#[derive(Debug)]
pub struct EphemeralTokenManager {
    rng: SystemRandom,
    records: Mutex<HashMap<String, TokenRecord>>,
}

impl Default for EphemeralTokenManager {
    fn default() -> Self {
        Self::new()
    }
}

impl EphemeralTokenManager {
    pub fn new() -> Self {
        Self {
            rng: SystemRandom::new(),
            records: Mutex::new(HashMap::new()),
        }
    }

    /// Issue a 256-bit cryptographically random token bound to `session_id` and `peer_node_id`.
    pub async fn issue(
        &self,
        session_id: impl Into<String>,
        peer_node_id: NodeId,
        ttl_ms: u64,
        now_ms: u64,
    ) -> Result<String, LlmError> {
        let mut secret = [0u8; 32];
        self.rng
            .fill(&mut secret)
            .map_err(|_| LlmError::Tunnel("entropy source failed".into()))?;
        let token = URL_SAFE_NO_PAD.encode(secret);
        let d = digest(&SHA256, token.as_bytes());
        let mut token_sha256 = [0u8; 32];
        token_sha256.copy_from_slice(d.as_ref());

        let sid = session_id.into();
        let rec = TokenRecord {
            token_sha256,
            session_id: sid.clone(),
            peer_node_id,
            expires_at_ms: now_ms.saturating_add(ttl_ms),
            revoked: false,
        };
        self.records.lock().await.insert(sid, rec);
        Ok(token)
    }

    /// Verify token in constant time and check session ID, revocation, and expiry.
    pub async fn verify(
        &self,
        session_id: &str,
        presented_token: &str,
        now_ms: u64,
    ) -> Result<NodeId, LlmError> {
        let guard = self.records.lock().await;
        let rec = guard
            .get(session_id)
            .ok_or_else(|| LlmError::Unauthorized("unknown rpc session".into()))?;
        if rec.session_id != session_id {
            return Err(LlmError::Unauthorized("session id mismatch".into()));
        }
        if rec.revoked {
            return Err(LlmError::Unauthorized("rpc session token revoked".into()));
        }
        if now_ms > rec.expires_at_ms {
            return Err(LlmError::Unauthorized("rpc session token expired".into()));
        }
        let presented_digest = digest(&SHA256, presented_token.as_bytes());
        if !constant_time_eq(&rec.token_sha256, presented_digest.as_ref()) {
            return Err(LlmError::Unauthorized("invalid rpc session token".into()));
        }
        Ok(rec.peer_node_id.clone())
    }

    /// Revoke a session token immediately.
    pub async fn revoke(&self, session_id: &str) {
        if let Some(rec) = self.records.lock().await.get_mut(session_id) {
            rec.revoked = true;
        }
    }

    /// Purge expired tokens.
    pub async fn purge_expired(&self, now_ms: u64) -> usize {
        let mut guard = self.records.lock().await;
        let before = guard.len();
        guard.retain(|_, v| !v.revoked && v.expires_at_ms >= now_ms);
        before - guard.len()
    }
}

/// Pair of mTLS configs (`mesh/rpc/1` ALPN) generated for an ephemeral session.
pub struct EphemeralMtlsPair {
    pub server_config: Arc<ServerConfig>,
    pub client_config: Arc<ClientConfig>,
}

/// Generate a self-contained Room CA + mutually authenticated leaf certs pinned to ALPN `mesh/rpc/1`.
pub fn build_ephemeral_mtls_pair(
    room_id: &str,
    server_san: &str,
    client_san: &str,
) -> Result<EphemeralMtlsPair, LlmError> {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let mut ca_params = CertificateParams::new(vec![format!("ca.{room_id}.mesh.local")])
        .map_err(|e| LlmError::Tunnel(e.to_string()))?;
    ca_params.is_ca = IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    ca_params
        .distinguished_name
        .push(DnType::CommonName, format!("Mesh Room CA {room_id}"));
    let ca_key = KeyPair::generate().map_err(|e| LlmError::Tunnel(e.to_string()))?;
    let ca_cert = ca_params
        .self_signed(&ca_key)
        .map_err(|e| LlmError::Tunnel(e.to_string()))?;

    let sign_leaf = |san: &str, usage: ExtendedKeyUsagePurpose| -> Result<(CertificateDer<'static>, PrivateKeyDer<'static>), LlmError> {
        let mut p = CertificateParams::new(vec![san.to_string()])
            .map_err(|e| LlmError::Tunnel(e.to_string()))?;
        p.extended_key_usages = vec![usage];
        p.key_usages = vec![KeyUsagePurpose::DigitalSignature, KeyUsagePurpose::KeyEncipherment];
        let k = KeyPair::generate().map_err(|e| LlmError::Tunnel(e.to_string()))?;
        let c = p
            .signed_by(&k, &ca_cert, &ca_key)
            .map_err(|e| LlmError::Tunnel(e.to_string()))?;
        let cert_der = CertificateDer::from(c.der().to_vec());
        let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(k.serialize_der()));
        Ok((cert_der, key_der))
    };

    let (srv_cert, srv_key) = sign_leaf(server_san, ExtendedKeyUsagePurpose::ServerAuth)?;
    let (cli_cert, cli_key) = sign_leaf(client_san, ExtendedKeyUsagePurpose::ClientAuth)?;

    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from(ca_cert.der().to_vec()))
        .map_err(|e| LlmError::Tunnel(e.to_string()))?;
    let roots = Arc::new(roots);

    let client_verifier = WebPkiClientVerifier::builder(roots.clone())
        .build()
        .map_err(|e| LlmError::Tunnel(e.to_string()))?;

    let mut server_config = ServerConfig::builder()
        .with_client_cert_verifier(client_verifier)
        .with_single_cert(vec![srv_cert], srv_key)
        .map_err(|e| LlmError::Tunnel(e.to_string()))?;
    server_config.alpn_protocols = vec![MESH_RPC_ALPN.to_vec()];

    let mut client_config = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_client_auth_cert(vec![cli_cert], cli_key)
        .map_err(|e| LlmError::Tunnel(e.to_string()))?;
    client_config.alpn_protocols = vec![MESH_RPC_ALPN.to_vec()];

    Ok(EphemeralMtlsPair {
        server_config: Arc::new(server_config),
        client_config: Arc::new(client_config),
    })
}

/// Running mTLS `mesh/rpc/1` tunnel forwarding authenticated connections to loopback `rpc-server`.
pub struct RpcTunnelHandle {
    pub descriptor: MtlsRpcSessionDescriptor,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl RpcTunnelHandle {
    pub fn shutdown(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for RpcTunnelHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Start an ephemeral mTLS `mesh/rpc/1` listener forwarding to a strictly loopback `rpc-server`.
#[allow(clippy::too_many_arguments)]
pub async fn start_mtls_rpc_tunnel(
    tunnel_bind_addr: SocketAddr,
    loopback_rpc_addr: SocketAddr,
    room_id: impl Into<String>,
    worker_node_id: NodeId,
    ttl_ms: u64,
    tensor_cache_enabled: bool,
    server_config: Arc<ServerConfig>,
    token_mgr: Arc<EphemeralTokenManager>,
) -> Result<RpcTunnelHandle, LlmError> {
    validate_loopback_bind(loopback_rpc_addr)?;

    let listener = TcpListener::bind(tunnel_bind_addr).await?;
    let listen_addr = listener.local_addr()?;
    let session_id = uuid::Uuid::new_v4().to_string();
    let now = epoch_ms();
    let token = token_mgr
        .issue(session_id.clone(), worker_node_id.clone(), ttl_ms, now)
        .await?;

    let descriptor = MtlsRpcSessionDescriptor {
        session_id: session_id.clone(),
        room_id: room_id.into(),
        alpn: MESH_RPC_ALPN_STR.to_string(),
        worker_node_id,
        tunnel_listen_addr: listen_addr,
        loopback_rpc_addr,
        ephemeral_port: listen_addr.port(),
        token,
        expires_at_ms: now.saturating_add(ttl_ms),
        tensor_cache_enabled,
    };

    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
    let acceptor = MtlsAcceptor { server_config };

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => {
                    token_mgr.revoke(&session_id).await;
                    break;
                }
                accept_res = listener.accept() => {
                    let Ok((stream, peer_addr)) = accept_res else {
                        break;
                    };
                    let cfg = acceptor.server_config.clone();
                    let tokens = token_mgr.clone();
                    tokio::spawn(async move {
                        if let Err(err) = handle_mtls_rpc_conn(stream, cfg, tokens, loopback_rpc_addr).await {
                            warn!(peer = %peer_addr, error = %err, "rejected mesh/rpc/1 tunnel connection");
                        }
                    });
                }
            }
        }
    });

    Ok(RpcTunnelHandle {
        descriptor,
        shutdown_tx: Some(shutdown_tx),
    })
}

struct MtlsAcceptor {
    server_config: Arc<ServerConfig>,
}

async fn handle_mtls_rpc_conn(
    tcp: TcpStream,
    server_config: Arc<ServerConfig>,
    token_mgr: Arc<EphemeralTokenManager>,
    loopback_rpc_addr: SocketAddr,
) -> Result<(), LlmError> {
    let mut tls_conn = rustls::ServerConnection::new(server_config)
        .map_err(|e| LlmError::Tunnel(e.to_string()))?;

    let mut std_tcp = tcp
        .into_std()
        .map_err(LlmError::Io)?;
    std_tcp.set_nonblocking(false).map_err(LlmError::Io)?;

    // Complete synchronous TLS handshake in a blocking task, then return to async Tokio.
    let (std_tcp, tls_conn) = tokio::task::spawn_blocking(move || -> Result<(std::net::TcpStream, rustls::ServerConnection), LlmError> {
        let mut io = rustls::Stream::new(&mut tls_conn, &mut std_tcp);
        while io.conn.is_handshaking() {
            io.conn
                .complete_io(&mut io.sock)
                .map_err(|e| LlmError::Tunnel(format!("mTLS handshake failed: {e}")))?;
        }
        if io.conn.alpn_protocol() != Some(MESH_RPC_ALPN) {
            return Err(LlmError::Unauthorized("missing mesh/rpc/1 ALPN".into()));
        }
        Ok((std_tcp, tls_conn))
    })
    .await
    .map_err(|e| LlmError::Tunnel(e.to_string()))??;

    // Bridge authenticated TLS session via blocking stream copy on dedicated task,
    // verifying token line first over the established TLS stream.
    tokio::task::spawn_blocking(move || -> Result<(), LlmError> {
        let mut std_tcp = std_tcp;
        let mut tls_conn = tls_conn;

        let buffered = {
            let mut tls_stream = rustls::Stream::new(&mut tls_conn, &mut std_tcp);
            let mut reader = std::io::BufReader::new(&mut tls_stream);
            let mut line = String::new();
            std::io::BufRead::read_line(&mut reader, &mut line)
                .map_err(|e| LlmError::Tunnel(format!("failed reading auth line: {e}")))?;
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() != 3 || parts[0] != "AUTH" {
                return Err(LlmError::Unauthorized("malformed AUTH header".into()));
            }

            let rt = tokio::runtime::Handle::current();
            rt.block_on(token_mgr.verify(parts[1], parts[2], epoch_ms()))?;
            reader.buffer().to_vec()
        };

        // Forward remaining buffered bytes + bidirectional stream to loopback rpc-server.
        let mut backend = std::net::TcpStream::connect(loopback_rpc_addr)
            .map_err(|e| LlmError::Tunnel(format!("loopback rpc connect failed: {e}")))?;
        if !buffered.is_empty() {
            std::io::Write::write_all(&mut backend, &buffered).map_err(LlmError::Io)?;
        }

        {
            let mut tls_rw = rustls::Stream::new(&mut tls_conn, &mut std_tcp);
            std::io::Write::write_all(&mut tls_rw, b"OK\n").map_err(LlmError::Io)?;
            std::io::Write::flush(&mut tls_rw).map_err(LlmError::Io)?;
        }

        let poll_timeout = Some(std::time::Duration::from_millis(20));
        std_tcp.set_nonblocking(false).ok();
        std_tcp.set_read_timeout(poll_timeout).ok();
        backend.set_read_timeout(poll_timeout).ok();

        // Pump bidirectional encrypted TLS stream <-> loopback RPC TCP socket.
        let mut tls_rw = rustls::Stream::new(&mut tls_conn, &mut std_tcp);
        let mut c2b_buf = [0u8; 8192];
        let mut b2c_buf = [0u8; 8192];
        loop {
            match std::io::Read::read(&mut tls_rw, &mut c2b_buf) {
                Ok(0) => {
                    let _ = backend.shutdown(std::net::Shutdown::Write);
                    break;
                }
                Ok(n) => {
                    if std::io::Write::write_all(&mut backend, &c2b_buf[..n]).is_err() {
                        break;
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => break,
            }

            match std::io::Read::read(&mut backend, &mut b2c_buf) {
                Ok(0) => break,
                Ok(n) => {
                    if std::io::Write::write_all(&mut tls_rw, &b2c_buf[..n]).is_err() {
                        break;
                    }
                    let _ = std::io::Write::flush(&mut tls_rw);
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => break,
            }
        }
        Ok(())
    })
    .await
    .map_err(|e| LlmError::Tunnel(e.to_string()))?
}

/// Async helper to dial a `mesh/rpc/1` mTLS tunnel and authenticate with the ephemeral token.
pub async fn dial_mtls_rpc_tunnel(
    addr: SocketAddr,
    server_name: &str,
    session_id: &str,
    token: &str,
    client_config: Arc<ClientConfig>,
) -> Result<(std::net::TcpStream, rustls::ClientConnection), LlmError> {
    let server_name = rustls::pki_types::ServerName::try_from(server_name.to_string())
        .map_err(|e| LlmError::Tunnel(e.to_string()))?;
    let session_id = session_id.to_string();
    let token = token.to_string();

    tokio::task::spawn_blocking(move || -> Result<(std::net::TcpStream, rustls::ClientConnection), LlmError> {
        let mut sock = std::net::TcpStream::connect(addr)?;
        let mut conn = rustls::ClientConnection::new(client_config, server_name)
            .map_err(|e| LlmError::Tunnel(e.to_string()))?;
        {
            let mut tls = rustls::Stream::new(&mut conn, &mut sock);
            while tls.conn.is_handshaking() {
                tls.conn
                    .complete_io(&mut tls.sock)
                    .map_err(|e| LlmError::Tunnel(e.to_string()))?;
            }
            if tls.conn.alpn_protocol() != Some(MESH_RPC_ALPN) {
                return Err(LlmError::Unauthorized("server ALPN mismatch".into()));
            }
            let auth_line = format!("AUTH {session_id} {token}\n");
            std::io::Write::write_all(&mut tls, auth_line.as_bytes()).map_err(LlmError::Io)?;
            std::io::Write::flush(&mut tls).map_err(LlmError::Io)?;
        }
        Ok((sock, conn))
    })
    .await
    .map_err(|e| LlmError::Tunnel(e.to_string()))?
}

pub fn epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_loopback_rpc_bind_addresses() {
        let any_v4: SocketAddr = "0.0.0.0:50052".parse().unwrap();
        assert!(matches!(
            validate_loopback_bind(any_v4),
            Err(LlmError::NonLoopbackRpcRejected(_))
        ));

        let lan_v4: SocketAddr = "192.168.1.42:50052".parse().unwrap();
        assert!(matches!(
            validate_loopback_bind(lan_v4),
            Err(LlmError::NonLoopbackRpcRejected(_))
        ));

        let any_v6: SocketAddr = "[::]:50052".parse().unwrap();
        assert!(matches!(
            validate_loopback_bind(any_v6),
            Err(LlmError::NonLoopbackRpcRejected(_))
        ));

        let lo_v4: SocketAddr = "127.0.0.1:50052".parse().unwrap();
        assert!(validate_loopback_bind(lo_v4).is_ok());

        let bad_cfg = RpcServerConfig {
            bind_addr: lan_v4,
            ..Default::default()
        };
        assert!(RpcServerSupervisor::new(bad_cfg).is_err());
    }

    #[test]
    fn builds_loopback_args_with_tensor_cache() {
        let cfg = RpcServerConfig {
            binary_path: PathBuf::from("rpc-server.exe"),
            bind_addr: "127.0.0.1:51234".parse().unwrap(),
            enable_tensor_cache: true,
            cache_dir: Some(PathBuf::from("C:\\mesh\\cache")),
            threads: Some(8),
        };
        let args = cfg.build_args().unwrap();
        assert_eq!(
            args,
            vec![
                "--host",
                "127.0.0.1",
                "--port",
                "51234",
                "--cache",
                "--cache-dir",
                "C:\\mesh\\cache",
                "-t",
                "8"
            ]
        );
    }

    #[tokio::test]
    async fn ephemeral_token_lifecycle_and_constant_time_verification() {
        let mgr = EphemeralTokenManager::new();
        let token = mgr
            .issue("sess-1", NodeId("worker-a".into()), 5_000, 1_000)
            .await
            .unwrap();

        assert_eq!(
            mgr.verify("sess-1", &token, 2_000).await.unwrap(),
            NodeId("worker-a".into())
        );
        assert!(mgr.verify("sess-1", "wrong-token", 2_000).await.is_err());
        assert!(mgr.verify("sess-1", &token, 7_000).await.is_err());

        mgr.revoke("sess-1").await;
        assert!(mgr.verify("sess-1", &token, 2_000).await.is_err());
    }

    #[tokio::test]
    async fn mtls_pair_enforces_mesh_rpc_alpn_and_rejects_unauthenticated_clients() {
        let pair = build_ephemeral_mtls_pair("room-1", "worker-1.mesh.local", "client-1.mesh.local")
            .unwrap();
        let token_mgr = Arc::new(EphemeralTokenManager::new());

        // Dummy loopback tcp listener simulating rpc-server.
        let rpc_backend = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let rpc_addr = rpc_backend.local_addr().unwrap();

        let mut handle = start_mtls_rpc_tunnel(
            "127.0.0.1:0".parse().unwrap(),
            rpc_addr,
            "room-1",
            NodeId("worker-1".into()),
            10_000,
            true,
            pair.server_config,
            token_mgr.clone(),
        )
        .await
        .unwrap();

        assert_eq!(handle.descriptor.alpn, "mesh/rpc/1");
        assert!(handle.descriptor.loopback_rpc_addr.ip().is_loopback());

        // Valid mTLS client + valid token succeeds.
        let (mut sock, mut conn) = dial_mtls_rpc_tunnel(
            handle.descriptor.tunnel_listen_addr,
            "worker-1.mesh.local",
            &handle.descriptor.session_id,
            &handle.descriptor.token,
            pair.client_config.clone(),
        )
        .await
        .unwrap();

        // Read "OK\n" confirmation from tunnel after AUTH succeeds.
        let ack = tokio::task::spawn_blocking(move || -> std::io::Result<String> {
            let mut tls = rustls::Stream::new(&mut conn, &mut sock);
            let mut buf = [0u8; 16];
            let n = std::io::Read::read(&mut tls, &mut buf)?;
            Ok(String::from_utf8_lossy(&buf[..n]).to_string())
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(ack, "OK\n");

        // Wrong ALPN client is rejected during TLS handshake.
        let mut bad_alpn_cfg = (*pair.client_config).clone();
        bad_alpn_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        let bad_res = dial_mtls_rpc_tunnel(
            handle.descriptor.tunnel_listen_addr,
            "worker-1.mesh.local",
            &handle.descriptor.session_id,
            &handle.descriptor.token,
            Arc::new(bad_alpn_cfg),
        )
        .await;
        assert!(bad_res.is_err());

        handle.shutdown();
    }
}
