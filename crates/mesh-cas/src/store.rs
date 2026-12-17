//! Local disk BLAKE3 Content-Addressed Store with atomic writes (`tempfile`),
//! 20 GiB configurable LRU quota, `pin_models` protection, and `BloomSummary`
//! export.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use mesh_types::v2::{BloomSummary, CasSettings, DigestHex};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tracing::{debug, info, warn};

use crate::CasError;

/// Default CAS quota: 20 GiB.
pub const DEFAULT_CAS_QUOTA_BYTES: u64 = 20 * 1024 * 1024 * 1024;

/// Default Bloom filter word count (64 u64 words = 4096 bits).
const BLOOM_WORDS: usize = 64;
const BLOOM_HASHES: u8 = 3;

/// Classification of a stored blob for eviction policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum BlobKind {
    /// Normal workload input/output artifact; eligible for LRU eviction.
    #[default]
    Regular,
    /// Model weight/tensor blob; protected from LRU eviction when `pin_models` is true.
    Model,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BlobEntry {
    digest: DigestHex,
    size: u64,
    last_access_tick: u64,
    is_model: bool,
    pinned: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct CasIndex {
    next_tick: u64,
    total_bytes: u64,
    entries: HashMap<DigestHex, BlobEntry>,
}

/// Statistics snapshot for a [`CasStore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CasStats {
    pub blob_count: usize,
    pub pinned_count: usize,
    pub total_bytes: u64,
    pub quota_bytes: u64,
}

/// Local disk BLAKE3 CAS storing blobs by 64-char hex digest.
pub struct CasStore {
    root: PathBuf,
    blobs_dir: PathBuf,
    index_path: PathBuf,
    quota_bytes: u64,
    pin_models: bool,
    index: Mutex<CasIndex>,
}

impl CasStore {
    /// Open or create a [`CasStore`] at `root` using default [`CasSettings`]
    /// (20 GiB quota, `pin_models = true`).
    pub fn open(root: impl AsRef<Path>) -> Result<Self, CasError> {
        Self::open_with_settings(root, CasSettings::default())
    }

    /// Open or create a [`CasStore`] at `root` with custom [`CasSettings`].
    pub fn open_with_settings(
        root: impl AsRef<Path>,
        settings: CasSettings,
    ) -> Result<Self, CasError> {
        let root = root.as_ref().to_path_buf();
        let blobs_dir = root.join("blobs");
        fs::create_dir_all(&blobs_dir)?;
        let index_path = root.join("index.json");

        let mut loaded_index = if index_path.exists() {
            match fs::read(&index_path) {
                Ok(bytes) => serde_json::from_slice::<CasIndex>(&bytes).unwrap_or_default(),
                Err(_) => CasIndex::default(),
            }
        } else {
            CasIndex::default()
        };

        // Reconcile index against actual files on disk so orphaned entries are cleaned
        // and pre-existing blobs are discovered.
        reconcile_disk(&blobs_dir, &mut loaded_index, settings.pin_models)?;

        let store = Self {
            root,
            blobs_dir,
            index_path,
            quota_bytes: settings.quota_bytes,
            pin_models: settings.pin_models,
            index: Mutex::new(loaded_index),
        };
        store.persist_index()?;
        Ok(store)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn quota_bytes(&self) -> u64 {
        self.quota_bytes
    }

    pub fn pin_models(&self) -> bool {
        self.pin_models
    }

    /// Return current store statistics.
    pub fn stats(&self) -> CasStats {
        let guard = self.index.lock().unwrap_or_else(|e| e.into_inner());
        let pinned_count = guard.entries.values().filter(|e| e.pinned).count();
        CasStats {
            blob_count: guard.entries.len(),
            pinned_count,
            total_bytes: guard.total_bytes,
            quota_bytes: self.quota_bytes,
        }
    }

    /// Store `data` in the CAS and return its 64-char BLAKE3 hex digest.
    pub fn put_bytes(&self, data: &[u8], kind: BlobKind) -> Result<DigestHex, CasError> {
        let digest = blake3::hash(data).to_hex().to_string();
        let size = data.len() as u64;
        self.ensure_capacity_for(size, Some(&digest))?;

        let dest = self.blob_path_unchecked(&digest);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }

        if !dest.exists() {
            let dir = dest.parent().unwrap_or(&self.blobs_dir);
            let mut tmp = NamedTempFile::new_in(dir)?;
            tmp.write_all(data)?;
            tmp.as_file().sync_all()?;
            match tmp.persist(&dest) {
                Ok(_) => {}
                Err(err) => {
                    // If another thread persisted the identical content concurrently, ignore AlreadyExists.
                    if !dest.exists() {
                        return Err(CasError::Io(err.error));
                    }
                }
            }
        }

        self.record_insert(&digest, size, kind)?;
        Ok(digest)
    }

    /// Stream a file from `src_path` into the CAS without loading the whole file
    /// into memory.
    pub fn put_file(&self, src_path: &Path, kind: BlobKind) -> Result<DigestHex, CasError> {
        let meta = fs::metadata(src_path)?;
        let size = meta.len();
        self.ensure_capacity_for(size, None)?;

        let mut file = File::open(src_path)?;
        let mut hasher = blake3::Hasher::new();
        let mut tmp = NamedTempFile::new_in(&self.blobs_dir)?;
        let mut buf = [0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            tmp.write_all(&buf[..n])?;
            total += n as u64;
        }
        tmp.as_file().sync_all()?;

        let digest = hasher.finalize().to_hex().to_string();
        let dest = self.blob_path_unchecked(&digest);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }

        if !dest.exists() {
            if let Err(err) = tmp.persist(&dest) {
                if !dest.exists() {
                    return Err(CasError::Io(err.error));
                }
            }
        }

        self.record_insert(&digest, total, kind)?;
        Ok(digest)
    }

    /// Check whether `digest_hex` is present in the store.
    pub fn contains(&self, digest_hex: &str) -> bool {
        if validate_digest_hex(digest_hex).is_err() {
            return false;
        }
        self.blob_path_unchecked(digest_hex).exists()
    }

    /// Read and BLAKE3-verify a blob by its 64-char hex digest, updating LRU access time.
    pub fn get_bytes(&self, digest_hex: &str) -> Result<Vec<u8>, CasError> {
        validate_digest_hex(digest_hex)?;
        let path = self.blob_path_unchecked(digest_hex);
        if !path.exists() {
            return Err(CasError::NotFound(digest_hex.to_string()));
        }
        let bytes = fs::read(&path)?;
        let actual = blake3::hash(&bytes).to_hex().to_string();
        if actual != digest_hex {
            warn!(expected = %digest_hex, actual = %actual, "corrupted blob detected on disk");
            return Err(CasError::DigestMismatch {
                expected: digest_hex.to_string(),
                actual,
            });
        }
        self.touch_lru(digest_hex)?;
        Ok(bytes)
    }

    /// Pin an existing blob so LRU eviction will not delete it.
    pub fn pin(&self, digest_hex: &str) -> Result<(), CasError> {
        validate_digest_hex(digest_hex)?;
        {
            let mut guard = self.index.lock().unwrap_or_else(|e| e.into_inner());
            let entry = guard
                .entries
                .get_mut(digest_hex)
                .ok_or_else(|| CasError::NotFound(digest_hex.to_string()))?;
            entry.pinned = true;
        }
        self.persist_index()
    }

    /// Unpin a blob so it becomes eligible for LRU eviction.
    pub fn unpin(&self, digest_hex: &str) -> Result<(), CasError> {
        validate_digest_hex(digest_hex)?;
        {
            let mut guard = self.index.lock().unwrap_or_else(|e| e.into_inner());
            let entry = guard
                .entries
                .get_mut(digest_hex)
                .ok_or_else(|| CasError::NotFound(digest_hex.to_string()))?;
            entry.pinned = false;
        }
        self.persist_index()?;
        self.evict_if_over_quota()
    }

    /// Delete a blob by digest.
    pub fn remove(&self, digest_hex: &str) -> Result<bool, CasError> {
        validate_digest_hex(digest_hex)?;
        let path = self.blob_path_unchecked(digest_hex);
        let removed_file = if path.exists() {
            fs::remove_file(&path)?;
            true
        } else {
            false
        };
        {
            let mut guard = self.index.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(removed) = guard.entries.remove(digest_hex) {
                guard.total_bytes = guard.total_bytes.saturating_sub(removed.size);
            }
        }
        self.persist_index()?;
        Ok(removed_file)
    }

    /// Export a [`BloomSummary`] representing all blobs currently stored in this CAS.
    pub fn bloom_summary(&self) -> BloomSummary {
        let mut summary = BloomSummary {
            bitset: vec![0u64; BLOOM_WORDS],
            num_hashes: BLOOM_HASHES,
        };
        let guard = self.index.lock().unwrap_or_else(|e| e.into_inner());
        for digest in guard.entries.keys() {
            summary.insert_hex(digest);
        }
        summary
    }

    /// Return the disk path for a validated digest if present.
    pub fn blob_path(&self, digest_hex: &str) -> Result<PathBuf, CasError> {
        validate_digest_hex(digest_hex)?;
        Ok(self.blob_path_unchecked(digest_hex))
    }

    fn blob_path_unchecked(&self, digest_hex: &str) -> PathBuf {
        let prefix = &digest_hex[..2];
        self.blobs_dir.join(prefix).join(digest_hex)
    }

    fn ensure_capacity_for(
        &self,
        incoming_size: u64,
        incoming_digest: Option<&str>,
    ) -> Result<(), CasError> {
        let mut to_delete: Vec<PathBuf> = Vec::new();
        {
            let mut guard = self.index.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(d) = incoming_digest {
                if guard.entries.contains_key(d) {
                    return Ok(());
                }
            }
            if incoming_size > self.quota_bytes {
                return Err(CasError::QuotaExceeded {
                    needed: incoming_size,
                    quota: self.quota_bytes,
                });
            }

            while guard.total_bytes.saturating_add(incoming_size) > self.quota_bytes {
                let victim_digest = guard
                    .entries
                    .values()
                    .filter(|e| !e.pinned)
                    .min_by_key(|e| e.last_access_tick)
                    .map(|e| e.digest.clone());

                match victim_digest {
                    Some(d) => {
                        if let Some(entry) = guard.entries.remove(&d) {
                            guard.total_bytes = guard.total_bytes.saturating_sub(entry.size);
                            to_delete.push(self.blob_path_unchecked(&d));
                            debug!(digest = %d, size = entry.size, "LRU evicted CAS blob");
                        }
                    }
                    None => {
                        return Err(CasError::QuotaExceeded {
                            needed: guard.total_bytes.saturating_add(incoming_size),
                            quota: self.quota_bytes,
                        });
                    }
                }
            }
        }

        for path in to_delete {
            if path.exists() {
                let _ = fs::remove_file(path);
            }
        }
        Ok(())
    }

    fn evict_if_over_quota(&self) -> Result<(), CasError> {
        self.ensure_capacity_for(0, None)?;
        self.persist_index()
    }

    fn record_insert(
        &self,
        digest: &str,
        size: u64,
        kind: BlobKind,
    ) -> Result<(), CasError> {
        {
            let mut guard = self.index.lock().unwrap_or_else(|e| e.into_inner());
            guard.next_tick += 1;
            let tick = guard.next_tick;
            let is_model = kind == BlobKind::Model;
            let should_pin = is_model && self.pin_models;

            if let Some(existing) = guard.entries.get_mut(digest) {
                existing.last_access_tick = tick;
                if is_model {
                    existing.is_model = true;
                }
                if should_pin {
                    existing.pinned = true;
                }
            } else {
                guard.total_bytes = guard.total_bytes.saturating_add(size);
                guard.entries.insert(
                    digest.to_string(),
                    BlobEntry {
                        digest: digest.to_string(),
                        size,
                        last_access_tick: tick,
                        is_model,
                        pinned: should_pin,
                    },
                );
            }
        }
        self.persist_index()?;
        info!(digest = %digest, size = size, ?kind, "stored CAS blob");
        Ok(())
    }

    fn touch_lru(&self, digest: &str) -> Result<(), CasError> {
        {
            let mut guard = self.index.lock().unwrap_or_else(|e| e.into_inner());
            guard.next_tick += 1;
            let tick = guard.next_tick;
            if let Some(entry) = guard.entries.get_mut(digest) {
                entry.last_access_tick = tick;
            }
        }
        self.persist_index()
    }

    fn persist_index(&self) -> Result<(), CasError> {
        let bytes = {
            let guard = self.index.lock().unwrap_or_else(|e| e.into_inner());
            serde_json::to_vec(&*guard)?
        };
        let mut tmp = NamedTempFile::new_in(&self.root)?;
        tmp.write_all(&bytes)?;
        tmp.as_file().sync_all()?;
        tmp.persist(&self.index_path)
            .map_err(|e| CasError::Io(e.error))?;
        Ok(())
    }
}

/// Validate that `digest_hex` is a 64-character lowercase hexadecimal BLAKE3 digest.
pub fn validate_digest_hex(digest_hex: &str) -> Result<(), CasError> {
    if digest_hex.len() != 64
        || !digest_hex
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(CasError::InvalidDigest(digest_hex.to_string()));
    }
    Ok(())
}

fn reconcile_disk(
    blobs_dir: &Path,
    index: &mut CasIndex,
    pin_models: bool,
) -> Result<(), CasError> {
    let mut on_disk = HashMap::new();
    for entry in fs::read_dir(blobs_dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        for blob in fs::read_dir(&path)? {
            let blob = blob?;
            let blob_path = blob.path();
            if !blob_path.is_file() {
                continue;
            }
            if let Some(name) = blob_path.file_name().and_then(|n| n.to_str()) {
                if validate_digest_hex(name).is_ok() {
                    let size = blob.metadata()?.len();
                    on_disk.insert(name.to_string(), size);
                }
            }
        }
    }

    index.entries.retain(|k, _| on_disk.contains_key(k));
    for (digest, size) in on_disk {
        if !index.entries.contains_key(&digest) {
            index.next_tick += 1;
            let tick = index.next_tick;
            index.entries.insert(
                digest.clone(),
                BlobEntry {
                    digest,
                    size,
                    last_access_tick: tick,
                    is_model: false,
                    pinned: false,
                },
            );
        } else if let Some(existing) = index.entries.get_mut(&digest) {
            existing.size = size;
            if existing.is_model && pin_models {
                existing.pinned = true;
            }
        }
    }
    index.total_bytes = index.entries.values().map(|e| e.size).sum();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn put_get_and_bloom_summary_round_trip() {
        let dir = tempdir().unwrap();
        let store = CasStore::open(dir.path()).unwrap();
        assert_eq!(store.quota_bytes(), DEFAULT_CAS_QUOTA_BYTES);

        let payload = b"hello mesh-cas blake3";
        let digest = store.put_bytes(payload, BlobKind::Regular).unwrap();
        assert_eq!(digest.len(), 64);
        assert!(store.contains(&digest));
        assert_eq!(store.get_bytes(&digest).unwrap(), payload);

        let bloom = store.bloom_summary();
        assert!(bloom.might_contain_hex(&digest));
    }

    #[test]
    fn lru_evicts_oldest_regular_and_protects_pinned_models() {
        let dir = tempdir().unwrap();
        let store = CasStore::open_with_settings(
            dir.path(),
            CasSettings {
                quota_bytes: 100,
                pin_models: true,
            },
        )
        .unwrap();

        let model = [7u8; 40];
        let reg1 = [1u8; 30];
        let reg2 = [2u8; 30];
        let reg3 = [3u8; 40];

        let d_model = store.put_bytes(&model, BlobKind::Model).unwrap();
        let d_reg1 = store.put_bytes(&reg1, BlobKind::Regular).unwrap();
        let d_reg2 = store.put_bytes(&reg2, BlobKind::Regular).unwrap();

        // Touch reg1 so reg2 becomes the least-recently-used unpinned blob.
        let _ = store.get_bytes(&d_reg1).unwrap();

        // Adding reg3 (40 bytes) requires evicting 40 bytes (100 total currently):
        // reg2 (30B) is evicted first, then reg1 (30B) because 40+30+40 = 110 > 100,
        // while d_model MUST remain pinned and protected!
        let d_reg3 = store.put_bytes(&reg3, BlobKind::Regular).unwrap();

        assert!(store.contains(&d_model), "pinned model must not be evicted");
        assert!(store.contains(&d_reg3));
        assert!(!store.contains(&d_reg2));
        assert!(!store.contains(&d_reg1));
        assert!(store.stats().total_bytes <= 100);
    }

    #[test]
    fn disk_corruption_is_detected_on_get() {
        let dir = tempdir().unwrap();
        let store = CasStore::open(dir.path()).unwrap();
        let digest = store.put_bytes(b"clean-data", BlobKind::Regular).unwrap();
        let path = store.blob_path(&digest).unwrap();
        fs::write(&path, b"corrupted!").unwrap();

        let err = store.get_bytes(&digest).unwrap_err();
        assert!(matches!(err, CasError::DigestMismatch { .. }));
    }
}
