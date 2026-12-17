//! Workspace capture: what a workload reads, what it produced, and how those
//! files are named so they never collide with another device's paths.
//!
//! Owned by the restore/workspace workstream.
//!
//! Two things make this layer trustworthy:
//!
//! * identity is content-based (`sha256`), never timestamp-based, so a file that
//!   was rewritten with the same bytes is genuinely unchanged;
//! * capture is fail-closed: an over-budget workspace returns an error instead
//!   of quietly sending a subset of the tree.
//!
//! Paths that cross the wire are always `/`-separated and workspace-relative.
//! [`safe_relative`] rejects anything that could escape a destination and
//! [`resolve_within`] additionally checks the resolved parent, so a restore
//! cannot be talked into writing outside the directory it was given.

use anyhow::{bail, Context, Result};
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

/// A file identity that is content-based, not timestamp-based. `size` and
/// `modified_ms` are hints for fast filtering; `sha256` is the identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceFile {
    pub relative: String,
    pub size: u64,
    pub sha256: String,
    pub modified_ms: i64,
}

#[derive(Debug, Clone)]
pub struct CaptureOptions {
    pub root: PathBuf,
    /// Globs (workspace-relative) that must match. Empty means "everything not
    /// excluded". A pattern without a `/` matches at any depth, the way an
    /// ignore rule does.
    pub include: Vec<String>,
    /// Globs (workspace-relative) removed from the capture. A pattern that
    /// names a directory also removes everything under it.
    pub exclude: Vec<String>,
    /// Hard cap; capture fails rather than silently truncating.
    pub max_bytes: u64,
    /// Absolute prefixes never walked, even when they live under `root`.
    ///
    /// The agent's own data directory (`<data_dir>`) usually sits inside the
    /// workspace it captures; sending its journals and staging directory to
    /// another origin would be both noise and a leak. Prefixes are compared
    /// lexically and, when they exist, through their canonical form, so a
    /// prefix written with a different spelling still matches.
    ///
    /// Use `..CaptureOptions::default()` to leave it empty.
    pub skip_absolute_prefixes: Vec<PathBuf>,
}

impl Default for CaptureOptions {
    /// A default is only a starting point: `root` is empty and must be set by
    /// the caller. `max_bytes` defaults to "no practical cap" (`u64::MAX`) so
    /// that a partially-built options value cannot accidentally reject every
    /// capture; real callers set the configured budget explicitly.
    fn default() -> Self {
        Self {
            root: PathBuf::new(),
            include: Vec::new(),
            exclude: Vec::new(),
            max_bytes: u64::MAX,
            skip_absolute_prefixes: Vec::new(),
        }
    }
}

/// Exclusion rules declared by `.meshignore` at the workspace root.
///
/// Blank lines and `#` comments are dropped; every other line is returned
/// verbatim (trimmed) so the caller can see what the file actually said.
/// Lines that are not valid UTF-8 are skipped rather than failing the capture:
/// a stray byte in an ignore file must not make the workspace uncapturable.
pub fn load_ignore(root: &Path) -> Vec<String> {
    let path = root.join(".meshignore");
    let raw = match std::fs::read(&path) {
        Ok(raw) => raw,
        Err(_) => return Vec::new(),
    };

    let mut rules = Vec::new();
    for line in raw.split(|byte| *byte == b'\n') {
        let Ok(text) = std::str::from_utf8(line) else {
            continue;
        };
        let text = text.trim_end_matches('\r').trim();
        if text.is_empty() || text.starts_with('#') {
            continue;
        }
        rules.push(text.to_string());
    }
    rules
}

/// Capture the current workspace as a deterministic list of file identities.
///
/// Ordering is by relative path, so two calls over an unchanged tree produce
/// identical vectors (and therefore identical manifests).
pub fn snapshot(options: &CaptureOptions) -> Result<Vec<WorkspaceFile>> {
    let root = options.root.as_path();
    let meta = std::fs::metadata(root)
        .with_context(|| format!("reading workspace root {}", root.display()))?;
    if !meta.is_dir() {
        bail!("workspace root is not a directory: {}", root.display());
    }

    let ignore = IgnoreSet::parse(&load_ignore(root));
    let include: Vec<String> = options.include.iter().map(|p| normalize_pattern(p)).collect();
    let exclude: Vec<String> = options.exclude.iter().map(|p| normalize_pattern(p)).collect();
    let skip: Vec<(PathBuf, PathBuf)> = options
        .skip_absolute_prefixes
        .iter()
        .map(|prefix| (prefix.clone(), canonical_ish(prefix)))
        .collect();

    let mut scan = Scan {
        root,
        root_canonical: canonical_ish(root),
        skip: &skip,
        ignore: &ignore,
        include: &include,
        exclude: &exclude,
        found: Vec::new(),
    };
    scan.walk(root)?;

    let mut files = scan.found;
    files.sort_by(|a, b| a.relative.cmp(&b.relative));

    let total = files
        .iter()
        .fold(0u64, |sum, file| sum.saturating_add(file.size));
    if total > options.max_bytes {
        bail!(
            "workspace {} would capture {} bytes, over the {} byte cap",
            root.display(),
            total,
            options.max_bytes
        );
    }

    Ok(files)
}

/// Files present after the run that were added or changed relative to `before`.
pub fn changed(before: &[WorkspaceFile], after: &[WorkspaceFile]) -> Vec<WorkspaceFile> {
    after
        .iter()
        .filter(|now| {
            !before
                .iter()
                .any(|old| old.relative == now.relative && old.sha256 == now.sha256)
        })
        .cloned()
        .collect()
}

/// Reject absolute paths, drive letters, `..` and symlink escapes.
pub fn safe_relative(name: &str) -> Result<PathBuf> {
    if name.is_empty() {
        bail!("workspace path is empty");
    }
    if name.contains('\0') {
        bail!("workspace path contains a NUL byte");
    }
    // Checked before the separator rewrite: `\\server\share` would otherwise
    // become `//server/share`, which some platforms treat as a rooted path.
    if name.starts_with("\\\\") || name.starts_with("//") {
        bail!("workspace path must not be a UNC path: {name}");
    }

    let normalised = name.replace('\\', "/");
    if normalised.starts_with('/') {
        bail!("workspace path must be relative: {name}");
    }
    let bytes = normalised.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' {
        // `C:\x` is absolute; `C:x` is drive-relative. Neither is a workspace
        // name, and both mean different things on different machines.
        bail!("workspace path must not carry a drive letter: {name}");
    }

    let path = Path::new(&normalised);
    if path.is_absolute() {
        bail!("workspace path must be relative: {name}");
    }
    // `Path::components` drops interior `.` segments, so the textual check has
    // to happen first: `a/./b` must be rejected, not silently normalised into
    // a name the manifest never mentioned.
    for segment in normalised.split('/') {
        if segment == "." || segment == ".." {
            bail!("workspace path must not contain `.` or `..`: {name}");
        }
    }
    for component in path.components() {
        if !matches!(component, Component::Normal(_)) {
            bail!("workspace path must not contain `.` or `..`: {name}");
        }
    }

    Ok(PathBuf::from(normalised))
}

/// Join `relative` onto `root` and verify the result stays inside `root`.
///
/// The final file does not have to exist: the nearest existing ancestor is
/// canonicalised (so a symlinked directory cannot be used to escape) and the
/// not-yet-created remainder is appended verbatim. The returned path is the
/// lexical join, not the canonical one, so callers write through the names the
/// operator actually used.
pub fn resolve_within(root: &Path, relative: &str) -> Result<PathBuf> {
    let rel = safe_relative(relative)?;
    let candidate = root.join(&rel);

    let root_canonical = canonical_ish(root);
    let parent = candidate.parent().ok_or_else(|| {
        anyhow::anyhow!(
            "workspace path {relative} has no parent under {}",
            root.display()
        )
    })?;
    let parent_canonical = canonical_ish(parent);

    if !parent_canonical.starts_with(&root_canonical) {
        bail!(
            "workspace path {relative} escapes {} (resolves to {})",
            root.display(),
            parent_canonical.display()
        );
    }

    Ok(candidate)
}

/// Walk one level and descend, collecting regular files only.
struct Scan<'a> {
    root: &'a Path,
    /// Canonical spelling of `root`, used to compare canonical skip prefixes.
    root_canonical: PathBuf,
    /// `(as written, canonical)` pairs for [`CaptureOptions::skip_absolute_prefixes`].
    skip: &'a [(PathBuf, PathBuf)],
    ignore: &'a IgnoreSet,
    include: &'a [String],
    exclude: &'a [String],
    found: Vec<WorkspaceFile>,
}

impl Scan<'_> {
    fn walk(&mut self, dir: &Path) -> Result<()> {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if dir == self.root => {
                return Err(error).with_context(|| format!("reading workspace root {}", dir.display()))
            }
            Err(error) => {
                // An unreadable subdirectory is reported and skipped, not fatal:
                // it is a normal thing on a machine with restricted folders, and
                // the cap check still runs over whatever is readable.
                tracing::warn!(path = %dir.display(), error = %error, "skipping unreadable directory");
                return Ok(());
            }
        };

        for entry in entries.flatten() {
            let path = entry.path();
            // `DirEntry::metadata` does not follow symlinks, which is exactly
            // what we need: a link is neither hashed nor descended into.
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            let Ok(stripped) = path.strip_prefix(self.root) else {
                continue;
            };
            let Some(relative) = relative_name(stripped) else {
                // Non-UTF-8 names cannot be expressed in a manifest, so they
                // are skipped rather than mangled into a different name.
                tracing::warn!(path = %path.display(), "skipping non-UTF-8 workspace path");
                continue;
            };
            if relative.is_empty() || self.skipped(&path, &relative) {
                continue;
            }

            if meta.is_dir() {
                self.walk(&path)?;
                continue;
            }
            if !meta.is_file() || !self.included(&relative) {
                continue;
            }

            let sha256 = crate::restore::sha256_file(&path)
                .with_context(|| format!("hashing {}", path.display()))?;
            self.found.push(WorkspaceFile {
                relative,
                size: meta.len(),
                sha256,
                modified_ms: modified_ms(&meta),
            });
        }

        Ok(())
    }

    /// True when the entry (or one of its ancestors) matches an exclude glob,
    /// or when an include list exists and this file matches none of it.
    fn included(&self, relative: &str) -> bool {
        if self.ignore.is_ignored(relative) {
            return false;
        }
        if self.exclude.iter().any(|glob| path_matches(glob, relative)) {
            return false;
        }
        if self.include.is_empty() {
            return true;
        }
        self.include.iter().any(|glob| path_matches(glob, relative))
    }

    /// True when the path sits under one of the caller-declared roots (the
    /// agent's own data directory, typically).
    fn skipped(&self, path: &Path, relative: &str) -> bool {
        if self.skip.is_empty() {
            return false;
        }
        let canonical = self.root_canonical.join(relative);
        self.skip.iter().any(|(as_written, canonical_prefix)| {
            path.starts_with(as_written)
                || (!canonical_prefix.as_os_str().is_empty()
                    && canonical.starts_with(canonical_prefix))
        })
    }
}

/// One parsed `.meshignore` rule.
struct IgnoreRule {
    pattern: String,
    negated: bool,
    /// A trailing `/` restricts the rule to directories.
    dir_only: bool,
}

impl IgnoreRule {
    fn matches(&self, relative: &str) -> bool {
        let parts: Vec<&str> = relative.split('/').filter(|part| !part.is_empty()).collect();
        if parts.is_empty() {
            return false;
        }

        // A pattern without a separator matches any component: gitignore-style
        // "plain name at any depth". `target/` therefore removes `target/` and
        // everything below it.
        if !self.pattern.contains('/') {
            let limit = if self.dir_only {
                parts.len().saturating_sub(1)
            } else {
                parts.len()
            };
            return parts[..limit]
                .iter()
                .any(|part| segment_match(&self.pattern, part));
        }

        if !self.dir_only && glob_match(&self.pattern, relative) {
            return true;
        }

        // A rule that names a directory removes its contents. Test every
        // ancestor prefix, never the file's own path, so `build/out/` does not
        // match a regular file literally called `build/out`.
        let mut prefix = String::new();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            if glob_match(&self.pattern, &prefix) {
                return true;
            }
        }
        false
    }
}

/// Parsed ignore rules. Later rules win, so `!keep.log` after `*.log` restores
/// the file.
struct IgnoreSet {
    rules: Vec<IgnoreRule>,
}

impl IgnoreSet {
    fn parse(lines: &[String]) -> Self {
        let mut rules = Vec::new();
        for raw in lines {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (negated, body) = match line.strip_prefix('!') {
                Some(rest) => (true, rest.trim()),
                None => (false, line),
            };
            let mut body = body.replace('\\', "/");
            while let Some(rest) = body.strip_prefix("./") {
                body = rest.to_string();
            }
            // The trailing separator carries meaning here (directory-only), so
            // it is read before the pattern is normalised away.
            let dir_only = body.ends_with('/');
            let pattern = body.trim_end_matches('/').trim_start_matches('/');
            if pattern.is_empty() {
                continue;
            }
            let pattern = pattern.to_string();
            rules.push(IgnoreRule {
                pattern,
                negated,
                dir_only,
            });
        }
        Self { rules }
    }

    fn is_ignored(&self, relative: &str) -> bool {
        let mut ignored = false;
        for rule in &self.rules {
            if rule.matches(relative) {
                ignored = !rule.negated;
            }
        }
        ignored
    }
}

/// Normalise a user-supplied glob: one separator, no `./`, no leading or
/// trailing slash. The trailing slash of a directory rule is handled by the
/// ignore parser, not here.
fn normalize_pattern(pattern: &str) -> String {
    let mut normalised = pattern.trim().replace('\\', "/");
    while let Some(rest) = normalised.strip_prefix("./") {
        normalised = rest.to_string();
    }
    normalised
        .trim_start_matches('/')
        .trim_end_matches('/')
        .to_string()
}

/// Does `relative` match `glob`, either as a whole path or through one of its
/// directory prefixes? A pattern without `/` also matches a bare file name at
/// any depth.
fn path_matches(glob: &str, relative: &str) -> bool {
    if glob.is_empty() || relative.is_empty() {
        return false;
    }
    if glob_match(glob, relative) {
        return true;
    }
    if !glob.contains('/') {
        return relative
            .split('/')
            .any(|part| segment_match(glob, part));
    }

    let parts: Vec<&str> = relative.split('/').filter(|part| !part.is_empty()).collect();
    let mut prefix = String::new();
    for part in parts.iter().take(parts.len().saturating_sub(1)) {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(part);
        if glob_match(glob, &prefix) {
            return true;
        }
    }
    false
}

/// Match a relative path against a small glob: `*` and `?` stay inside one
/// path segment, `**` crosses segments. Same conventions as the transfer layer,
/// without pulling a dependency in for it.
fn glob_match(pattern: &str, path: &str) -> bool {
    let pat: Vec<&str> = pattern.split('/').collect();
    let parts: Vec<&str> = path.split('/').collect();
    match_segments(&pat, &parts)
}

fn match_segments(pat: &[&str], parts: &[&str]) -> bool {
    match pat.split_first() {
        None => parts.is_empty(),
        Some((&"**", rest)) => (0..=parts.len()).any(|skip| match_segments(rest, &parts[skip..])),
        Some((segment, rest)) => match parts.split_first() {
            Some((part, tail)) => segment_match(segment, part) && match_segments(rest, tail),
            None => false,
        },
    }
}

fn segment_match(pattern: &str, text: &str) -> bool {
    fn go(p: &[u8], t: &[u8]) -> bool {
        match p.split_first() {
            None => t.is_empty(),
            Some((&b'*', rest)) => (0..=t.len()).any(|skip| go(rest, &t[skip..])),
            Some((&b'?', rest)) => !t.is_empty() && go(rest, &t[1..]),
            Some((&byte, rest)) => t.first() == Some(&byte) && go(rest, &t[1..]),
        }
    }
    go(pattern.as_bytes(), text.as_bytes())
}

/// `/`-separated article name for a path relative to the workspace root, or
/// `None` when a component is not valid UTF-8.
fn relative_name(path: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(name) => parts.push(name.to_str()?.to_string()),
            Component::CurDir => {}
            _ => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

/// Unix milliseconds, or `0` when the platform cannot tell us. Never panics on
/// a clock before the epoch.
fn modified_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

/// Canonicalise the longest existing ancestor and append the rest verbatim.
///
/// `fs::canonicalize` requires the whole path to exist; restore needs a check
/// for destinations that do not exist yet, so the tail is re-attached after the
/// existing part has been resolved through any symlinks.
fn canonical_ish(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };

    let mut current = absolute;
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(canonical) = std::fs::canonicalize(&current) {
            let mut out = canonical;
            for part in tail.iter().rev() {
                out.push(part);
            }
            return out;
        }
        let (Some(parent), Some(name)) = (current.parent(), current.file_name()) else {
            return path.to_path_buf();
        };
        tail.push(name.to_os_string());
        let parent = parent.to_path_buf();
        current = parent;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_workspace(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mesh-workspace-{tag}-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn options(root: &Path) -> CaptureOptions {
        CaptureOptions {
            root: root.to_path_buf(),
            ..CaptureOptions::default()
        }
    }

    fn names(files: &[WorkspaceFile]) -> Vec<String> {
        files.iter().map(|file| file.relative.clone()).collect()
    }

    #[test]
    fn safe_relative_rejects_every_escape_shape() {
        for bad in [
            "/etc/passwd",
            "C:\\Windows\\system32",
            "C:/Windows/system32",
            "..\\escape",
            "../escape",
            "a/../../b",
            "\\\\server\\share\\file",
            "//server/share/file",
            "./a",
            "a/./b",
            ".",
            "",
        ] {
            assert!(safe_relative(bad).is_err(), "expected rejection of {bad:?}");
        }

        assert_eq!(
            safe_relative("frames/frame_0001.png").unwrap(),
            PathBuf::from("frames/frame_0001.png")
        );
        assert_eq!(
            safe_relative("frames\\frame_0001.png").unwrap(),
            PathBuf::from("frames/frame_0001.png")
        );
        // A literal NUL cannot be part of a real path on any supported OS.
        assert!(safe_relative("a\0b").is_err());
    }

    #[test]
    fn resolve_within_keeps_nested_paths_inside_and_rejects_dotdot() {
        let root = temp_workspace("resolve");
        let inside = resolve_within(&root, "a/b/c.txt").unwrap();
        assert!(inside.starts_with(&root));
        assert_eq!(inside, root.join("a").join("b").join("c.txt"));

        assert!(resolve_within(&root, "../escape.txt").is_err());
        assert!(resolve_within(&root, "a/../../b").is_err());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn meshignore_excludes_reincludes_and_handles_directories() {
        let root = temp_workspace("ignore");
        std::fs::write(
            root.join(".meshignore"),
            "*.log\n!keep.log\ntarget/\n**/tmp/**\n",
        )
        .unwrap();
        std::fs::write(root.join("debug.log"), b"drop").unwrap();
        std::fs::write(root.join("keep.log"), b"keep").unwrap();
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::write(root.join("target/artifact.bin"), b"drop").unwrap();
        std::fs::create_dir_all(root.join("deep/tmp")).unwrap();
        std::fs::write(root.join("deep/tmp/scratch.txt"), b"drop").unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/main.rs"), b"fn main() {}").unwrap();

        let captured = snapshot(&options(&root)).unwrap();
        assert_eq!(names(&captured), vec![".meshignore", "keep.log", "src/main.rs"]);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn include_globs_narrow_the_capture() {
        let root = temp_workspace("include");
        std::fs::create_dir_all(root.join("frames")).unwrap();
        std::fs::write(root.join("frames/a.png"), b"png").unwrap();
        std::fs::write(root.join("frames/a.txt"), b"txt").unwrap();
        std::fs::write(root.join("notes.md"), b"md").unwrap();

        let mut opts = options(&root);
        opts.include = vec!["frames/*.png".to_string()];
        assert_eq!(names(&snapshot(&opts).unwrap()), vec!["frames/a.png"]);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn snapshot_is_sorted_and_deterministic() {
        let root = temp_workspace("sorted");
        std::fs::write(root.join("zeta.txt"), b"z").unwrap();
        std::fs::create_dir_all(root.join("alpha")).unwrap();
        std::fs::write(root.join("alpha/b.txt"), b"b").unwrap();
        std::fs::write(root.join("alpha/a.txt"), b"a").unwrap();

        let first = snapshot(&options(&root)).unwrap();
        let second = snapshot(&options(&root)).unwrap();
        assert_eq!(first, second);
        assert_eq!(names(&first), vec!["alpha/a.txt", "alpha/b.txt", "zeta.txt"]);

        let mut sorted = first.clone();
        sorted.sort_by(|a, b| a.relative.cmp(&b.relative));
        assert_eq!(first, sorted);

        // Hashes are real content hashes, not placeholders.
        assert_eq!(first[0].sha256.len(), 64);
        assert_eq!(first[0].size, 1);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn snapshot_over_the_byte_cap_fails_and_names_the_numbers() {
        let root = temp_workspace("cap");
        std::fs::write(root.join("a.bin"), vec![7u8; 100]).unwrap();
        std::fs::write(root.join("b.bin"), vec![7u8; 100]).unwrap();

        let mut opts = options(&root);
        opts.max_bytes = 50;
        let error = snapshot(&opts).unwrap_err().to_string();
        assert!(error.contains("200"), "{error}");
        assert!(error.contains("50"), "{error}");

        // Raising the cap over the actual total succeeds, so the error was the
        // cap and not a broken walk.
        opts.max_bytes = 200;
        assert_eq!(snapshot(&opts).unwrap().len(), 2);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn changed_reports_added_and_modified_but_not_untouched() {
        let root = temp_workspace("changed");
        std::fs::write(root.join("a.txt"), b"one").unwrap();
        std::fs::write(root.join("b.txt"), b"two").unwrap();
        let before = snapshot(&options(&root)).unwrap();

        std::fs::write(root.join("a.txt"), b"one changed").unwrap();
        std::fs::write(root.join("c.txt"), b"three").unwrap();
        let after = snapshot(&options(&root)).unwrap();

        assert_eq!(names(&changed(&before, &after)), vec!["a.txt", "c.txt"]);
        assert!(changed(&after, &after).is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn skipped_absolute_prefixes_never_enter_the_snapshot() {
        let root = temp_workspace("skip");
        let data_dir = root.join(".mesh-data");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::write(data_dir.join("journal.log"), b"secret").unwrap();
        std::fs::write(root.join("work.txt"), b"work").unwrap();

        let mut opts = options(&root);
        opts.skip_absolute_prefixes = vec![data_dir.clone()];
        assert_eq!(names(&snapshot(&opts).unwrap()), vec!["work.txt"]);

        // Without the prefix the data directory is visible, proving the skip
        // is what removed it.
        assert_eq!(snapshot(&options(&root)).unwrap().len(), 2);

        let _ = std::fs::remove_dir_all(&root);
    }
}
