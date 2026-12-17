//! Room Certificate Authority (CA), short-lived per-node certificates, and
//! mandatory mTLS `rustls` configuration builders.

use std::io::BufReader;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mesh_security::certificate_fingerprint;
use mesh_types::v2::RoomId;
use mesh_types::NodeId;
use rcgen::{
    BasicConstraints, Certificate, CertificateParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose, SanType, PKCS_ECDSA_P256_SHA256,
    PKCS_ED25519,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::WebPkiClientVerifier;
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use thiserror::Error;
use tracing::debug;
use x509_parser::prelude::*;

/// Default short-lived node certificate lifetime (24 hours).
pub const DEFAULT_NODE_CERT_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Default Room CA lifetime (365 days).
pub const DEFAULT_CA_TTL: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// Cryptographic algorithm used for Room CA and node keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CertKeyAlgorithm {
    /// ECDSA on NIST P-256 with SHA-256.
    #[default]
    EcdsaP256,
    /// Ed25519 signature algorithm.
    Ed25519,
}

impl CertKeyAlgorithm {
    fn rcgen_alg(self) -> &'static rcgen::SignatureAlgorithm {
        match self {
            Self::EcdsaP256 => &PKCS_ECDSA_P256_SHA256,
            Self::Ed25519 => &PKCS_ED25519,
        }
    }
}

/// Errors produced by Room CA or mTLS configuration operations.
#[derive(Debug, Error)]
pub enum CaError {
    #[error("certificate generation error: {0}")]
    Rcgen(#[from] rcgen::Error),
    #[error("TLS configuration error: {0}")]
    Rustls(#[from] rustls::Error),
    #[error("client verifier build error: {0}")]
    Verifier(#[from] rustls::server::VerifierBuilderError),
    #[error("PEM parse error: {0}")]
    Pem(String),
    #[error("X.509 parse error: {0}")]
    X509(String),
    #[error("room_id mismatch: expected `{expected}`, got `{actual}`")]
    RoomMismatch { expected: String, actual: String },
    #[error("missing node_id or room_id in peer certificate")]
    MissingIdentity,
}

/// Ensure the `ring` rustls crypto provider is installed as process default.
pub fn ensure_rustls_ring_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// A Room Certificate Authority that issues short-lived node certificates
/// bound to `node_id` and `room_id`.
pub struct RoomCa {
    room_id: RoomId,
    ca_cert: Certificate,
    ca_key: KeyPair,
    algo: CertKeyAlgorithm,
}

impl RoomCa {
    /// Create a new self-signed Room CA for `room_id`.
    pub fn create(room_id: impl Into<RoomId>) -> Result<Self, CaError> {
        Self::create_with_algorithm(room_id, CertKeyAlgorithm::EcdsaP256)
    }

    /// Create a new self-signed Room CA using the chosen key algorithm.
    pub fn create_with_algorithm(
        room_id: impl Into<RoomId>,
        algo: CertKeyAlgorithm,
    ) -> Result<Self, CaError> {
        let room_id = room_id.into();
        let ca_key = KeyPair::generate_for(algo.rcgen_alg())?;
        let mut params = CertificateParams::default();
        let now = SystemTime::now();
        apply_validity_window(&mut params, now, DEFAULT_CA_TTL);
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::CrlSign,
            KeyUsagePurpose::DigitalSignature,
        ];

        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, format!("mesh-room-ca:{room_id}"));
        dn.push(DnType::OrganizationalUnitName, room_id.clone());
        dn.push(DnType::OrganizationName, "Mesh-Compute");
        params.distinguished_name = dn;

        let ca_cert = params.self_signed(&ca_key)?;
        debug!(room_id = %room_id, "created Room CA");
        Ok(Self {
            room_id,
            ca_cert,
            ca_key,
            algo,
        })
    }

    /// Room identifier associated with this CA.
    pub fn room_id(&self) -> &str {
        &self.room_id
    }

    /// DER-encoded CA root certificate.
    pub fn ca_cert_der(&self) -> CertificateDer<'static> {
        self.ca_cert.der().clone()
    }

    /// PEM-encoded CA root certificate.
    pub fn ca_cert_pem(&self) -> String {
        self.ca_cert.pem()
    }

    /// SHA-256 hex fingerprint of the CA root certificate.
    pub fn fingerprint(&self) -> String {
        certificate_fingerprint(self.ca_cert.der().as_ref())
    }

    /// Issue a short-lived certificate for `node_id` bound to `room_id`.
    ///
    /// Includes SAN entries for `"localhost"`, `"127.0.0.1"`, any caller-supplied
    /// `san_hosts`, and a `mesh://<room_id>/<node_id>` URI SAN, plus Subject CN
    /// (`node_id`) and OU (`room_id`).
    pub fn issue_node_cert(
        &self,
        node_id: &NodeId,
        room_id: &str,
        san_hosts: &[String],
        ttl: Duration,
        algo: CertKeyAlgorithm,
    ) -> Result<NodeCertificate, CaError> {
        if room_id != self.room_id {
            return Err(CaError::RoomMismatch {
                expected: self.room_id.clone(),
                actual: room_id.to_string(),
            });
        }

        let node_key = KeyPair::generate_for(algo.rcgen_alg())?;
        let mut params = CertificateParams::default();
        let now = SystemTime::now();
        apply_validity_window(&mut params, now, ttl);
        params.is_ca = IsCa::NoCa;
        params.key_usages = vec![
            KeyUsagePurpose::DigitalSignature,
            KeyUsagePurpose::KeyEncipherment,
        ];
        params.extended_key_usages = vec![
            ExtendedKeyUsagePurpose::ServerAuth,
            ExtendedKeyUsagePurpose::ClientAuth,
        ];
        params.use_authority_key_identifier_extension = true;

        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, node_id.0.clone());
        dn.push(DnType::OrganizationalUnitName, room_id.to_string());
        dn.push(DnType::OrganizationName, "Mesh-Compute");
        params.distinguished_name = dn;

        let mut sans = Vec::new();
        // Bind canonical node DNS name and mesh URI.
        let sanitized_node = sanitize_dns_label(&node_id.0);
        let sanitized_room = sanitize_dns_label(room_id);
        let mesh_dns = format!("{sanitized_node}.{sanitized_room}.mesh.local");
        if let Ok(ia5) = mesh_dns.try_into() {
            sans.push(SanType::DnsName(ia5));
        }
        let mesh_uri = format!("mesh://{}/{}", room_id, node_id.0);
        if let Ok(ia5) = mesh_uri.try_into() {
            sans.push(SanType::URI(ia5));
        }

        for host in san_hosts {
            if let Ok(ip) = host.parse::<IpAddr>() {
                sans.push(SanType::IpAddress(ip));
            } else if let Ok(ia5) = host.clone().try_into() {
                sans.push(SanType::DnsName(ia5));
            }
        }
        if san_hosts.is_empty() {
            if let Ok(ia5) = "localhost".to_string().try_into() {
                sans.push(SanType::DnsName(ia5));
            }
            if let Ok(ip) = "127.0.0.1".parse::<IpAddr>() {
                sans.push(SanType::IpAddress(ip));
            }
        }
        params.subject_alt_names = sans;

        let cert = params.signed_by(&node_key, &self.ca_cert, &self.ca_key)?;
        let cert_der = cert.der().clone();
        let cert_pem = cert.pem();
        let key_pem = node_key.serialize_pem();
        let key_der = PrivatePkcs8KeyDer::from(node_key.serialize_der());
        let fingerprint = certificate_fingerprint(cert_der.as_ref());
        let expires_at = now + ttl;

        debug!(
            node_id = %node_id,
            room_id = %room_id,
            fingerprint = %fingerprint,
            "issued short-lived node certificate"
        );

        Ok(NodeCertificate {
            node_id: node_id.clone(),
            room_id: room_id.to_string(),
            cert_der,
            key_der,
            cert_pem,
            key_pem,
            ca_cert_der: self.ca_cert.der().clone(),
            ca_cert_pem: self.ca_cert.pem(),
            fingerprint,
            expires_at,
        })
    }

    /// Issue a node certificate with default TTL (24 hours) and CA algorithm.
    pub fn issue_default_node_cert(
        &self,
        node_id: &NodeId,
        san_hosts: &[String],
    ) -> Result<NodeCertificate, CaError> {
        self.issue_node_cert(
            node_id,
            &self.room_id,
            san_hosts,
            DEFAULT_NODE_CERT_TTL,
            self.algo,
        )
    }
}

/// A signed node certificate, its private key, and the Room CA trust anchor.
pub struct NodeCertificate {
    pub node_id: NodeId,
    pub room_id: RoomId,
    pub cert_der: CertificateDer<'static>,
    pub key_der: PrivatePkcs8KeyDer<'static>,
    pub cert_pem: String,
    pub key_pem: String,
    pub ca_cert_der: CertificateDer<'static>,
    pub ca_cert_pem: String,
    pub fingerprint: String,
    pub expires_at: SystemTime,
}

impl Clone for NodeCertificate {
    fn clone(&self) -> Self {
        Self {
            node_id: self.node_id.clone(),
            room_id: self.room_id.clone(),
            cert_der: self.cert_der.clone(),
            key_der: self.key_der.clone_key(),
            cert_pem: self.cert_pem.clone(),
            key_pem: self.key_pem.clone(),
            ca_cert_der: self.ca_cert_der.clone(),
            ca_cert_pem: self.ca_cert_pem.clone(),
            fingerprint: self.fingerprint.clone(),
            expires_at: self.expires_at,
        }
    }
}

impl std::fmt::Debug for NodeCertificate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NodeCertificate")
            .field("node_id", &self.node_id)
            .field("room_id", &self.room_id)
            .field("fingerprint", &self.fingerprint)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

impl NodeCertificate {
    /// Reconstruct a [`NodeCertificate`] from PEM-encoded cert, private key, and Room CA cert.
    pub fn from_pem(
        cert_pem: &str,
        key_pem: &str,
        ca_cert_pem: &str,
    ) -> Result<Self, CaError> {
        let certs = parse_pem_certs(cert_pem)?;
        let cert_der = certs
            .into_iter()
            .next()
            .ok_or_else(|| CaError::Pem("no certificate found in PEM".into()))?;
        let ca_certs = parse_pem_certs(ca_cert_pem)?;
        let ca_cert_der = ca_certs
            .into_iter()
            .next()
            .ok_or_else(|| CaError::Pem("no CA certificate found in PEM".into()))?;
        let key_der = parse_pem_private_key(key_pem)?;
        let (node_id, room_id, expires_at) = parse_node_cert_metadata(cert_der.as_ref())?;
        let fingerprint = certificate_fingerprint(cert_der.as_ref());

        Ok(Self {
            node_id,
            room_id,
            cert_der,
            key_der,
            cert_pem: cert_pem.to_string(),
            key_pem: key_pem.to_string(),
            ca_cert_der,
            ca_cert_pem: ca_cert_pem.to_string(),
            fingerprint,
            expires_at,
        })
    }

    /// Build a `rustls::ServerConfig` enforcing mandatory client certificate
    /// verification against the Room CA (mTLS).
    pub fn server_config(&self, alpns: Vec<Vec<u8>>) -> Result<Arc<ServerConfig>, CaError> {
        ensure_rustls_ring_provider();
        let provider = Arc::new(rustls::crypto::ring::default_provider());

        let mut root_store = RootCertStore::empty();
        root_store.add(self.ca_cert_der.clone())?;

        let client_verifier = WebPkiClientVerifier::builder_with_provider(
            Arc::new(root_store),
            Arc::clone(&provider),
        )
        .build()?;

        let mut config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_client_cert_verifier(client_verifier)
            .with_single_cert(
                vec![self.cert_der.clone()],
                PrivateKeyDer::Pkcs8(self.key_der.clone_key()),
            )?;
        config.alpn_protocols = alpns;
        Ok(Arc::new(config))
    }

    /// Build a `rustls::ClientConfig` validating server certs against the Room CA
    /// and presenting this node's certificate for client authentication (mTLS).
    pub fn client_config(&self, alpns: Vec<Vec<u8>>) -> Result<Arc<ClientConfig>, CaError> {
        ensure_rustls_ring_provider();
        let provider = Arc::new(rustls::crypto::ring::default_provider());

        let mut root_store = RootCertStore::empty();
        root_store.add(self.ca_cert_der.clone())?;

        let mut config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_root_certificates(root_store)
            .with_client_auth_cert(
                vec![self.cert_der.clone()],
                PrivateKeyDer::Pkcs8(self.key_der.clone_key()),
            )?;
        config.alpn_protocols = alpns;
        Ok(Arc::new(config))
    }
}

/// Extract `(NodeId, RoomId)` from a peer's DER-encoded X.509 certificate.
pub fn extract_peer_identity(cert_der: &[u8]) -> Result<(NodeId, RoomId), CaError> {
    let (node_id, room_id, _) = parse_node_cert_metadata(cert_der)?;
    Ok((node_id, room_id))
}

fn parse_node_cert_metadata(cert_der: &[u8]) -> Result<(NodeId, RoomId, SystemTime), CaError> {
    let (_, cert) = X509Certificate::from_der(cert_der)
        .map_err(|e| CaError::X509(e.to_string()))?;

    let mut node_id: Option<String> = None;
    let mut room_id: Option<String> = None;

    for rdn in cert.subject().iter() {
        for attr in rdn.iter() {
            if attr.attr_type() == &oid_registry::OID_X509_COMMON_NAME {
                if let Ok(s) = attr.as_str() {
                    node_id = Some(s.to_string());
                }
            } else if attr.attr_type() == &oid_registry::OID_X509_ORGANIZATIONAL_UNIT {
                if let Ok(s) = attr.as_str() {
                    room_id = Some(s.to_string());
                }
            }
        }
    }

    let node_id = node_id.ok_or(CaError::MissingIdentity)?;
    let room_id = room_id.ok_or(CaError::MissingIdentity)?;

    let not_after_secs = cert.validity().not_after.timestamp();
    let expires_at = if not_after_secs >= 0 {
        UNIX_EPOCH + Duration::from_secs(not_after_secs as u64)
    } else {
        UNIX_EPOCH
    };

    Ok((NodeId(node_id), room_id, expires_at))
}

fn parse_pem_certs(pem_str: &str) -> Result<Vec<CertificateDer<'static>>, CaError> {
    let mut reader = BufReader::new(pem_str.as_bytes());
    rustls_pemfile::certs(&mut reader)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| CaError::Pem(e.to_string()))
}

fn parse_pem_private_key(pem_str: &str) -> Result<PrivatePkcs8KeyDer<'static>, CaError> {
    let mut reader = BufReader::new(pem_str.as_bytes());
    match rustls_pemfile::private_key(&mut reader).map_err(|e| CaError::Pem(e.to_string()))? {
        Some(PrivateKeyDer::Pkcs8(k)) => Ok(k),
        Some(_) => Err(CaError::Pem("expected PKCS#8 private key".into())),
        None => Err(CaError::Pem("no private key found in PEM".into())),
    }
}

fn apply_validity_window(params: &mut CertificateParams, now: SystemTime, ttl: Duration) {
    let elapsed = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let epoch = rcgen::date_time_ymd(1970, 1, 1);
    let clock_skew = Duration::from_secs(60);
    params.not_before = epoch + elapsed.saturating_sub(clock_skew);
    params.not_after = epoch + elapsed.saturating_add(ttl);
}

fn sanitize_dns_label(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' })
        .collect();
    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "node".to_string()
    } else {
        trimmed.chars().take(63).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_ca_issues_ecdsa_and_ed25519_certs_bound_to_node_and_room() {
        let ca = RoomCa::create("room-alpha").unwrap();
        let node_a = ca
            .issue_node_cert(
                &NodeId("node-a".into()),
                "room-alpha",
                &["localhost".into(), "127.0.0.1".into()],
                Duration::from_secs(3600),
                CertKeyAlgorithm::EcdsaP256,
            )
            .unwrap();
        let node_b = ca
            .issue_node_cert(
                &NodeId("node-b".into()),
                "room-alpha",
                &["localhost".into()],
                Duration::from_secs(3600),
                CertKeyAlgorithm::Ed25519,
            )
            .unwrap();

        let (id_a, rm_a) = extract_peer_identity(node_a.cert_der.as_ref()).unwrap();
        assert_eq!(id_a, NodeId("node-a".into()));
        assert_eq!(rm_a, "room-alpha");

        let (id_b, rm_b) = extract_peer_identity(node_b.cert_der.as_ref()).unwrap();
        assert_eq!(id_b, NodeId("node-b".into()));
        assert_eq!(rm_b, "room-alpha");

        // PEM round-trip preserves identity and fingerprint.
        let reloaded =
            NodeCertificate::from_pem(&node_a.cert_pem, &node_a.key_pem, &node_a.ca_cert_pem)
                .unwrap();
        assert_eq!(reloaded.node_id, NodeId("node-a".into()));
        assert_eq!(reloaded.room_id, "room-alpha");
        assert_eq!(reloaded.fingerprint, node_a.fingerprint);

        // Building mTLS configs succeeds.
        assert!(node_a.server_config(vec![b"mesh/cas/1".to_vec()]).is_ok());
        assert!(node_b.client_config(vec![b"mesh/cas/1".to_vec()]).is_ok());
    }

    #[test]
    fn issuing_for_wrong_room_fails() {
        let ca = RoomCa::create("room-1").unwrap();
        let err = ca
            .issue_node_cert(
                &NodeId("n1".into()),
                "room-2",
                &[],
                Duration::from_secs(60),
                CertKeyAlgorithm::EcdsaP256,
            )
            .unwrap_err();
        assert!(matches!(err, CaError::RoomMismatch { .. }));
    }
}
