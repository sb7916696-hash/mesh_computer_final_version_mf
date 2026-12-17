//! Worker executor pipeline (`WorkerExecutor`):
//! 1. Verify capability token & fencing token
//! 2. Validate Phase 8 experimental PV-Full opt-in (off by default, never on protected/system/anti-cheat)
//! 3. Create isolated sandbox jail & Job Object
//! 4. Materialize CAS input tree (and optional tool closure)
//! 5. Rewrite command via PV-Lite path mapping
//! 6. Execute inside sandboxed Job Object with timeout & stdout/stderr streaming
//! 7. Capture outputs (`Declared` or `CaptureWrites`), upload to CAS, return `TaskResult` + fencing token

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use mesh_types::v2::{DigestHex, OutputMode, PathMapRule, TaskSpec};
use mesh_types::{NodeId, TaskId};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use crate::pv_lite::{
    build_path_map, capture_snapshot, capture_writes, check_sensitive_path, rewrite_command,
    validate_relative_output_path,
};
use crate::sandbox::{SandboxContext, SandboxPolicy};
use crate::ExecError;

/// Phase 8 experimental PV-Full hook configuration (OFF by default).
///
/// Must NEVER be injected into protected (PPL), anti-cheat, or system binaries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PvFullConfig {
    /// Experimental hook switch; strictly `false` by default.
    pub enabled: bool,
    /// Explicit executable names/paths permitted when `enabled == true`.
    pub allowlisted_exes: Vec<String>,
    pub redirect_file_apis: bool,
    pub redirect_registry_apis: bool,
}

/// Safety classification flags for a target binary before considering PV-Full.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BinarySafetyFlags {
    pub is_protected_ppl: bool,
    pub is_anticheat: bool,
    pub is_system_binary: bool,
}

const BUILTIN_FORBIDDEN_PVFULL_BINARIES: &[&str] = &[
    "system",
    "smss.exe",
    "csrss.exe",
    "wininit.exe",
    "winlogon.exe",
    "services.exe",
    "lsass.exe",
    "svchost.exe",
    "dwm.exe",
    "explorer.exe",
    "fontdrvhost.exe",
    "easyanticheat.exe",
    "easyanticheat_eos.exe",
    "vgc.exe",
    "vgtray.exe",
    "bedaisy.exe",
    "beservice.exe",
    "battleye.exe",
];

impl PvFullConfig {
    /// Determine whether PV-Full hooks may be attached to `exe_path`.
    ///
    /// Returns `Ok(false)` when disabled (default), `Err(PvFullForbidden)` if the
    /// target is protected, anti-cheat, or a Windows system binary, and `Ok(true)`
    /// only when enabled and explicitly allowlisted.
    pub fn check_injection_allowed(
        &self,
        exe_path: &str,
        flags: BinarySafetyFlags,
    ) -> Result<bool, ExecError> {
        let base = Path::new(exe_path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(exe_path)
            .to_ascii_lowercase();

        let is_builtin_forbidden = BUILTIN_FORBIDDEN_PVFULL_BINARIES
            .iter()
            .any(|b| *b == base)
            || crate::pv_lite::is_windows_system_path(Path::new(exe_path));

        if !self.enabled {
            return Ok(false);
        }

        if flags.is_protected_ppl
            || flags.is_anticheat
            || flags.is_system_binary
            || is_builtin_forbidden
        {
            return Err(ExecError::PvFullForbidden(format!(
                "refusing PV-Full injection into protected/anti-cheat/system binary '{exe_path}'"
            )));
        }

        let allowlisted = self.allowlisted_exes.iter().any(|allowed| {
            allowed.eq_ignore_ascii_case(exe_path) || allowed.eq_ignore_ascii_case(&base)
        });
        Ok(allowlisted)
    }
}

/// Signed capability token issued by the coordinator for a single leased execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskCapabilityToken {
    pub task_id: TaskId,
    pub node_id: NodeId,
    pub max_mem_bytes: u64,
    pub max_cpu_cores: f32,
    pub max_wall_ms: u64,
    pub fencing_token: u64,
    pub expires_at_unix_ms: u64,
    pub signature_hex: String,
}

impl TaskCapabilityToken {
    fn canonical_payload(&self) -> Vec<u8> {
        format!(
            "{}|{}|{}|{}|{}|{}|{}",
            self.task_id.0,
            self.node_id.0,
            self.max_mem_bytes,
            self.max_cpu_cores.to_bits(),
            self.max_wall_ms,
            self.fencing_token,
            self.expires_at_unix_ms
        )
        .into_bytes()
    }
}

/// Verifies per-task capability tokens before staging or executing.
pub trait CapabilityVerifier: Send + Sync {
    fn verify(
        &self,
        token: &TaskCapabilityToken,
        worker_node_id: &NodeId,
        task: &TaskSpec,
        now_unix_ms: u64,
    ) -> Result<(), ExecError>;
}

/// BLAKE3 keyed-MAC capability verifier using a 32-byte room/cluster secret.
#[derive(Debug, Clone)]
pub struct Blake3CapabilityVerifier {
    key: [u8; 32],
}

impl Blake3CapabilityVerifier {
    pub fn new(key: [u8; 32]) -> Self {
        Self { key }
    }

    pub fn from_passphrase(secret: &[u8]) -> Self {
        let hash = blake3::hash(secret);
        Self {
            key: *hash.as_bytes(),
        }
    }

    /// Sign a `TaskCapabilityToken` (used by coordinator or tests).
    pub fn sign(&self, mut token: TaskCapabilityToken) -> TaskCapabilityToken {
        let mac = blake3::keyed_hash(&self.key, &token.canonical_payload());
        token.signature_hex = mac.to_hex().to_string();
        token
    }
}

impl CapabilityVerifier for Blake3CapabilityVerifier {
    fn verify(
        &self,
        token: &TaskCapabilityToken,
        worker_node_id: &NodeId,
        task: &TaskSpec,
        now_unix_ms: u64,
    ) -> Result<(), ExecError> {
        if token.fencing_token == 0 {
            return Err(ExecError::StaleFencingToken(
                "fencing_token must be non-zero".into(),
            ));
        }
        if token.task_id != task.task_id {
            return Err(ExecError::InvalidCapability(format!(
                "token task_id '{}' does not match task '{}'",
                token.task_id.0, task.task_id.0
            )));
        }
        if token.node_id != *worker_node_id {
            return Err(ExecError::InvalidCapability(format!(
                "token node_id '{}' does not match worker '{}'",
                token.node_id.0, worker_node_id.0
            )));
        }
        if now_unix_ms > token.expires_at_unix_ms {
            return Err(ExecError::InvalidCapability(
                "capability token has expired".into(),
            ));
        }
        let expected_mac = blake3::keyed_hash(&self.key, &token.canonical_payload())
            .to_hex()
            .to_string();
        if !constant_time_eq(expected_mac.as_bytes(), token.signature_hex.as_bytes()) {
            return Err(ExecError::InvalidCapability(
                "capability token signature mismatch".into(),
            ));
        }
        Ok(())
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Monotonic fencing-token guard preventing stale leases or zombie commits.
#[derive(Debug, Default)]
pub struct FencingGuard {
    highest_per_task: BTreeMap<String, u64>,
}

impl FencingGuard {
    pub fn new() -> Self {
        Self::default()
    }

    /// Validate that `token` is non-zero and not strictly lower than any previously
    /// accepted token for `task_id`, advancing the watermark.
    pub fn check_and_advance(&mut self, task_id: &TaskId, token: u64) -> Result<(), ExecError> {
        if token == 0 {
            return Err(ExecError::StaleFencingToken(
                "fencing token 0 is invalid".into(),
            ));
        }
        if let Some(&prev) = self.highest_per_task.get(&task_id.0) {
            if token < prev {
                return Err(ExecError::StaleFencingToken(format!(
                    "stale fencing token {token} < {prev} for task '{}'",
                    task_id.0
                )));
            }
        }
        self.highest_per_task.insert(task_id.0.clone(), token);
        Ok(())
    }

    /// Check if a token is stale relative to the highest watermark for `task_id`.
    pub fn is_stale(&self, task_id: &TaskId, token: u64) -> bool {
        if token == 0 {
            return true;
        }
        self.highest_per_task
            .get(&task_id.0)
            .is_some_and(|&prev| token < prev)
    }
}

/// Single file entry inside a CAS Merkle tree manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MerkleFileEntry {
    pub relative_path: String,
    pub digest_hex: DigestHex,
    pub size_bytes: u64,
}

/// Content-addressed directory tree manifest.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MerkleTreeManifest {
    pub entries: Vec<MerkleFileEntry>,
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Abstract CAS backend used by `WorkerExecutor` (implemented by `LocalCasBackend`
/// or wired to `mesh-cas` over QUIC).
pub trait CasBackend: Send + Sync {
    fn put_bytes<'a>(&'a self, data: &'a [u8]) -> BoxFuture<'a, Result<DigestHex, ExecError>>;
    fn get_bytes<'a>(&'a self, digest: &'a str) -> BoxFuture<'a, Result<Vec<u8>, ExecError>>;

    fn store_tree<'a>(
        &'a self,
        base_dir: &'a Path,
        relative_files: &'a [PathBuf],
    ) -> BoxFuture<'a, Result<DigestHex, ExecError>> {
        Box::pin(async move {
            let mut entries = Vec::with_capacity(relative_files.len());
            for rel in relative_files {
                validate_relative_output_path(rel)?;
                let full = base_dir.join(rel);
                let data = tokio::fs::read(&full).await?;
                let size_bytes = data.len() as u64;
                let digest_hex = self.put_bytes(&data).await?;
                entries.push(MerkleFileEntry {
                    relative_path: rel.to_string_lossy().replace('\\', "/"),
                    digest_hex,
                    size_bytes,
                });
            }
            entries.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
            let manifest_bytes = serde_json::to_vec(&MerkleTreeManifest { entries })?;
            self.put_bytes(&manifest_bytes).await
        })
    }

    fn materialize_tree<'a>(
        &'a self,
        root_digest: &'a str,
        dest_dir: &'a Path,
    ) -> BoxFuture<'a, Result<Vec<MerkleFileEntry>, ExecError>> {
        Box::pin(async move {
            tokio::fs::create_dir_all(dest_dir).await?;
            if root_digest.is_empty() {
                return Ok(Vec::new());
            }
            let manifest_bytes = self.get_bytes(root_digest).await?;
            let manifest: MerkleTreeManifest = serde_json::from_slice(&manifest_bytes)?;
            for entry in &manifest.entries {
                let rel = Path::new(&entry.relative_path);
                validate_relative_output_path(rel)?;
                let target = dest_dir.join(rel);
                if let Some(parent) = target.parent() {
                    tokio::fs::create_dir_all(parent).await?;
                }
                let data = self.get_bytes(&entry.digest_hex).await?;
                let actual = blake3::hash(&data).to_hex().to_string();
                if actual != entry.digest_hex {
                    return Err(ExecError::Cas(format!(
                        "blob integrity failure for '{}': expected {}, got {actual}",
                        entry.relative_path, entry.digest_hex
                    )));
                }
                tokio::fs::write(&target, &data).await?;
            }
            Ok(manifest.entries)
        })
    }
}

/// On-disk BLAKE3 content-addressed store for worker staging and testing.
#[derive(Debug, Clone)]
pub struct LocalCasBackend {
    root: PathBuf,
}

impl LocalCasBackend {
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, ExecError> {
        let root = root.into();
        std::fs::create_dir_all(root.join("blobs"))?;
        Ok(Self { root })
    }

    fn blob_path(&self, digest: &str) -> Result<PathBuf, ExecError> {
        if digest.is_empty()
            || !digest.bytes().all(|b| b.is_ascii_hexdigit())
            || digest.len() > 128
        {
            return Err(ExecError::Cas(format!("invalid CAS digest '{digest}'")));
        }
        Ok(self.root.join("blobs").join(digest))
    }
}

impl CasBackend for LocalCasBackend {
    fn put_bytes<'a>(&'a self, data: &'a [u8]) -> BoxFuture<'a, Result<DigestHex, ExecError>> {
        Box::pin(async move {
            let digest = blake3::hash(data).to_hex().to_string();
            let path = self.blob_path(&digest)?;
            if !path.exists() {
                let tmp = self.root.join("blobs").join(format!("{digest}.tmp"));
                tokio::fs::write(&tmp, data).await?;
                tokio::fs::rename(&tmp, &path).await?;
            }
            Ok(digest)
        })
    }

    fn get_bytes<'a>(&'a self, digest: &'a str) -> BoxFuture<'a, Result<Vec<u8>, ExecError>> {
        Box::pin(async move {
            let path = self.blob_path(digest)?;
            let bytes = tokio::fs::read(&path).await.map_err(|e| {
                ExecError::Cas(format!("missing blob '{digest}': {e}"))
            })?;
            let actual = blake3::hash(&bytes).to_hex().to_string();
            if actual != digest {
                return Err(ExecError::Cas(format!(
                    "corrupt blob '{digest}': actual {actual}"
                )));
            }
            Ok(bytes)
        })
    }
}

/// Stream identifier for live stdout/stderr forwarding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputStreamKind {
    Stdout,
    Stderr,
}

/// Single line emitted by a running sandboxed task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputStreamLine {
    pub stream: OutputStreamKind,
    pub line: String,
}

/// Request handed to `WorkerExecutor::execute`.
#[derive(Debug, Clone)]
pub struct ExecutionRequest {
    pub task: TaskSpec,
    pub capability: TaskCapabilityToken,
    pub sandbox_policy: SandboxPolicy,
    pub binary_safety: BinarySafetyFlags,
    pub extra_path_map: Vec<PathMapRule>,
}

/// Final execution report returned by `WorkerExecutor::execute`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskResult {
    pub task_id: TaskId,
    pub attempt: u32,
    pub node_id: NodeId,
    pub fencing_token: u64,
    pub exit_code: i32,
    pub timed_out: bool,
    pub oom_killed: bool,
    pub output_root_digest: DigestHex,
    pub stdout_digest: DigestHex,
    pub stderr_digest: DigestHex,
    pub output_files: Vec<MerkleFileEntry>,
    pub wall_time_ms: u64,
    pub peak_memory_bytes: u64,
    pub cpu_time_ms: u64,
}

/// Executes leased tasks inside an isolated sandbox and uploads outputs to CAS.
pub struct WorkerExecutor<C: CasBackend, V: CapabilityVerifier> {
    pub node_id: NodeId,
    pub cas: Arc<C>,
    pub verifier: Arc<V>,
    pub fencing_guard: Arc<Mutex<FencingGuard>>,
    pub pv_full: PvFullConfig,
}

impl<C: CasBackend, V: CapabilityVerifier> WorkerExecutor<C, V> {
    pub fn new(node_id: NodeId, cas: Arc<C>, verifier: Arc<V>) -> Self {
        Self {
            node_id,
            cas,
            verifier,
            fencing_guard: Arc::new(Mutex::new(FencingGuard::new())),
            pv_full: PvFullConfig::default(),
        }
    }

    pub fn with_pv_full(mut self, pv_full: PvFullConfig) -> Self {
        self.pv_full = pv_full;
        self
    }

    /// Run the complete worker execution pipeline for `req`.
    pub async fn execute(
        &self,
        req: ExecutionRequest,
        stream_tx: Option<mpsc::Sender<OutputStreamLine>>,
    ) -> Result<TaskResult, ExecError> {
        let now_ms = current_unix_ms();
        self.verifier
            .verify(&req.capability, &self.node_id, &req.task, now_ms)?;

        {
            let mut guard = self
                .fencing_guard
                .lock()
                .map_err(|_| ExecError::Sandbox("fencing guard mutex poisoned".into()))?;
            guard.check_and_advance(&req.task.task_id, req.capability.fencing_token)?;
        }

        let exe_arg = req
            .task
            .command
            .argv
            .first()
            .ok_or_else(|| ExecError::InvalidPath("command.argv cannot be empty".into()))?;

        // Enforce Phase 8 PV-Full safety guard (off by default, never on protected/system/anti-cheat).
        let _use_pv_full = self
            .pv_full
            .check_injection_allowed(exe_arg, req.binary_safety)?;

        // Provision sandbox jail + Job Object + restricted token / desktop policies.
        let sandbox = SandboxContext::provision(&req.sandbox_policy, Some(Path::new(exe_arg)))?;
        let res = self
            .execute_inside_sandbox(&req, &sandbox, stream_tx)
            .await;

        if let Err(clean_err) = sandbox.cleanup() {
            warn!(error = %clean_err, task_id = %req.task.task_id.0, "sandbox cleanup warning");
        }

        res
    }

    async fn execute_inside_sandbox(
        &self,
        req: &ExecutionRequest,
        sandbox: &SandboxContext,
        stream_tx: Option<mpsc::Sender<OutputStreamLine>>,
    ) -> Result<TaskResult, ExecError> {
        let start = Instant::now();

        // 1. Materialize CAS input tree (and optional tool closure).
        if !req.task.input_root.is_empty() {
            self.cas
                .materialize_tree(&req.task.input_root, &sandbox.jail.work_dir)
                .await?;
        }
        if let Some(tool_digest) = &req.task.tool_closure {
            if !tool_digest.is_empty() {
                let tools_dir = sandbox.jail.root_dir.join("tools");
                self.cas.materialize_tree(tool_digest, &tools_dir).await?;
            }
        }

        // 2. Rewrite command via PV-Lite path_map (`from_prefix -> to_prefix`).
        let mut path_rules = build_path_map(
            &req.task.command.cwd,
            &sandbox.jail.work_dir,
            &req.extra_path_map,
        );
        path_rules.extend(req.task.command.path_map.iter().cloned());
        let rewritten_cmd = rewrite_command(&req.task.command, &path_rules);

        let effective_cwd = if rewritten_cmd.cwd.is_empty() {
            sandbox.jail.work_dir.clone()
        } else {
            PathBuf::from(&rewritten_cmd.cwd)
        };
        tokio::fs::create_dir_all(&effective_cwd).await?;

        // 3. Capture baseline snapshot if using `CaptureWrites`.
        let baseline = match &req.task.outputs {
            OutputMode::CaptureWrites { .. } => Some(capture_snapshot(&effective_cwd)?),
            OutputMode::Declared(_) => None,
        };

        // 4. Spawn child process with piped stdout/stderr and assign to Job Object.
        let program = rewritten_cmd
            .argv
            .first()
            .ok_or_else(|| ExecError::InvalidPath("empty argv after rewrite".into()))?;
        let args = &rewritten_cmd.argv[1..];

        let mut cmd = Command::new(program);
        cmd.args(args)
            .current_dir(&effective_cwd)
            .envs(&rewritten_cmd.env)
            .env("TEMP", &sandbox.jail.tmp_dir)
            .env("TMP", &sandbox.jail.tmp_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd.spawn()?;
        if let Some(pid) = child.id() {
            if let Err(e) = sandbox.job.assign_pid(pid) {
                warn!(pid, error = %e, "could not assign child pid to sandbox job");
            }
        }

        // 5. Stream stdout & stderr concurrently while waiting with timeout.
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let tx_out = stream_tx.clone();
        let tx_err = stream_tx;

        let stdout_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            if let Some(pipe) = stdout_pipe {
                let mut reader = BufReader::new(pipe);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            buf.extend_from_slice(line.as_bytes());
                            if let Some(tx) = &tx_out {
                                let trimmed = line.trim_end_matches(&['\r', '\n'][..]).to_string();
                                let _ = tx
                                    .send(OutputStreamLine {
                                        stream: OutputStreamKind::Stdout,
                                        line: trimmed,
                                    })
                                    .await;
                            }
                        }
                    }
                }
            }
            buf
        });

        let stderr_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            if let Some(pipe) = stderr_pipe {
                let mut reader = BufReader::new(pipe);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            buf.extend_from_slice(line.as_bytes());
                            if let Some(tx) = &tx_err {
                                let trimmed = line.trim_end_matches(&['\r', '\n'][..]).to_string();
                                let _ = tx
                                    .send(OutputStreamLine {
                                        stream: OutputStreamKind::Stderr,
                                        line: trimmed,
                                    })
                                    .await;
                            }
                        }
                    }
                }
            }
            buf
        });

        let effective_timeout_ms = match (req.task.timeout_ms, req.capability.max_wall_ms) {
            (0, cap) => cap,
            (t, 0) => t,
            (t, cap) => t.min(cap),
        };

        let mut timed_out = false;
        let exit_code = if effective_timeout_ms > 0 {
            match tokio::time::timeout(
                std::time::Duration::from_millis(effective_timeout_ms),
                child.wait(),
            )
            .await
            {
                Ok(wait_res) => wait_res?.code().unwrap_or(-1),
                Err(_) => {
                    timed_out = true;
                    let _ = sandbox.job.terminate(124);
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    124
                }
            }
        } else {
            child.wait().await?.code().unwrap_or(-1)
        };

        let stdout_bytes = stdout_task.await.unwrap_or_default();
        let stderr_bytes = stderr_task.await.unwrap_or_default();

        // 6. Query Job Object accounting & detect OOM condition.
        let accounting = sandbox.job.query_accounting().unwrap_or_default();
        let peak_mem = accounting
            .peak_process_memory_bytes
            .max(accounting.peak_job_memory_bytes);
        let mem_limit = req
            .sandbox_policy
            .mem_bytes
            .max(req.sandbox_policy.commit_bytes);
        let oom_killed = (mem_limit > 0 && peak_mem >= mem_limit)
            || exit_code == -1073741801 // STATUS_NO_MEMORY (0xC0000017)
            || exit_code == -1073741571; // STATUS_COMMITMENT_LIMIT (0xC000012D)

        // 7. Collect outputs & upload to CAS.
        let output_rel_paths: Vec<PathBuf> = match &req.task.outputs {
            OutputMode::Declared(paths) => {
                let mut rels = Vec::new();
                for p in paths {
                    let rel = PathBuf::from(p);
                    validate_relative_output_path(&rel)?;
                    let full = effective_cwd.join(&rel);
                    if full.exists() && check_sensitive_path(&full, &[]).is_none() {
                        rels.push(rel);
                    }
                }
                rels
            }
            OutputMode::CaptureWrites { .. } => {
                let captured = capture_writes(&effective_cwd, baseline.as_ref())?;
                captured.into_iter().map(|c| c.relative_path).collect()
            }
        };

        let output_root_digest = self
            .cas
            .store_tree(&effective_cwd, &output_rel_paths)
            .await?;
        let stdout_digest = self.cas.put_bytes(&stdout_bytes).await?;
        let stderr_digest = self.cas.put_bytes(&stderr_bytes).await?;

        let manifest_bytes = self.cas.get_bytes(&output_root_digest).await?;
        let manifest: MerkleTreeManifest = serde_json::from_slice(&manifest_bytes)?;

        // Final fencing check before committing result.
        {
            let guard = self
                .fencing_guard
                .lock()
                .map_err(|_| ExecError::Sandbox("fencing guard mutex poisoned".into()))?;
            if guard.is_stale(&req.task.task_id, req.capability.fencing_token) {
                return Err(ExecError::StaleFencingToken(format!(
                    "fencing token {} became stale during execution",
                    req.capability.fencing_token
                )));
            }
        }

        let wall_time_ms = start.elapsed().as_millis() as u64;
        debug!(
            task_id = %req.task.task_id.0,
            exit_code,
            timed_out,
            oom_killed,
            wall_time_ms,
            outputs = manifest.entries.len(),
            "worker task completed"
        );
        info!(
            task_id = %req.task.task_id.0,
            fencing_token = req.capability.fencing_token,
            output_root = %output_root_digest,
            "uploaded task outputs to CAS"
        );

        Ok(TaskResult {
            task_id: req.task.task_id.clone(),
            attempt: req.task.attempt,
            node_id: self.node_id.clone(),
            fencing_token: req.capability.fencing_token,
            exit_code,
            timed_out,
            oom_killed,
            output_root_digest,
            stdout_digest,
            stderr_digest,
            output_files: manifest.entries,
            wall_time_ms,
            peak_memory_bytes: peak_mem,
            cpu_time_ms: accounting.user_time_ms + accounting.kernel_time_ms,
        })
    }
}

fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mesh_types::v2::CommandSpec;

    fn sign_token(
        verifier: &Blake3CapabilityVerifier,
        task_id: &str,
        node_id: &str,
        fencing_token: u64,
        expires_at_unix_ms: u64,
    ) -> TaskCapabilityToken {
        verifier.sign(TaskCapabilityToken {
            task_id: TaskId(task_id.into()),
            node_id: NodeId(node_id.into()),
            max_mem_bytes: 512 * 1024 * 1024,
            max_cpu_cores: 2.0,
            max_wall_ms: 15_000,
            fencing_token,
            expires_at_unix_ms,
            signature_hex: String::new(),
        })
    }

    #[test]
    fn pv_full_defaults_off_and_blocks_protected_system_anticheat() {
        let default_cfg = PvFullConfig::default();
        assert!(!default_cfg.enabled);
        assert!(
            !default_cfg
                .check_injection_allowed("app.exe", BinarySafetyFlags::default())
                .unwrap()
        );

        let enabled_cfg = PvFullConfig {
            enabled: true,
            allowlisted_exes: vec!["stubborn.exe".into(), "lsass.exe".into()],
            redirect_file_apis: true,
            redirect_registry_apis: false,
        };
        assert!(enabled_cfg
            .check_injection_allowed("stubborn.exe", BinarySafetyFlags::default())
            .unwrap());
        assert!(enabled_cfg
            .check_injection_allowed("lsass.exe", BinarySafetyFlags::default())
            .is_err());
        assert!(enabled_cfg
            .check_injection_allowed(
                "stubborn.exe",
                BinarySafetyFlags {
                    is_anticheat: true,
                    ..Default::default()
                }
            )
            .is_err());
        assert!(enabled_cfg
            .check_injection_allowed(
                "stubborn.exe",
                BinarySafetyFlags {
                    is_protected_ppl: true,
                    ..Default::default()
                }
            )
            .is_err());
    }

    #[test]
    fn capability_verifier_and_fencing_guard_reject_stale_tokens() {
        let verifier = Blake3CapabilityVerifier::from_passphrase(b"room-secret");
        let task = TaskSpec {
            task_id: TaskId("t-fence".into()),
            ..Default::default()
        };
        let node = NodeId("w1".into());
        let future = current_unix_ms() + 60_000;
        let tok = sign_token(&verifier, "t-fence", "w1", 5, future);
        assert!(verifier.verify(&tok, &node, &task, current_unix_ms()).is_ok());

        // Wrong node fails
        assert!(verifier
            .verify(&tok, &NodeId("w2".into()), &task, current_unix_ms())
            .is_err());

        // Stale fencing token fails
        let mut guard = FencingGuard::new();
        guard.check_and_advance(&task.task_id, 5).unwrap();
        assert!(guard.check_and_advance(&task.task_id, 4).is_err());
        assert!(guard.check_and_advance(&task.task_id, 0).is_err());
    }

    #[tokio::test]
    async fn worker_executor_full_pipeline_streams_captures_writes_and_uploads_cas() {
        let tmp = tempfile::tempdir().unwrap();
        let cas = Arc::new(LocalCasBackend::new(tmp.path().join("cas")).unwrap());
        let verifier = Arc::new(Blake3CapabilityVerifier::from_passphrase(b"cluster-key"));

        // Stage an input file in CAS
        let input_src = tmp.path().join("input_src");
        std::fs::create_dir_all(&input_src).unwrap();
        std::fs::write(input_src.join("in.txt"), b"hello-mesh").unwrap();
        let input_root = cas
            .store_tree(&input_src, &[PathBuf::from("in.txt")])
            .await
            .unwrap();

        let task = TaskSpec {
            task_id: TaskId("exec-e2e-1".into()),
            attempt: 1,
            command: CommandSpec {
                argv: vec![
                    "cmd.exe".into(),
                    "/C".into(),
                    "echo".into(),
                    "worker-stdout".into(),
                    "&".into(),
                    "type".into(),
                    "C:\\origin\\proj\\in.txt".into(),
                    ">".into(),
                    "out.txt".into(),
                ],
                cwd: "C:\\origin\\proj".into(),
                ..Default::default()
            },
            input_root,
            outputs: OutputMode::CaptureWrites {
                cwd: "C:\\origin\\proj".into(),
            },
            timeout_ms: 10_000,
            ..Default::default()
        };

        let mut policy = SandboxPolicy::strict(tmp.path().join("staging"), task.task_id.clone());
        policy.use_restricted_token = false;
        policy.use_alternate_desktop = false;

        let cap = sign_token(
            &verifier,
            "exec-e2e-1",
            "worker-1",
            7,
            current_unix_ms() + 60_000,
        );
        let executor = WorkerExecutor::new(NodeId("worker-1".into()), cas.clone(), verifier);

        let (tx, mut rx) = mpsc::channel(32);
        let result = executor
            .execute(
                ExecutionRequest {
                    task,
                    capability: cap,
                    sandbox_policy: policy,
                    binary_safety: BinarySafetyFlags::default(),
                    extra_path_map: vec![],
                },
                Some(tx),
            )
            .await
            .unwrap();

        assert_eq!(result.exit_code, 0);
        assert_eq!(result.fencing_token, 7);
        assert!(!result.timed_out);

        let mut lines = Vec::new();
        while let Some(line) = rx.recv().await {
            lines.push(line.line);
        }
        assert!(lines.iter().any(|l| l.contains("worker-stdout")));

        let out_entry = result
            .output_files
            .iter()
            .find(|e| e.relative_path == "out.txt")
            .expect("captured out.txt");
        let out_bytes = cas.get_bytes(&out_entry.digest_hex).await.unwrap();
        assert_eq!(String::from_utf8_lossy(&out_bytes).trim(), "hello-mesh");

        // Staging jail should be cleaned up after completion
        assert!(!tmp.path().join("staging").join("exec-e2e-1").exists());
    }

    #[tokio::test]
    async fn worker_executor_enforces_timeout() {
        let tmp = tempfile::tempdir().unwrap();
        let cas = Arc::new(LocalCasBackend::new(tmp.path().join("cas")).unwrap());
        let verifier = Arc::new(Blake3CapabilityVerifier::from_passphrase(b"cluster-key"));

        let task = TaskSpec {
            task_id: TaskId("exec-timeout-1".into()),
            attempt: 1,
            command: CommandSpec {
                argv: vec![
                    "powershell.exe".into(),
                    "-NoProfile".into(),
                    "-Command".into(),
                    "Start-Sleep -Seconds 10".into(),
                ],
                ..Default::default()
            },
            outputs: OutputMode::Declared(vec![]),
            timeout_ms: 250,
            ..Default::default()
        };

        let mut policy = SandboxPolicy::strict(tmp.path().join("staging"), task.task_id.clone());
        policy.use_restricted_token = false;
        policy.use_alternate_desktop = false;

        let cap = sign_token(
            &verifier,
            "exec-timeout-1",
            "worker-1",
            1,
            current_unix_ms() + 60_000,
        );
        let executor = WorkerExecutor::new(NodeId("worker-1".into()), cas, verifier);
        let result = executor
            .execute(
                ExecutionRequest {
                    task,
                    capability: cap,
                    sandbox_policy: policy,
                    binary_safety: BinarySafetyFlags::default(),
                    extra_path_map: vec![],
                },
                None,
            )
            .await
            .unwrap();

        assert!(result.timed_out);
        assert_eq!(result.exit_code, 124);
    }
}
