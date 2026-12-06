//! QUIC (`mesh/cas/1`) and async framed peer-to-peer blob transfer with
//! BLAKE3 verification and corruption rejection.

use std::sync::Arc;

use mesh_types::v2::DigestHex;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tracing::{debug, warn};

use crate::store::{validate_digest_hex, BlobKind, CasStore};
use crate::CasError;

/// Maximum JSON control frame size (1 MiB).
const MAX_HEADER_BYTES: usize = 1024 * 1024;
/// Maximum single blob transfer payload (2 GiB).
const MAX_BLOB_BYTES: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CasRequest {
    GetBlob { digest: DigestHex },
    HasBlobs { digests: Vec<DigestHex> },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CasResponseHeader {
    BlobFound { digest: DigestHex, size: u64 },
    NotFound { digest: DigestHex },
    HaveBlobs { present: Vec<DigestHex> },
    Error { message: String },
}

/// Serve incoming `mesh/cas/1` bidirectional streams on an established QUIC connection.
pub async fn serve_cas_connection(
    conn: quinn::Connection,
    store: Arc<CasStore>,
) -> Result<(), CasError> {
    loop {
        match conn.accept_bi().await {
            Ok((send, recv)) => {
                let store = Arc::clone(&store);
                tokio::spawn(async move {
                    if let Err(e) = serve_cas_rw(send, recv, store).await {
                        warn!(error = %e, "CAS stream handler error");
                    }
                });
            }
            Err(quinn::ConnectionError::ApplicationClosed(_))
            | Err(quinn::ConnectionError::LocallyClosed) => return Ok(()),
            Err(e) => return Err(CasError::Transfer(e.to_string())),
        }
    }
}

/// Serve a single framed CAS request/response exchange on separate writer/reader halves.
pub async fn serve_cas_rw<W, R>(
    mut writer: W,
    mut reader: R,
    store: Arc<CasStore>,
) -> Result<(), CasError>
where
    W: AsyncWrite + Unpin,
    R: AsyncRead + Unpin,
{
    let req: CasRequest = read_json_frame(&mut reader).await?;
    match req {
        CasRequest::GetBlob { digest } => {
            if let Err(e) = validate_digest_hex(&digest) {
                write_json_frame(
                    &mut writer,
                    &CasResponseHeader::Error {
                        message: e.to_string(),
                    },
                )
                .await?;
                writer.shutdown().await?;
                return Ok(());
            }
            match store.get_bytes(&digest) {
                Ok(bytes) => {
                    let hdr = CasResponseHeader::BlobFound {
                        digest,
                        size: bytes.len() as u64,
                    };
                    write_json_frame(&mut writer, &hdr).await?;
                    writer.write_all(&bytes).await?;
                    writer.flush().await?;
                    writer.shutdown().await?;
                }
                Err(CasError::NotFound(_)) => {
                    write_json_frame(&mut writer, &CasResponseHeader::NotFound { digest }).await?;
                    writer.shutdown().await?;
                }
                Err(e) => {
                    write_json_frame(
                        &mut writer,
                        &CasResponseHeader::Error {
                            message: e.to_string(),
                        },
                    )
                    .await?;
                    writer.shutdown().await?;
                }
            }
        }
        CasRequest::HasBlobs { digests } => {
            let present = digests
                .into_iter()
                .filter(|d| store.contains(d))
                .collect();
            write_json_frame(&mut writer, &CasResponseHeader::HaveBlobs { present }).await?;
            writer.shutdown().await?;
        }
    }
    Ok(())
}

/// Fetch a blob over a `quinn::Connection` (`mesh/cas/1`), verify its BLAKE3
/// digest, and persist it into `store`.
pub async fn fetch_blob_quic(
    conn: &quinn::Connection,
    expected_digest: &str,
    store: &CasStore,
    kind: BlobKind,
) -> Result<Vec<u8>, CasError> {
    let (send, recv) = conn
        .open_bi()
        .await
        .map_err(|e| CasError::Transfer(e.to_string()))?;
    fetch_blob_rw(send, recv, expected_digest, store, kind).await
}

/// Fetch a blob over any async writer/reader pair, verify its BLAKE3 digest
/// before committing to `store`, and reject corrupted data.
pub async fn fetch_blob_rw<W, R>(
    mut writer: W,
    mut reader: R,
    expected_digest: &str,
    store: &CasStore,
    kind: BlobKind,
) -> Result<Vec<u8>, CasError>
where
    W: AsyncWrite + Unpin,
    R: AsyncRead + Unpin,
{
    validate_digest_hex(expected_digest)?;

    write_json_frame(
        &mut writer,
        &CasRequest::GetBlob {
            digest: expected_digest.to_string(),
        },
    )
    .await?;
    writer.flush().await?;

    let hdr: CasResponseHeader = read_json_frame(&mut reader).await?;
    match hdr {
        CasResponseHeader::BlobFound { digest, size } => {
            if digest != expected_digest {
                return Err(CasError::DigestMismatch {
                    expected: expected_digest.to_string(),
                    actual: digest,
                });
            }
            if size > MAX_BLOB_BYTES {
                return Err(CasError::Transfer(format!(
                    "blob size {size} exceeds max {MAX_BLOB_BYTES}"
                )));
            }
            let mut payload = vec![0u8; size as usize];
            reader.read_exact(&mut payload).await?;

            let actual = blake3::hash(&payload).to_hex().to_string();
            if actual != expected_digest {
                warn!(
                    expected = %expected_digest,
                    actual = %actual,
                    "rejected corrupted peer CAS blob"
                );
                return Err(CasError::DigestMismatch {
                    expected: expected_digest.to_string(),
                    actual,
                });
            }

            store.put_bytes(&payload, kind)?;
            debug!(digest = %expected_digest, size = size, "fetched and verified CAS blob");
            Ok(payload)
        }
        CasResponseHeader::NotFound { digest } => Err(CasError::NotFound(digest)),
        CasResponseHeader::Error { message } => Err(CasError::Transfer(message)),
        CasResponseHeader::HaveBlobs { .. } => {
            Err(CasError::Transfer("unexpected HaveBlobs response".into()))
        }
    }
}

async fn write_json_frame<W: AsyncWrite + Unpin, T: Serialize>(
    writer: &mut W,
    value: &T,
) -> Result<(), CasError> {
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > MAX_HEADER_BYTES {
        return Err(CasError::Transfer("frame exceeds max header size".into()));
    }
    let len = bytes.len() as u32;
    writer.write_all(&len.to_be_bytes()).await?;
    writer.write_all(&bytes).await?;
    Ok(())
}

async fn read_json_frame<R: AsyncRead + Unpin, T: for<'de> Deserialize<'de>>(
    reader: &mut R,
) -> Result<T, CasError> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_HEADER_BYTES {
        return Err(CasError::Transfer(format!(
            "frame length {len} exceeds max {MAX_HEADER_BYTES}"
        )));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    Ok(serde_json::from_slice(&buf)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mesh_net::ca::{CertKeyAlgorithm, RoomCa};
    use mesh_net::quic::{MeshQuicEndpoint, ALPN_CAS};
    use mesh_types::NodeId;
    use std::time::Duration;
    use tempfile::tempdir;

    #[tokio::test]
    async fn quic_peer_blob_fetch_verifies_blake3_over_mtls() {
        let ca = RoomCa::create("cas-room").unwrap();
        let hosts = vec!["localhost".to_string(), "127.0.0.1".to_string()];
        let server_cert = ca
            .issue_node_cert(
                &NodeId("cas-server".into()),
                "cas-room",
                &hosts,
                Duration::from_secs(3600),
                CertKeyAlgorithm::EcdsaP256,
            )
            .unwrap();
        let client_cert = ca
            .issue_node_cert(
                &NodeId("cas-client".into()),
                "cas-room",
                &hosts,
                Duration::from_secs(3600),
                CertKeyAlgorithm::EcdsaP256,
            )
            .unwrap();

        let server_dir = tempdir().unwrap();
        let server_store = Arc::new(CasStore::open(server_dir.path()).unwrap());
        let payload = b"model-weights-tensor-chunk-data-1234567890";
        let digest = server_store.put_bytes(payload, BlobKind::Model).unwrap();

        let client_dir = tempdir().unwrap();
        let client_store = CasStore::open(client_dir.path()).unwrap();

        let server_ep = MeshQuicEndpoint::bind_dual(
            "127.0.0.1:0".parse().unwrap(),
            server_cert,
            vec![ALPN_CAS.to_vec()],
        )
        .unwrap();
        let server_addr = server_ep.local_addr().unwrap();

        let store_clone = Arc::clone(&server_store);
        let server_task = tokio::spawn(async move {
            if let Some(incoming) = server_ep.accept().await {
                let conn = incoming.await.unwrap();
                let _ = serve_cas_connection(conn, store_clone).await;
            }
        });

        let client_ep = MeshQuicEndpoint::bind_client(
            "127.0.0.1:0".parse().unwrap(),
            client_cert,
            vec![ALPN_CAS.to_vec()],
        )
        .unwrap();
        let conn = client_ep.connect(server_addr, "localhost").await.unwrap();

        let fetched = fetch_blob_quic(&conn, &digest, &client_store, BlobKind::Model)
            .await
            .unwrap();
        assert_eq!(fetched, payload);
        assert!(client_store.contains(&digest));

        // Missing blob returns NotFound.
        let missing_digest = blake3::hash(b"missing").to_hex().to_string();
        let err = fetch_blob_quic(&conn, &missing_digest, &client_store, BlobKind::Regular)
            .await
            .unwrap_err();
        assert!(matches!(err, CasError::NotFound(_)));

        conn.close(0u32.into(), b"done");
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn corrupted_peer_payload_is_rejected_and_not_stored() {
        let client_dir = tempdir().unwrap();
        let client_store = CasStore::open(client_dir.path()).unwrap();

        let real_data = b"authentic-blob-bytes";
        let expected_digest = blake3::hash(real_data).to_hex().to_string();

        let (client_io, server_io) = tokio::io::duplex(4096);
        let (c_read, c_write) = tokio::io::split(client_io);
        let (mut s_read, mut s_write) = tokio::io::split(server_io);

        let d_clone = expected_digest.clone();
        tokio::spawn(async move {
            let _req: CasRequest = read_json_frame(&mut s_read).await.unwrap();
            let tampered = b"corrupted-blob-bytes";
            write_json_frame(
                &mut s_write,
                &CasResponseHeader::BlobFound {
                    digest: d_clone,
                    size: tampered.len() as u64,
                },
            )
            .await
            .unwrap();
            s_write.write_all(tampered).await.unwrap();
            s_write.shutdown().await.unwrap();
        });

        let err = fetch_blob_rw(c_write, c_read, &expected_digest, &client_store, BlobKind::Regular)
            .await
            .unwrap_err();
        assert!(matches!(err, CasError::DigestMismatch { .. }));
        assert!(!client_store.contains(&expected_digest));
    }
}
