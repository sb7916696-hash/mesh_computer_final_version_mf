//! Restoring a remote workload's outputs to the origin's declared paths.
//!
//! Owned by the restore/workspace workstream. Nothing is written to a user path
//! until its hash matches the manifest, and no existing file is replaced
//! silently under the default policy.
//!
//! The staging directory mirrors the workspace: a staged copy of `frames/a.png`
//! lives at `<staging>/frames/a.png`. Every destination name is validated
//! against the destination root before the first byte is written, so a manifest
//! containing a traversal entry fails the whole restore with nothing on disk
//! changed. Everything after that is per entry: one bad hash marks that entry
//! failed and the rest still land.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::workspace::{resolve_within, safe_relative};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictPolicy {
    /// Abort the whole restore if any destination exists with different content.
    Refuse,
    /// Replace only when the file on disk is the one the manifest described.
    OverwriteIfUnchanged,
    /// Write beside the existing file with a numeric suffix.
    Rename,
    /// Replace regardless. Explicit opt-in only.
    Overwrite,
}

impl Default for ConflictPolicy {
    fn default() -> Self {
        Self::Refuse
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreEntry {
    /// Workspace-relative destination, never absolute.
    pub relative: String,
    pub sha256: String,
    pub size: u64,
    /// Content hash the destination had when the task started, when known.
    pub expected_existing_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreReport {
    /// Names actually written, relative to the destination root. A renamed
    /// conflict reports the new name, so the caller can show it to the user.
    pub restored: Vec<String>,
    /// Entries already present with identical content; nothing was touched.
    pub skipped: Vec<String>,
    /// Entries deliberately not written because the destination differs (and
    /// the policy did not allow replacing it).
    pub conflicts: Vec<String>,
    /// `(relative, reason)` for staged copies that could not be trusted or
    /// written.
    pub failed: Vec<(String, String)>,
    /// False when any entry failed or was left in conflict.
    pub complete: bool,
}

pub fn restore(
    staging_dir: &Path,
    destination_root: &Path,
    entries: &[RestoreEntry],
    policy: ConflictPolicy,
) -> Result<RestoreReport> {
    // Step 1, before any write: every destination name must resolve inside the
    // destination root. One bad entry fails the whole restore, because a
    // half-restored workspace is harder to reason about than none at all.
    let mut destinations = Vec::with_capacity(entries.len());
    for entry in entries {
        let path = resolve_within(destination_root, &entry.relative).with_context(|| {
            format!(
                "restore entry `{}` is not a safe destination under {}",
                entry.relative,
                destination_root.display()
            )
        })?;
        destinations.push(path);
    }

    let mut report = RestoreReport {
        restored: Vec::new(),
        skipped: Vec::new(),
        conflicts: Vec::new(),
        failed: Vec::new(),
        complete: true,
    };

    for (entry, destination) in entries.iter().zip(destinations) {
        // Step 2: the staged copy must match the manifest exactly. A truncated
        // or corrupted staging file is never allowed to reach the destination.
        let staged = match safe_relative(&entry.relative) {
            Ok(relative) => staging_dir.join(relative),
            Err(error) => {
                report
                    .failed
                    .push((entry.relative.clone(), error.to_string()));
                report.complete = false;
                continue;
            }
        };
        if let Err(error) = verify_staged(&staged, entry) {
            report
                .failed
                .push((entry.relative.clone(), format!("{error:#}")));
            report.complete = false;
            continue;
        }

        // Step 3: what is already at the destination?
        let existing = match current_hash(&destination) {
            Ok(hash) => hash,
            Err(error) => {
                report
                    .failed
                    .push((entry.relative.clone(), format!("{error:#}")));
                report.complete = false;
                continue;
            }
        };

        if let Some(hash) = &existing {
            if hash.eq_ignore_ascii_case(&entry.sha256) {
                // Identical content: no rewrite, no mtime change.
                report.skipped.push(entry.relative.clone());
                continue;
            }
        }

        let target = match (existing.as_deref(), policy) {
            (None, _) => destination.clone(),
            (Some(_), ConflictPolicy::Refuse) => {
                report.conflicts.push(entry.relative.clone());
                report.complete = false;
                continue;
            }
            (Some(hash), ConflictPolicy::OverwriteIfUnchanged) => {
                let unchanged = entry
                    .expected_existing_sha256
                    .as_deref()
                    .map(|expected| expected.eq_ignore_ascii_case(hash))
                    .unwrap_or(false);
                if !unchanged {
                    report.conflicts.push(entry.relative.clone());
                    report.complete = false;
                    continue;
                }
                destination.clone()
            }
            (Some(_), ConflictPolicy::Rename) => resolve_conflict(&destination),
            (Some(_), ConflictPolicy::Overwrite) => destination.clone(),
        };

        let replace = existing.is_some() && target == destination;
        match write_atomic(&target, &staged, replace) {
            Ok(()) => match relative_name(destination_root, &target) {
                Some(name) => report.restored.push(name),
                None => report.restored.push(entry.relative.clone()),
            },
            Err(error) => {
                report
                    .failed
                    .push((entry.relative.clone(), format!("{error:#}")));
                report.complete = false;
            }
        }
    }

    Ok(report)
}

/// Hash helper shared with the transfer layer.
pub fn sha256_file(path: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    let mut file = std::fs::File::open(path)?;
    std::io::copy(&mut file, &mut hasher)?;
    Ok(format!("{:x}", hasher.finalize()))
}

/// Next free `<stem> (n)<ext>` beside `path`, starting at `n = 1`.
///
/// Never replaces anything: every candidate name is probed with
/// `symlink_metadata` before it is returned. A lost race can still leave the
/// caller's rename failing, which is the correct outcome — it never silently
/// overwrites the file that won the race.
pub fn resolve_conflict(path: &Path) -> PathBuf {
    let parent = path.parent();
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("file");
    let extension = path.extension().and_then(|ext| ext.to_str());

    for n in 1u32..=100_000 {
        let name = match extension {
            Some(ext) if !ext.is_empty() => format!("{stem} ({n}).{ext}"),
            _ => format!("{stem} ({n})"),
        };
        let candidate = match parent {
            Some(parent) => parent.join(name),
            None => PathBuf::from(name),
        };
        if std::fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
    }

    // A hundred thousand collisions in one directory is pathological, but a
    // loop is not an acceptable answer: fall back to a unique name so the
    // restore still completes rather than spinning forever.
    let suffix = format!(".mesh-{}", uuid::Uuid::new_v4());
    match parent {
        Some(parent) => parent.join(format!("{stem}{suffix}")),
        None => PathBuf::from(format!("{stem}{suffix}")),
    }
}

/// Confirm the staged copy is exactly the file the manifest describes.
fn verify_staged(staged: &Path, entry: &RestoreEntry) -> Result<()> {
    let meta = match std::fs::symlink_metadata(staged) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            bail!("staged copy is missing: {}", staged.display())
        }
        Err(error) => return Err(error).with_context(|| format!("reading {}", staged.display())),
    };
    if !meta.is_file() {
        bail!("staged copy is not a regular file: {}", staged.display());
    }
    if meta.len() != entry.size {
        bail!(
            "staged copy is {} bytes, manifest says {}",
            meta.len(),
            entry.size
        );
    }
    let actual = sha256_file(staged).with_context(|| format!("hashing {}", staged.display()))?;
    if !actual.eq_ignore_ascii_case(&entry.sha256) {
        bail!(
            "staged copy hash {actual} does not match manifest hash {}",
            entry.sha256
        );
    }
    Ok(())
}

/// Hash of a regular file already at the destination, or `None` when absent.
/// A directory, symlink or other special file is an error: replacing it would
/// either fail halfway or write through a link we did not choose.
fn current_hash(destination: &Path) -> Result<Option<String>> {
    match std::fs::symlink_metadata(destination) {
        Ok(meta) if meta.is_file() => Ok(Some(
            sha256_file(destination)
                .with_context(|| format!("hashing {}", destination.display()))?,
        )),
        Ok(_) => bail!(
            "destination exists and is not a regular file: {}",
            destination.display()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => {
            Err(error).with_context(|| format!("reading {}", destination.display()))
        }
    }
}

/// Write `source` to `destination` atomically per file.
///
/// The bytes land in `.mesh-restore-<uuid>.tmp` in the same directory, are
/// flushed with `sync_all`, and only then renamed into place. Because Windows
/// cannot rename over an existing file, the replace cases remove the old file
/// first: that leaves a window where the name briefly does not exist, which is
/// the price of an OS that has no `renameat2(RENAME_EXCHANGE)`. A crash inside
/// that window loses the old file but never leaves a half-written one under the
/// destination name; the temp file is removed on any error path here.
fn write_atomic(destination: &Path, source: &Path, replace_existing: bool) -> Result<()> {
    let parent = destination.parent().ok_or_else(|| {
        anyhow::anyhow!("destination has no parent: {}", destination.display())
    })?;
    std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;

    let temp = parent.join(format!(".mesh-restore-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| -> Result<()> {
        let mut input =
            std::fs::File::open(source).with_context(|| format!("reading {}", source.display()))?;
        let mut output = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .with_context(|| format!("creating {}", temp.display()))?;
        std::io::copy(&mut input, &mut output)
            .with_context(|| format!("writing {}", temp.display()))?;
        output
            .sync_all()
            .with_context(|| format!("flushing {}", temp.display()))?;
        drop(output);

        if replace_existing && std::fs::symlink_metadata(destination).is_ok() {
            std::fs::remove_file(destination)
                .with_context(|| format!("replacing {}", destination.display()))?;
        }
        std::fs::rename(&temp, destination).with_context(|| {
            format!(
                "moving {} into {}",
                temp.display(),
                destination.display()
            )
        })?;

        // Best effort: make the rename itself durable where the platform
        // supports syncing a directory handle.
        #[cfg(unix)]
        if let Ok(dir) = std::fs::File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();

    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// `/`-separated name of `path` under `root`, when it is actually under it.
fn relative_name(root: &Path, path: &Path) -> Option<String> {
    let stripped = path.strip_prefix(root).ok()?;
    let mut parts = Vec::new();
    for component in stripped.components() {
        match component {
            std::path::Component::Normal(name) => parts.push(name.to_str()?.to_string()),
            _ => return None,
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mesh-restore-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Put `bytes` into the staging tree at `relative` and return an entry that
    /// describes them with their real hash.
    fn stage(staging: &Path, relative: &str, bytes: &[u8]) -> RestoreEntry {
        let path = staging.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, bytes).unwrap();
        RestoreEntry {
            relative: relative.to_string(),
            sha256: sha256_file(&path).unwrap(),
            size: bytes.len() as u64,
            expected_existing_sha256: None,
        }
    }

    #[test]
    fn happy_path_writes_the_file_and_reports_it() {
        let staging = temp_dir("happy-stage");
        let destination = temp_dir("happy-dest");
        let entry = stage(&staging, "frames/a.txt", b"hello");

        let report = restore(&staging, &destination, &[entry], ConflictPolicy::Refuse).unwrap();

        assert!(report.complete);
        assert_eq!(report.restored, vec!["frames/a.txt"]);
        assert!(report.skipped.is_empty() && report.conflicts.is_empty() && report.failed.is_empty());
        assert_eq!(
            std::fs::read(destination.join("frames/a.txt")).unwrap(),
            b"hello"
        );

        let _ = std::fs::remove_dir_all(&staging);
        let _ = std::fs::remove_dir_all(&destination);
    }

    #[test]
    fn hash_mismatch_fails_the_entry_and_leaves_the_destination_alone() {
        let staging = temp_dir("mismatch-stage");
        let destination = temp_dir("mismatch-dest");

        // Same length, different content: the size check passes and only the
        // hash can catch it.
        let mut entry = stage(&staging, "out.txt", b"tampered");
        std::fs::write(staging.join("other"), b"original").unwrap();
        entry.sha256 = sha256_file(&staging.join("other")).unwrap();
        std::fs::write(destination.join("out.txt"), b"original").unwrap();

        let report =
            restore(&staging, &destination, &[entry], ConflictPolicy::Overwrite).unwrap();

        assert!(!report.complete);
        assert_eq!(report.failed.len(), 1);
        assert!(report.failed[0].1.contains("hash"), "{:?}", report.failed);
        assert_eq!(
            std::fs::read(destination.join("out.txt")).unwrap(),
            b"original"
        );

        let _ = std::fs::remove_dir_all(&staging);
        let _ = std::fs::remove_dir_all(&destination);
    }

    #[test]
    fn refuse_keeps_a_differing_destination_untouched() {
        let staging = temp_dir("refuse-stage");
        let destination = temp_dir("refuse-dest");
        let entry = stage(&staging, "report.md", b"incoming");
        std::fs::write(destination.join("report.md"), b"existing").unwrap();

        let report = restore(&staging, &destination, &[entry], ConflictPolicy::Refuse).unwrap();

        assert!(!report.complete);
        assert_eq!(report.conflicts, vec!["report.md"]);
        assert!(report.restored.is_empty());
        assert_eq!(
            std::fs::read(destination.join("report.md")).unwrap(),
            b"existing"
        );

        let _ = std::fs::remove_dir_all(&staging);
        let _ = std::fs::remove_dir_all(&destination);
    }

    #[test]
    fn overwrite_if_unchanged_replaces_when_the_expected_hash_matches() {
        let staging = temp_dir("oiu-match-stage");
        let destination = temp_dir("oiu-match-dest");
        std::fs::write(destination.join("data.bin"), b"old").unwrap();
        let mut entry = stage(&staging, "data.bin", b"new");
        entry.expected_existing_sha256 = Some(sha256_file(&destination.join("data.bin")).unwrap());

        let report =
            restore(&staging, &destination, &[entry], ConflictPolicy::OverwriteIfUnchanged)
                .unwrap();

        assert!(report.complete);
        assert_eq!(report.restored, vec!["data.bin"]);
        assert_eq!(std::fs::read(destination.join("data.bin")).unwrap(), b"new");

        let _ = std::fs::remove_dir_all(&staging);
        let _ = std::fs::remove_dir_all(&destination);
    }

    #[test]
    fn overwrite_if_unchanged_refuses_when_the_expected_hash_differs_or_is_absent() {
        let staging = temp_dir("oiu-diff-stage");
        let destination = temp_dir("oiu-diff-dest");
        std::fs::write(destination.join("data.bin"), b"edited by hand").unwrap();
        std::fs::write(staging.join("other"), b"something else").unwrap();
        let mut entry = stage(&staging, "data.bin", b"new");
        entry.expected_existing_sha256 = Some(sha256_file(&staging.join("other")).unwrap());

        let report =
            restore(&staging, &destination, &[entry], ConflictPolicy::OverwriteIfUnchanged)
                .unwrap();
        assert!(!report.complete);
        assert_eq!(report.conflicts, vec!["data.bin"]);
        assert_eq!(
            std::fs::read(destination.join("data.bin")).unwrap(),
            b"edited by hand"
        );

        // None must not be read as "no expectation, so replace freely".
        let mut unknown = stage(&staging, "data.bin", b"new");
        unknown.expected_existing_sha256 = None;
        let report =
            restore(&staging, &destination, &[unknown], ConflictPolicy::OverwriteIfUnchanged)
                .unwrap();
        assert_eq!(report.conflicts, vec!["data.bin"]);
        assert_eq!(
            std::fs::read(destination.join("data.bin")).unwrap(),
            b"edited by hand"
        );

        let _ = std::fs::remove_dir_all(&staging);
        let _ = std::fs::remove_dir_all(&destination);
    }

    #[test]
    fn rename_writes_beside_the_existing_file() {
        let staging = temp_dir("rename-stage");
        let destination = temp_dir("rename-dest");
        let entry = stage(&staging, "name.txt", b"incoming");
        std::fs::write(destination.join("name.txt"), b"existing").unwrap();

        let report = restore(&staging, &destination, &[entry], ConflictPolicy::Rename).unwrap();

        assert!(report.complete);
        assert_eq!(report.restored, vec!["name (1).txt"]);
        assert_eq!(
            std::fs::read(destination.join("name.txt")).unwrap(),
            b"existing"
        );
        assert_eq!(
            std::fs::read(destination.join("name (1).txt")).unwrap(),
            b"incoming"
        );

        let _ = std::fs::remove_dir_all(&staging);
        let _ = std::fs::remove_dir_all(&destination);
    }

    #[test]
    fn traversal_entry_fails_before_anything_is_written() {
        let staging = temp_dir("traversal-stage");
        let destination = temp_dir("traversal-dest");
        let good = stage(&staging, "good.txt", b"good");
        let mut entries = vec![good];
        entries.push(RestoreEntry {
            relative: "../escape.txt".to_string(),
            sha256: sha256_file(&staging.join("good.txt")).unwrap(),
            size: 4,
            expected_existing_sha256: None,
        });

        let error = restore(&staging, &destination, &entries, ConflictPolicy::Refuse).unwrap_err();
        assert!(error.to_string().contains("../escape.txt"), "{error}");

        // Fail closed: the valid entry was not written either.
        assert_eq!(std::fs::read_dir(&destination).unwrap().count(), 0);

        let _ = std::fs::remove_dir_all(&staging);
        let _ = std::fs::remove_dir_all(&destination);
    }

    #[test]
    fn a_second_run_is_idempotent_and_reports_skipped() {
        let staging = temp_dir("idem-stage");
        let destination = temp_dir("idem-dest");
        let entry = stage(&staging, "same.txt", b"stable");

        let first = restore(
            &staging,
            &destination,
            std::slice::from_ref(&entry),
            ConflictPolicy::Refuse,
        )
        .unwrap();
        assert_eq!(first.restored, vec!["same.txt"]);

        let second =
            restore(&staging, &destination, &[entry], ConflictPolicy::Refuse).unwrap();
        assert!(second.complete);
        assert!(second.restored.is_empty());
        assert_eq!(second.skipped, vec!["same.txt"]);
        assert_eq!(
            std::fs::read(destination.join("same.txt")).unwrap(),
            b"stable"
        );

        let _ = std::fs::remove_dir_all(&staging);
        let _ = std::fs::remove_dir_all(&destination);
    }

    #[test]
    fn resolve_conflict_counts_up_to_the_first_free_name() {
        let dir = temp_dir("conflict-name");
        let original = dir.join("clip.mov");
        std::fs::write(&original, b"a").unwrap();

        assert_eq!(resolve_conflict(&original), dir.join("clip (1).mov"));
        std::fs::write(dir.join("clip (1).mov"), b"b").unwrap();
        assert_eq!(resolve_conflict(&original), dir.join("clip (2).mov"));
        std::fs::write(dir.join("clip (2).mov"), b"c").unwrap();
        assert_eq!(resolve_conflict(&original), dir.join("clip (3).mov"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
