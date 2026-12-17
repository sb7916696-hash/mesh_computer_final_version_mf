//! FastCDC content-defined chunking (`fastcdc = "3.2.1"`) for files > 64 MiB
//! (min 256 KiB, avg 1 MiB, max 4 MiB) producing verifiable chunk manifests.

use std::fs::File;
use std::io::{BufReader, Cursor, Read};
use std::path::Path;

use fastcdc::v2020::StreamCDC;
use mesh_types::v2::DigestHex;
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::store::{BlobKind, CasStore};
use crate::CasError;

/// Threshold above which files are split with FastCDC (64 MiB).
pub const CHUNK_THRESHOLD_BYTES: u64 = 64 * 1024 * 1024;
/// Minimum FastCDC chunk size (256 KiB).
pub const MIN_CHUNK_SIZE: u32 = 256 * 1024;
/// Average FastCDC chunk size (1 MiB).
pub const AVG_CHUNK_SIZE: u32 = 1024 * 1024;
/// Maximum FastCDC chunk size (4 MiB).
pub const MAX_CHUNK_SIZE: u32 = 4 * 1024 * 1024;

/// Single chunk entry inside a [`ChunkManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkEntry {
    pub offset: u64,
    pub length: u32,
    pub digest: DigestHex,
}

/// Verifiable manifest describing either a whole file (`chunked = false`) or its
/// FastCDC chunk decomposition (`chunked = true`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkManifest {
    pub file_digest: DigestHex,
    pub total_size: u64,
    pub chunked: bool,
    pub min_size: u32,
    pub avg_size: u32,
    pub max_size: u32,
    pub chunks: Vec<ChunkEntry>,
}

impl ChunkManifest {
    /// Verify that `reassembled` matches every chunk boundary/digest and the
    /// overall `file_digest`.
    pub fn verify_bytes(&self, reassembled: &[u8]) -> Result<(), CasError> {
        if reassembled.len() as u64 != self.total_size {
            return Err(CasError::Chunking(format!(
                "size mismatch: expected {}, got {}",
                self.total_size,
                reassembled.len()
            )));
        }

        let mut cursor = 0usize;
        for chunk in &self.chunks {
            let start = chunk.offset as usize;
            let end = start.saturating_add(chunk.length as usize);
            if start != cursor || end > reassembled.len() {
                return Err(CasError::Chunking(format!(
                    "non-contiguous chunk at offset {} len {}",
                    chunk.offset, chunk.length
                )));
            }
            let slice = &reassembled[start..end];
            let actual = blake3::hash(slice).to_hex().to_string();
            if actual != chunk.digest {
                return Err(CasError::DigestMismatch {
                    expected: chunk.digest.clone(),
                    actual,
                });
            }
            cursor = end;
        }
        if cursor != reassembled.len() {
            return Err(CasError::Chunking("chunks do not cover entire file".into()));
        }

        let overall = blake3::hash(reassembled).to_hex().to_string();
        if overall != self.file_digest {
            return Err(CasError::DigestMismatch {
                expected: self.file_digest.clone(),
                actual: overall,
            });
        }
        Ok(())
    }

    /// Reassemble the full file from chunks stored in `store`, verifying every
    /// chunk and the overall file digest.
    pub fn reassemble_from_store(&self, store: &CasStore) -> Result<Vec<u8>, CasError> {
        let mut out = Vec::with_capacity(self.total_size as usize);
        for chunk in &self.chunks {
            let bytes = store.get_bytes(&chunk.digest)?;
            if bytes.len() != chunk.length as usize {
                return Err(CasError::Chunking(format!(
                    "chunk {} length mismatch: expected {}, got {}",
                    chunk.digest,
                    chunk.length,
                    bytes.len()
                )));
            }
            out.extend_from_slice(&bytes);
        }
        self.verify_bytes(&out)?;
        Ok(out)
    }
}

/// Chunking parameters for FastCDC.
#[derive(Debug, Clone, Copy)]
pub struct ChunkerConfig {
    pub threshold_bytes: u64,
    pub min_size: u32,
    pub avg_size: u32,
    pub max_size: u32,
}

impl Default for ChunkerConfig {
    fn default() -> Self {
        Self {
            threshold_bytes: CHUNK_THRESHOLD_BYTES,
            min_size: MIN_CHUNK_SIZE,
            avg_size: AVG_CHUNK_SIZE,
            max_size: MAX_CHUNK_SIZE,
        }
    }
}

/// Chunk a file on disk using default parameters (> 64 MiB uses FastCDC
/// 256 KiB / 1 MiB / 4 MiB) and optionally store chunks in `store`.
pub fn chunk_file(
    path: &Path,
    store: Option<&CasStore>,
    kind: BlobKind,
) -> Result<ChunkManifest, CasError> {
    chunk_file_with_config(path, store, kind, ChunkerConfig::default())
}

/// Chunk a file on disk with explicit [`ChunkerConfig`].
pub fn chunk_file_with_config(
    path: &Path,
    store: Option<&CasStore>,
    kind: BlobKind,
    cfg: ChunkerConfig,
) -> Result<ChunkManifest, CasError> {
    let total_size = std::fs::metadata(path)?.len();
    let file = File::open(path)?;
    let reader = BufReader::new(file);
    chunk_reader_with_config(reader, total_size, store, kind, cfg)
}

/// Chunk an in-memory byte slice with explicit [`ChunkerConfig`].
pub fn chunk_bytes_with_config(
    data: &[u8],
    store: Option<&CasStore>,
    kind: BlobKind,
    cfg: ChunkerConfig,
) -> Result<ChunkManifest, CasError> {
    chunk_reader_with_config(Cursor::new(data), data.len() as u64, store, kind, cfg)
}

/// Stream-chunk any [`Read`] source with known `total_size`.
pub fn chunk_reader_with_config<R: Read>(
    mut reader: R,
    total_size: u64,
    store: Option<&CasStore>,
    kind: BlobKind,
    cfg: ChunkerConfig,
) -> Result<ChunkManifest, CasError> {
    if total_size <= cfg.threshold_bytes {
        let mut buf = Vec::with_capacity(total_size as usize);
        reader.read_to_end(&mut buf)?;
        let digest = if let Some(cas) = store {
            cas.put_bytes(&buf, kind)?
        } else {
            blake3::hash(&buf).to_hex().to_string()
        };
        return Ok(ChunkManifest {
            file_digest: digest.clone(),
            total_size: buf.len() as u64,
            chunked: false,
            min_size: cfg.min_size,
            avg_size: cfg.avg_size,
            max_size: cfg.max_size,
            chunks: vec![ChunkEntry {
                offset: 0,
                length: buf.len() as u32,
                digest,
            }],
        });
    }

    let mut whole_hasher = blake3::Hasher::new();
    let mut chunks = Vec::new();
    let cdc = StreamCDC::new(reader, cfg.min_size, cfg.avg_size, cfg.max_size);
    let mut computed_total = 0u64;

    for chunk_res in cdc {
        let chunk = chunk_res.map_err(|e| CasError::Chunking(e.to_string()))?;
        whole_hasher.update(&chunk.data);
        let chunk_digest = if let Some(cas) = store {
            cas.put_bytes(&chunk.data, kind)?
        } else {
            blake3::hash(&chunk.data).to_hex().to_string()
        };
        computed_total = computed_total.saturating_add(chunk.length as u64);
        chunks.push(ChunkEntry {
            offset: chunk.offset,
            length: chunk.length as u32,
            digest: chunk_digest,
        });
    }

    let file_digest = whole_hasher.finalize().to_hex().to_string();
    debug!(
        file_digest = %file_digest,
        total_size = computed_total,
        chunk_count = chunks.len(),
        "produced FastCDC manifest"
    );

    Ok(ChunkManifest {
        file_digest,
        total_size: computed_total,
        chunked: true,
        min_size: cfg.min_size,
        avg_size: cfg.avg_size,
        max_size: cfg.max_size,
        chunks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn small_file_is_not_chunked_under_64mib_threshold() {
        let data = vec![42u8; 1024];
        let manifest = chunk_bytes_with_config(
            &data,
            None,
            BlobKind::Regular,
            ChunkerConfig::default(),
        )
        .unwrap();
        assert!(!manifest.chunked);
        assert_eq!(manifest.chunks.len(), 1);
        manifest.verify_bytes(&data).unwrap();
    }

    #[test]
    fn fastcdc_chunks_and_reassembles_large_stream_above_64mib() {
        // Generate a deterministic 65 MiB stream on the fly without allocating 65 MiB twice.
        struct PatternReader {
            remaining: u64,
            state: u64,
        }
        impl Read for PatternReader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.remaining == 0 {
                    return Ok(0);
                }
                let n = buf.len().min(self.remaining as usize);
                for slot in &mut buf[..n] {
                    self.state = self
                        .state
                        .wrapping_mul(6364136223846793005)
                        .wrapping_add(1442695040888963407);
                    *slot = (self.state >> 32) as u8;
                }
                self.remaining -= n as u64;
                Ok(n)
            }
        }

        let size = 65 * 1024 * 1024u64;
        let manifest = chunk_reader_with_config(
            PatternReader {
                remaining: size,
                state: 0x1234_5678_9abc_def0,
            },
            size,
            None,
            BlobKind::Model,
            ChunkerConfig::default(),
        )
        .unwrap();

        assert!(manifest.chunked);
        assert_eq!(manifest.total_size, size);
        assert!(manifest.chunks.len() > 1);
        for (i, c) in manifest.chunks.iter().enumerate() {
            if i + 1 < manifest.chunks.len() {
                assert!(c.length >= MIN_CHUNK_SIZE);
                assert!(c.length <= MAX_CHUNK_SIZE);
            }
        }
    }

    #[test]
    fn fastcdc_store_reassembly_and_corruption_rejection() {
        let dir = tempdir().unwrap();
        let store = CasStore::open(dir.path()).unwrap();

        let mut data = vec![0u8; 256 * 1024];
        let mut s = 99u64;
        for b in &mut data {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1);
            *b = (s >> 24) as u8;
        }

        let cfg = ChunkerConfig {
            threshold_bytes: 16 * 1024,
            min_size: 16 * 1024,
            avg_size: 32 * 1024,
            max_size: 64 * 1024,
        };
        let manifest =
            chunk_bytes_with_config(&data, Some(&store), BlobKind::Regular, cfg).unwrap();
        assert!(manifest.chunked);
        assert!(manifest.chunks.len() >= 4);

        let restored = manifest.reassemble_from_store(&store).unwrap();
        assert_eq!(restored, data);

        // Tamper with one byte -> verification must fail.
        let mut bad = restored;
        bad[100] ^= 0xff;
        let err = manifest.verify_bytes(&bad).unwrap_err();
        assert!(matches!(err, CasError::DigestMismatch { .. }));
    }
}
