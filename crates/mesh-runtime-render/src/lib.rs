//! Rendering execution adapter for mesh-runtime.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Instant;
use thiserror::Error;
use tokio::process::Command;

#[derive(Debug, Error)]
pub enum RenderError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("command failed: {0}")]
    CommandFailed(String),
    #[error("invalid frame range: {0}")]
    InvalidRange(String),
}

fn default_output_glob() -> String {
    "*.png".to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameRange {
    pub start: u64,
    pub end: u64, // inclusive
}

impl FrameRange {
    pub fn new(start: u64, end: u64) -> Result<Self, RenderError> {
        if start > end {
            return Err(RenderError::InvalidRange(format!(
                "start {start} > end {end}"
            )));
        }
        Ok(Self { start, end })
    }

    pub fn count(&self) -> u64 {
        self.end - self.start + 1
    }

    /// Split this range into `n` contiguous chunks (best-effort even distribution).
    pub fn partition(&self, n: usize) -> Vec<FrameRange> {
        if n == 0 {
            return vec![];
        }
        let total = self.count();
        let base = total / n as u64;
        let rem = total % n as u64;
        let mut out = Vec::with_capacity(n);
        let mut cur = self.start;
        for i in 0..n {
            let size = base + if (i as u64) < rem { 1 } else { 0 };
            if size == 0 {
                // skip empty trailing chunks
                if cur > self.end {
                    break;
                }
                // ensure at least one frame if available
            }
            let end = cur + size.saturating_sub(1);
            if cur > self.end {
                break;
            }
            let end = end.min(self.end);
            out.push(FrameRange { start: cur, end });
            cur = end + 1;
            if cur > self.end {
                break;
            }
        }
        out
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderJob {
    /// Glob (relative to the render directory) used to count produced files.
    #[serde(default = "default_output_glob")]
    pub output_glob: String,
    pub job_id: String,
    pub frame_range: FrameRange,
    pub output_path: PathBuf,
    pub render_engine: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderResult {
    pub frames_rendered: u64,
    pub output_files: Vec<PathBuf>,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderEngine {
    Ffmpeg,
    Blender,
    Custom,
}

impl RenderEngine {
    pub fn as_str(&self) -> &'static str {
        match self {
            RenderEngine::Ffmpeg => "ffmpeg",
            RenderEngine::Blender => "blender",
            RenderEngine::Custom => "custom",
        }
    }
}

pub struct RenderExecutor;

impl RenderExecutor {
    /// Execute a render command. `program` is the executable (e.g. "ffmpeg"),
    /// `args` are CLI arguments. Returns a RenderResult.
    pub async fn execute(
        job: &RenderJob,
        program: &str,
        args: &[String],
    ) -> Result<RenderResult, RenderError> {
        Self::execute_in(job, program, args, None, None).await
    }

    /// Execute a render command inside `cwd` and count the frames it actually
    /// wrote.
    ///
    /// A renderer's exit status is not evidence that frames exist: Blender
    /// exits 0 after rendering nothing when the frame range is empty or the
    /// output path is wrong. So `frames_rendered` is the number of files that
    /// match `output_glob` under `cwd`, never `job.frame_range.count()`.
    pub async fn execute_in(
        job: &RenderJob,
        program: &str,
        args: &[String],
        cwd: Option<&std::path::Path>,
        output_glob: Option<&str>,
    ) -> Result<RenderResult, RenderError> {
        let start = Instant::now();
        tracing::info!(
            job_id = %job.job_id,
            engine = %job.render_engine,
            program = %program,
            "starting render"
        );

        let mut cmd = Command::new(program);
        cmd.args(args);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        cmd.stdin(std::process::Stdio::null());
        cmd.kill_on_drop(true);

        let output = cmd.output().await?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).to_string();
            let detail = stderr
                .lines()
                .rev()
                .find(|line| !line.trim().is_empty())
                .unwrap_or("no stderr")
                .trim()
                .to_string();
            return Err(RenderError::CommandFailed(format!(
                "{program} exited with {:?}: {detail}",
                output.status.code()
            )));
        }

        let base = cwd
            .map(|d| d.to_path_buf())
            .unwrap_or_else(|| job.output_path.clone());
        let glob = output_glob.unwrap_or(&job.output_glob);
        let mut output_files = Vec::new();
        collect_matches(&base, &base, glob, &mut output_files);
        output_files.sort();

        Ok(RenderResult {
            frames_rendered: output_files.len() as u64,
            output_files,
            duration_ms: start.elapsed().as_millis() as u64,
        })
    }

    /// Convenience: run ffmpeg with given args.
    pub async fn ffmpeg(job: &RenderJob, args: &[String]) -> Result<RenderResult, RenderError> {
        Self::execute(job, "ffmpeg", args).await
    }

    /// Convenience: run blender with given args.
    pub async fn blender(job: &RenderJob, args: &[String]) -> Result<RenderResult, RenderError> {
        Self::execute(job, "blender", args).await
    }
}

fn collect_matches(root: &std::path::Path, dir: &std::path::Path, glob: &str, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            collect_matches(root, &path, glob, out);
        } else if meta.is_file() {
            let Ok(rel) = path.strip_prefix(root) else { continue };
            let rel = rel.to_string_lossy().replace('\\', "/");
            if glob_matches(glob, &rel) {
                out.push(path);
            }
        }
    }
}

/// `*` and `?` stay inside one path segment; `**` crosses segments.
fn glob_matches(pattern: &str, path: &str) -> bool {
    fn segments(pat: &[&str], parts: &[&str]) -> bool {
        match pat.split_first() {
            None => parts.is_empty(),
            Some((&"**", rest)) => (0..=parts.len()).any(|skip| segments(rest, &parts[skip..])),
            Some((segment, rest)) => match parts.split_first() {
                Some((part, tail)) => one(segment.as_bytes(), part.as_bytes()) && segments(rest, tail),
                None => false,
            },
        }
    }
    fn one(p: &[u8], t: &[u8]) -> bool {
        match p.split_first() {
            None => t.is_empty(),
            Some((&b'*', rest)) => (0..=t.len()).any(|skip| one(rest, &t[skip..])),
            Some((&b'?', rest)) => !t.is_empty() && one(rest, &t[1..]),
            Some((&c, rest)) => t.first() == Some(&c) && one(rest, &t[1..]),
        }
    }
    let pattern = pattern.replace('\\', "/");
    let path = path.replace('\\', "/");
    let pat: Vec<&str> = pattern.split('/').collect();
    let parts: Vec<&str> = path.split('/').collect();
    segments(&pat, &parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_range_count() {
        let r = FrameRange::new(1, 10).unwrap();
        assert_eq!(r.count(), 10);
    }

    #[test]
    fn frame_range_invalid() {
        assert!(FrameRange::new(5, 3).is_err());
    }

    #[test]
    fn partition_even() {
        let r = FrameRange::new(1, 10).unwrap();
        let parts = r.partition(2);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0], FrameRange { start: 1, end: 5 });
        assert_eq!(parts[1], FrameRange { start: 6, end: 10 });
    }

    #[test]
    fn partition_uneven() {
        let r = FrameRange::new(1, 10).unwrap();
        let parts = r.partition(3);
        assert_eq!(parts.len(), 3);
        // total 10 frames
        let total: u64 = parts.iter().map(|p| p.count()).sum();
        assert_eq!(total, 10);
    }

    #[test]
    fn partition_more_than_frames() {
        let r = FrameRange::new(1, 3).unwrap();
        let parts = r.partition(5);
        // should not produce empty trailing chunks beyond available
        let total: u64 = parts.iter().map(|p| p.count()).sum();
        assert_eq!(total, 3);
    }

    #[tokio::test]
    async fn frames_are_counted_from_disk() {
        let dir = std::env::temp_dir().join(format!("mesh-render-count-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("frames")).unwrap();
        // Three frames on disk, four frames asked for: the executor must report
        // what exists, because that is what a downstream merge can use.
        for i in 1..=3 {
            std::fs::write(dir.join(format!("frames/frame_{i}.png")), b"x").unwrap();
        }

        let job = RenderJob {
            output_glob: "frames/*.png".into(),
            job_id: "j1".into(),
            frame_range: FrameRange::new(1, 4).unwrap(),
            output_path: dir.clone(),
            render_engine: "custom".into(),
        };

        #[cfg(target_os = "windows")]
        let (prog, args) = ("cmd", vec!["/C".to_string(), "exit".to_string(), "0".to_string()]);
        #[cfg(not(target_os = "windows"))]
        let (prog, args) = ("true", vec![]);

        let res = RenderExecutor::execute(&job, prog, &args).await.unwrap();
        assert_eq!(res.frames_rendered, 3);
        assert_eq!(res.output_files.len(), 3);

        let _ = std::fs::remove_dir_all(&dir);
    }
    #[tokio::test]
    async fn execute_failure() {
        let job = RenderJob {
            output_glob: "*.png".into(),
            job_id: "j2".into(),
            frame_range: FrameRange::new(0, 0).unwrap(),
            output_path: std::env::temp_dir().join("nope.txt"),
            render_engine: "custom".into(),
        };
        #[cfg(target_os = "windows")]
        let (prog, args) = ("cmd", vec!["/C".to_string(), "exit".to_string(), "1".to_string()]);
        #[cfg(not(target_os = "windows"))]
        let (prog, args) = ("false", vec![]);

        let res = RenderExecutor::execute(&job, prog, &args).await;
        assert!(res.is_err());
    }
}
