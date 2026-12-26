//! Automatic offload: staging the work a device cannot do, watching it on the
//! coordinator, and restoring the result to the paths the origin declared.
//!
//! The origin is the owner here. It captures its own workspace, uploads those
//! bytes, waits for a worker it never talks to, pulls the artefacts back and
//! verifies each one against the hash the coordinator computed *after* the
//! upload. Nothing is written to a user path until that hash matches, and no
//! existing file is replaced silently under the default [`ConflictPolicy`].
//!
//! One offload produces exactly one notification, on completion. There is no
//! "handed off" toast: a person does not want two notifications for one job.
//!
//! Everything in here is a measurement of what actually happened. When a step
//! fails, the report says which step and why, and the notification says
//! `Failed`. Nothing is retried behind the caller's back except the read-only
//! status poll, which tolerates a transient coordinator error without failing
//! work that is still running.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use axum::body::Bytes;
use mesh_notifications::{NotificationEvent, NotificationKind, Outbox};
use mesh_types::{AdmissionDecision, TaskRequirements};
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch};

use crate::config::AgentConfig;
use crate::control::{send_event, PreparedTask, RunRequest};
use crate::coordinator::{Coordinator, Manifest, SubmitRequest, TaskSnapshot};
use crate::notifications;
use crate::restore::{self, RestoreEntry, RestoreReport};
use crate::workspace::{self, WorkspaceFile};

/// Origin-side budget ceiling, mirrored from the control API so a request
/// cannot hold a coordinator task open for a week.
const MAX_TIMEOUT_MS: u64 = 24 * 60 * 60 * 1000;

/// How often a running remote task is asked what it is doing. The coordinator
/// is local-ish and the answer is a small JSON document; half a second keeps
/// the CLI responsive without turning the poll into a load test.
const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// How long an automatic job may wait for a device before the program, which is
/// being held meanwhile, simply runs on this one.
const PLACE_LIMIT: Duration = Duration::from_secs(8);
/// How long the laptop hosting the room may be silent before a job is given up.
const SILENCE_LIMIT: Duration = Duration::from_secs(90);

/// Output glob used when the caller declared none. The worker uploads every
/// file it produced, and the origin skips the ones it already has, so the
/// default is correct even when it is broad.
pub const DEFAULT_OUTPUT_GLOB: &str = "**";

/// What an offload is going to do, worked out before anything leaves the device.
///
/// Building the plan is pure filesystem work, so it can be tested without a
/// coordinator and it fails *before* a task exists anywhere in the mesh.
#[derive(Debug)]
pub struct OffloadPlan {
    /// The submit body. `schedule` is false so the origin can upload first.
    pub submit: SubmitRequest,
    /// Files captured from the origin workspace, to be pushed as inputs.
    pub inputs: Vec<WorkspaceFile>,
    /// Globs the worker filters its uploads by. Never empty.
    pub output_globs: Vec<String>,
    /// Destination hashes before the task ran, used by
    /// [`ConflictPolicy::OverwriteIfUnchanged`].
    pub before: Vec<WorkspaceFile>,
}

impl OffloadPlan {
    pub fn input_bytes(&self) -> u64 {
        self.inputs
            .iter()
            .fold(0u64, |sum, file| sum.saturating_add(file.size))
    }
}

/// Build the offload plan for one admitted-as-remote task.
///
/// The workspace is captured exactly as the admission decision assumed it: the
/// caller's `--inputs` globs restrict what is staged, `.meshignore` is always
/// honoured, and the configured [`AgentConfig::max_capture_bytes`] is a hard
/// cap. An over-budget workspace fails here with a message naming the cap,
/// rather than sending a subset of the tree to another device.
pub fn prepare(
    config: &AgentConfig,
    _task_id: &str,
    request: &RunRequest,
    prepared: &PreparedTask,
    decision: &AdmissionDecision,
) -> Result<OffloadPlan> {
    let cwd = PathBuf::from(&request.cwd);
    let capture = workspace::CaptureOptions {
        root: cwd.clone(),
        include: request.inputs.clone(),
        exclude: Vec::new(),
        max_bytes: config.max_capture_bytes,
        skip_absolute_prefixes: vec![config.data_dir.clone()],
    };
    let before = workspace::snapshot(&capture)
        .with_context(|| format!("capturing the workspace at {}", cwd.display()))?;

    let output_globs = if request.outputs.is_empty() {
        vec![DEFAULT_OUTPUT_GLOB.to_string()]
    } else {
        request.outputs.clone()
    };

    let inputs: Vec<Value> = before
        .iter()
        .map(|file| json!({ "name": file.relative }))
        .collect();

    let payload = json!({
        "program": request.program,
        "args": request.args,
        "env": request.env,
        "inputs": inputs,
        "outputs": output_globs,
    });

    let submit = SubmitRequest {
        name: request
            .name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(&request.program)
            .to_string(),
        workload_type: workload_type(prepared),
        priority: "normal".to_string(),
        payload,
        estimated_ms: None,
        timeout_ms: request.timeout_ms.map(|ms| ms.min(MAX_TIMEOUT_MS)),
        requirements: Some(prepared.profile.requirements.clone()),
        output_paths: output_globs.clone(),
        admission_decision: Some(decision.clone()),
        schedule: false,
    };

    Ok(OffloadPlan {
        submit,
        inputs: before.clone(),
        output_globs,
        before,
    })
}

/// A plan for a program that runs from this laptop's disk: nothing is captured
/// or uploaded, and its files are home before the task ends.
pub fn prepare_guest(
    request: &RunRequest,
    prepared: &PreparedTask,
    decision: &AdmissionDecision,
    lease: &mesh_guest::owner::Lease,
) -> OffloadPlan {
    OffloadPlan {
        submit: SubmitRequest {
            name: request.program.clone(),
            workload_type: "native".to_string(),
            priority: "normal".to_string(),
            payload: json!({
                "program": request.program,
                "guest": lease.ticket,
                "window": lease.window,
                "remote_only": true,
                "inputs": [],
                "outputs": [],
            }),
            estimated_ms: None,
            timeout_ms: Some(request.timeout_ms.unwrap_or(MAX_TIMEOUT_MS).min(MAX_TIMEOUT_MS)),
            requirements: Some(prepared.profile.requirements.clone()),
            output_paths: Vec::new(),
            admission_decision: Some(decision.clone()),
            schedule: false,
        },
        inputs: Vec::new(),
        output_globs: Vec::new(),
        before: Vec::new(),
    }
}

/// Coordinator-facing workload name for the prepared profile.
fn workload_type(prepared: &PreparedTask) -> String {
    use mesh_types::WorkloadType;
    let name = match prepared.profile.workload_type {
        WorkloadType::Native => "native",
        WorkloadType::Python => "python",
        WorkloadType::Llm => "llm",
        WorkloadType::DistributedLlm => "distributed_llm",
        WorkloadType::Batch => "batch",
        WorkloadType::Compilation => "compilation",
        WorkloadType::Render => "render",
        WorkloadType::Wasm => "wasm",
        WorkloadType::RemoteSession => "remote_session",
        WorkloadType::Gaming => "gaming",
        WorkloadType::Simulation => "simulation",
        WorkloadType::Interactive3D => "interactive_3d",
        WorkloadType::FrameworkServer => "framework_server",
    };
    name.to_string()
}

/// The artefacts that still have to be fetched, and the ones already here.
#[derive(Debug)]
pub struct DownloadPlan {
    /// Entries to pull. Each one is verified against the manifest on restore.
    pub entries: Vec<RestoreEntry>,
    /// Destinations that already hold exactly the manifest's bytes.
    pub skipped: Vec<String>,
    /// Bytes that will be pulled.
    pub bytes: u64,
}

/// Decide what to download before downloading anything.
///
/// A destination whose content already matches the manifest is skipped without
/// a single byte crossing the network: rerunning a task that produced the same
/// file must not re-fetch it. An unsafe manifest name is a hard error, matching
/// [`restore::restore`]: a task that could write outside the workspace is not
/// partially restored.
pub fn plan_downloads(
    manifest: &Manifest,
    destination_root: &Path,
    before: &[WorkspaceFile],
) -> Result<DownloadPlan> {
    let mut entries = Vec::new();
    let mut skipped = Vec::new();
    let mut bytes = 0u64;

    for item in &manifest.outputs {
        let relative = workspace::safe_relative(&item.name).with_context(|| {
            format!(
                "manifest entry `{}` is not a workspace-relative name",
                item.name
            )
        })?;

        if let Some(existing) = existing_hash(&destination_root.join(&relative)) {
            if existing.eq_ignore_ascii_case(&item.sha256) {
                skipped.push(item.name.clone());
                continue;
            }
        }

        let expected_existing_sha256 = before
            .iter()
            .find(|file| file.relative == item.name)
            .map(|file| file.sha256.clone());

        entries.push(RestoreEntry {
            relative: item.name.clone(),
            sha256: item.sha256.clone(),
            size: item.size,
            expected_existing_sha256,
        });
        bytes = bytes.saturating_add(item.size);
    }

    skipped.sort();
    Ok(DownloadPlan {
        entries,
        skipped,
        bytes,
    })
}

/// Hash of a regular file at `path`, or `None` when there is no regular file
/// there. A directory or symlink is `None` on purpose: [`restore::restore`]
/// reports that case properly instead of this pre-check guessing.
fn existing_hash(path: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    restore::sha256_file(path).ok()
}

/// Everything one offload needs, held for the duration of the run.
pub struct OffloadJob {
    pub coordinator: Coordinator,
    pub config: Arc<AgentConfig>,
    /// Origin-side task id. The notification is keyed on it.
    pub task_id: String,
    /// The directory the caller declared. Outputs are restored here.
    pub cwd: PathBuf,
    pub plan: OffloadPlan,
    pub decision: AdmissionDecision,
    /// Keeps this laptop's files open to the job until it ends.
    pub guest: Option<mesh_guest::owner::Lease>,
}

/// The result of one offload, in the shape the control API and the notification
/// both read.
#[derive(Debug, Clone)]
pub struct OffloadReport {
    /// Coordinator task id. Empty when the submit itself failed.
    pub remote_task_id: String,
    /// Device the coordinator placed the work on, when it named one.
    pub device: Option<String>,
    /// `restored`, `completed`, `failed` or `cancelled`.
    pub state: String,
    pub error: Option<String>,
    pub restore: Option<RestoreReport>,
    /// Input bytes this origin uploaded.
    pub bytes_in: u64,
    /// Output bytes this origin pulled back.
    pub bytes_out: u64,
    pub latency_ms: u64,
    /// Channel that drew the notification, when it was drawn.
    pub notification_channel: Option<String>,
    pub stdout: Option<String>,
    pub stderr: Option<String>,
    pub exit_code: Option<i32>,
}

impl OffloadReport {
    fn failed(error: impl Into<String>) -> Self {
        Self {
            remote_task_id: String::new(),
            device: None,
            state: "failed".to_string(),
            error: Some(error.into()),
            restore: None,
            bytes_in: 0,
            bytes_out: 0,
            latency_ms: 0,
            notification_channel: None,
            stdout: None,
            stderr: None,
            exit_code: None,
        }
    }

    pub fn succeeded(&self) -> bool {
        matches!(self.state.as_str(), "restored" | "completed")
    }
}

/// Run one offload to completion and announce exactly one outcome.
///
/// The returned report never claims more than happened: `state` is `restored`
/// only when every manifest entry is either written or already identical,
/// `completed` only when the task succeeded and produced nothing to bring back,
/// and `failed` for everything else — including a restore that wrote some files
/// and then hit a conflict.
pub async fn execute(
    job: OffloadJob,
    tx: mpsc::Sender<Bytes>,
    cancel: watch::Receiver<bool>,
    outbox: Arc<Outbox>,
) -> OffloadReport {
    let started = Instant::now();
    let subject = job.task_id.clone();
    let decision = job.decision.clone();

    let mut report = match run(&job, &tx, cancel).await {
        Ok(report) => report,
        Err(error) => {
            tracing::warn!(
                task = %subject,
                error = %format!("{error:#}"),
                "offload failed"
            );
            OffloadReport::failed(format!("{error:#}"))
        }
    };
    report.latency_ms = started.elapsed().as_millis() as u64;

    let event = notification_for(&report, &decision, &subject, mesh_notifications::now_ms());
    if job.guest.is_some() {
        // The program has finished; drawing the notification takes seconds
        // and must not hold up the terminal waiting for it.
        tokio::spawn(async move { notifications::deliver_now(&outbox, &event).await });
    } else {
        report.notification_channel = notifications::deliver_now(&outbox, &event).await;
    }

    report
}

async fn run(
    job: &OffloadJob,
    tx: &mpsc::Sender<Bytes>,
    mut cancel: watch::Receiver<bool>,
) -> Result<OffloadReport> {
    let coordinator = &job.coordinator;
    let input_bytes = job.plan.input_bytes();

    // --- submit -----------------------------------------------------------
    let submitted = coordinator
        .submit(&job.plan.submit)
        .await
        .context("submitting the task to the coordinator")?;
    let remote = submitted.task_id.clone();
    tracing::info!(
        task = %job.task_id,
        remote = %remote,
        state = %submitted.state,
        input_bytes,
        "offload submitted"
    );

    let mut device = submitted
        .assigned_node_name
        .clone()
        .or_else(|| submitted.assigned_node_id.clone());
    let _ = send_event(
        tx,
        json!({
            "event": "progress",
            "phase": "submitted",
            "task_id": remote,
            "device": device,
        }),
    )
    .await;

    // --- upload inputs ----------------------------------------------------
    // Bytes are verified against the capture before they are sent: a file that
    // changed between `snapshot` and now would make the manifest the origin
    // restores against describe a different tree than the worker ran on.
    let mut uploaded = 0u64;
    for file in &job.plan.inputs {
        let path = job.cwd.join(&file.relative);
        let bytes = std::fs::read(&path)
            .with_context(|| format!("reading input {}", path.display()))?;
        if bytes.len() as u64 != file.size || sha256_bytes(&bytes) != file.sha256 {
            // Leave no orphan task behind on the coordinator.
            let _ = coordinator.cancel(&remote).await;
            bail!(
                "input {} changed while the workspace was being staged",
                file.relative
            );
        }
        coordinator
            .artifact_put(&remote, &file.relative, bytes)
            .await
            .with_context(|| format!("uploading input {}", file.relative))?;
        uploaded = uploaded.saturating_add(file.size);
    }
    tracing::info!(
        task = %job.task_id,
        remote = %remote,
        files = job.plan.inputs.len(),
        bytes = uploaded,
        "offload inputs staged"
    );

    // --- release the task to the scheduler -------------------------------
    match coordinator.schedule(&remote).await {
        Ok(true) => {}
        Ok(false) => {
            // A coordinator that predates the two-phase submit placed the task
            // at submit time. The upload still happened; only the ordering
            // guarantee is missing.
            tracing::warn!(
                task = %job.task_id,
                remote = %remote,
                "coordinator has no schedule route; the task was placed before its inputs finished uploading"
            );
        }
        Err(error) => {
            let _ = coordinator.cancel(&remote).await;
            return Err(error).context("releasing the task to the scheduler");
        }
    }

    // --- wait -------------------------------------------------------------
    let mut ticker = tokio::time::interval(POLL_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_state = submitted.state.clone();
    let mut cancel_sent = false;
    let mut cancel_closed = false;
    let released = Instant::now();
    let mut heard = Instant::now();

    let snapshot = loop {
        tokio::select! {
            _ = ticker.tick() => {}
            changed = cancel.changed(), if !cancel_closed => {
                if changed.is_err() || *cancel.borrow() {
                    cancel_closed = changed.is_err();
                    if !cancel_sent {
                        cancel_sent = true;
                        match coordinator.cancel(&remote).await {
                            Ok(()) => tracing::info!(remote = %remote, "cancelled on the coordinator"),
                            Err(error) => tracing::warn!(remote = %remote, %error, "could not cancel the remote task"),
                        }
                    }
                }
            }
        }

        let snapshot = match coordinator.task_snapshot(&remote).await {
            Ok(snapshot) => snapshot,
            Err(crate::coordinator::CoordinatorError::Status { status: 404, .. }) => {
                bail!("the coordinator no longer knows task {remote}");
            }
            Err(error) => {
                // A status read is idempotent, so a transient failure is not
                // evidence that the work failed.
                tracing::warn!(remote = %remote, %error, "status poll failed; retrying");
                if heard.elapsed() > SILENCE_LIMIT {
                    bail!("{}", mesh_types::DEVICE_LEFT);
                }
                continue;
            }
        };
        heard = Instant::now();

        if let Some(name) = snapshot.device() {
            device = Some(name);
        }
        if job.task_id.starts_with("auto-")
            && matches!(snapshot.state.as_str(), "PENDING" | "ASSIGNED")
            && released.elapsed() > PLACE_LIMIT
        {
            let _ = coordinator.cancel(&remote).await;
            bail!("no device took the job in {} s", PLACE_LIMIT.as_secs());
        }
        if snapshot.state != last_state {
            last_state = snapshot.state.clone();
            let _ = send_event(
                tx,
                json!({
                    "event": "progress",
                    "phase": "state",
                    "state": last_state,
                    "progress": snapshot.progress,
                    "device": device,
                }),
            )
            .await;
        }
        if snapshot.is_terminal() {
            // A laptop that left has not cleared up, so its drive is not used
            // again straight away.
            let left = snapshot.error.as_deref() == Some(mesh_types::DEVICE_LEFT);
            if let Some(lease) = job.guest.as_ref().filter(|_| snapshot.state != "CANCELLED" && !left) {
                lease.settle();
            }
            break snapshot;
        }
    };

    let mut report = OffloadReport {
        remote_task_id: remote.clone(),
        device: device.clone(),
        state: "failed".to_string(),
        error: None,
        restore: None,
        bytes_in: uploaded,
        bytes_out: 0,
        latency_ms: 0,
        notification_channel: None,
        stdout: None,
        stderr: None,
        exit_code: None,
    };
    report.stdout = result_text(&snapshot, "stdout");
    report.stderr = result_text(&snapshot, "stderr");
    report.exit_code = snapshot.result.as_ref().and_then(|r| {
        r.get("exit_code").or_else(|| r.get("output")?.get("exit_code"))?.as_i64().map(|c| c as i32)
    });

    match snapshot.state.as_str() {
        "CANCELLED" => {
            report.state = "cancelled".to_string();
            report.error = Some("the task was cancelled".to_string());
            relay_output(&report, tx).await;
            return Ok(report);
        }
        "FAILED" => {
            report.error = Some(
                snapshot
                    .error
                    .clone()
                    .filter(|text| !text.trim().is_empty())
                    .unwrap_or_else(|| "the worker reported a failed task without a reason".to_string()),
            );
            relay_output(&report, tx).await;
            return Ok(report);
        }
        "COMPLETED" => {}
        other => {
            // The coordinator answered with a state this agent does not know.
            // Reporting success would be a guess; reporting failure is honest.
            report.error = Some(format!("the coordinator reported state `{other}`"));
            relay_output(&report, tx).await;
            return Ok(report);
        }
    }

    // --- bring the result home -------------------------------------------
    let manifest = coordinator
        .manifest(&remote)
        .await
        .context("reading the task manifest")?;

    if manifest.outputs.is_empty() {
        // The task succeeded and produced no files: nothing to restore.
        report.state = "completed".to_string();
        relay_output(&report, tx).await;
        return Ok(report);
    }

    let downloads = plan_downloads(&manifest, &job.cwd, &job.plan.before)
        .context("planning the restore")?;
    tracing::info!(
        task = %job.task_id,
        remote = %remote,
        entries = downloads.entries.len(),
        skipped = downloads.skipped.len(),
        bytes = downloads.bytes,
        "offload outputs planned"
    );

    let staging = job.config.staging_root().join(&remote);
    let fetch = async {
        for entry in &downloads.entries {
            let bytes = coordinator
                .artifact_get(&remote, &entry.relative)
                .await
                .with_context(|| format!("downloading output {}", entry.relative))?;
            if bytes.len() as u64 != entry.size {
                bail!(
                    "downloaded {} bytes for {}, the manifest says {}",
                    bytes.len(),
                    entry.relative,
                    entry.size
                );
            }
            let relative = workspace::safe_relative(&entry.relative)?;
            let path = staging.join(&relative);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("creating {}", parent.display()))?;
            }
            std::fs::write(&path, &bytes)
                .with_context(|| format!("staging {}", path.display()))?;
        }
        Ok::<u64, anyhow::Error>(downloads.bytes)
    };

    let bytes_out = match fetch.await {
        Ok(bytes) => bytes,
        Err(error) => {
            let _ = std::fs::remove_dir_all(&staging);
            report.error = Some(format!("{error:#}"));
            report.state = "failed".to_string();
            let _ = coordinator
                .restored(&remote, "failed", &[])
                .await;
            relay_output(&report, tx).await;
            return Ok(report);
        }
    };
    report.bytes_out = bytes_out;

    let restored = restore::restore(
        &staging,
        &job.cwd,
        &downloads.entries,
        job.config.restore_conflict,
    );
    let report_restore = match restored {
        Ok(report) => merge_skipped(report, downloads.skipped),
        Err(error) => {
            // The whole restore was refused before anything was written (an
            // unsafe manifest name, most likely).
            let _ = std::fs::remove_dir_all(&staging);
            report.error = Some(format!("{error:#}"));
            report.state = "failed".to_string();
            let _ = coordinator.restored(&remote, "failed", &[]).await;
            relay_output(&report, tx).await;
            return Ok(report);
        }
    };

    let landed: Vec<(String, String, u64)> = report_restore
        .restored
        .iter()
        .map(|name| {
            let path = job.cwd.join(name);
            let size = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
            let sha = restore::sha256_file(&path).unwrap_or_default();
            (name.clone(), sha, size)
        })
        .collect();

    let complete = report_restore.complete;
    if complete {
        // Only a complete restore may delete its staging tree; a partial one
        // keeps the bytes so a person can see exactly what arrived.
        let _ = std::fs::remove_dir_all(&staging);
    }
    let _ = coordinator
        .restored(&remote, if complete { "restored" } else { "failed" }, &landed)
        .await;

    report.state = if complete {
        "restored".to_string()
    } else {
        "failed".to_string()
    };
    if !complete {
        report.error = Some(describe_incomplete(&report_restore));
    }
    report.restore = Some(report_restore);
    relay_output(&report, tx).await;
    Ok(report)
}

/// Fold the destinations skipped before download into the restore report so the
/// caller sees one list of "already identical" names.
fn merge_skipped(mut report: RestoreReport, pre_skipped: Vec<String>) -> RestoreReport {
    if !pre_skipped.is_empty() {
        report.skipped.extend(pre_skipped);
        report.skipped.sort();
        report.skipped.dedup();
    }
    report
}

/// One sentence naming what stopped the restore from being complete.
fn describe_incomplete(report: &RestoreReport) -> String {
    let mut parts = Vec::new();
    if !report.conflicts.is_empty() {
        parts.push(format!(
            "{} file(s) already existed with different content",
            report.conflicts.len()
        ));
    }
    if !report.failed.is_empty() {
        let first = &report.failed[0];
        parts.push(format!(
            "{} file(s) could not be restored ({}{})",
            report.failed.len(),
            first.0,
            if first.1.is_empty() {
                String::new()
            } else {
                format!(": {}", first.1)
            }
        ));
    }
    if parts.is_empty() {
        "the restore did not complete".to_string()
    } else {
        parts.join("; ")
    }
}

/// Send the worker's captured output as ordinary `stdout`/`stderr` frames, so a
/// person running `mesh run` sees the same stream they would have seen locally.
async fn relay_output(report: &OffloadReport, tx: &mpsc::Sender<Bytes>) {
    for line in report.stdout.as_deref().unwrap_or("").lines() {
        if !send_event(tx, json!({"event": "stdout", "line": line})).await {
            return;
        }
    }
    for line in report.stderr.as_deref().unwrap_or("").lines() {
        if !send_event(tx, json!({"event": "stderr", "line": line})).await {
            return;
        }
    }
}

/// A string field of the task's `result` object.
fn result_text(snapshot: &TaskSnapshot, key: &str) -> Option<String> {
    snapshot
        .result
        .as_ref()
        // A program run by the worker reports its text under `output`.
        .and_then(|result| result.get(key).or_else(|| result.get("output")?.get(key)))
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|text| !text.is_empty())
}

/// The single notification one offload produces.
///
/// * `Restored` when files came back (including the case where they were
///   already identical), `Completed` when the task succeeded and produced
///   nothing to bring home, `Failed` for everything else.
pub fn notification_for(
    report: &OffloadReport,
    decision: &AdmissionDecision,
    task_id: &str,
    created_ms: i64,
) -> NotificationEvent {
    let kind = if report.state == "restored" {
        NotificationKind::Restored
    } else if report.state == "completed" {
        NotificationKind::Completed
    } else {
        NotificationKind::Failed
    };

    let device = report.device.as_deref().unwrap_or("a paired device");
    let title = match kind {
        NotificationKind::Restored => format!("Restored from {device}"),
        NotificationKind::Completed => format!("Completed on {device}"),
        _ => format!("Failed on {device}"),
    };

    let mut body = String::new();
    if let Some(restore) = &report.restore {
        if !restore.restored.is_empty() {
            body.push_str(&format!("{} restored", count(restore.restored.len(), "file")));
        }
        if !restore.skipped.is_empty() {
            if !body.is_empty() {
                body.push_str(", ");
            }
            body.push_str(&format!(
                "{} already identical",
                count(restore.skipped.len(), "file")
            ));
        }
    }
    if let Some(error) = &report.error {
        if !body.is_empty() {
            body.push_str(". ");
        }
        body.push_str(error);
    }

    // Without this the origin kills the process and shows only "Completed",
    // with the work the user actually asked for nowhere in sight. A short tail
    // of stdout is the difference between a usable notification and a mystery.
    if body.is_empty() {
        if let Some(stdout) = report.stdout.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            body.push_str(&clip_for_notification(stdout, 400));
        }
    }
    if body.is_empty() {
        body.push_str("the task finished with no files to bring back");
    }
    body.push_str(&format!(
        ". {} in, {} out, {:.1} s. {}",
        human_bytes(report.bytes_in),
        human_bytes(report.bytes_out),
        report.latency_ms as f64 / 1000.0,
        decision.reason.trim_end_matches('.')
    ));

    let mut event = NotificationEvent::new(
        Some(task_id.to_string()),
        kind,
        title,
        body,
        created_ms,
    );
    event.device = report.device.clone();
    event.strategy = Some("remote".to_string());
    event.reason = Some(decision.reason.clone());
    event.progress = Some(1.0);
    event.bytes_in = report.bytes_in;
    event.bytes_out = report.bytes_out;
    event.latency_ms = report.latency_ms;
    event
}

fn count(n: usize, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
}

/// Shorten captured stdout to something a toast can show: keep the tail (where
/// errors normally are) and mark the elision so nobody mistakes it for the whole
/// output.
fn clip_for_notification(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let tail: String = {
        let chars: Vec<char> = text.chars().collect();
        chars[chars.len() - limit..].iter().collect()
    };
    format!("…{tail}")
}

/// Binary-unit size for a notification body. Deliberately short: a toast has
/// one line, not a table.
pub fn human_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    let value = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if value < KIB * KIB {
        format!("{:.1} KiB", value / KIB)
    } else if value < KIB * KIB * KIB {
        format!("{:.1} MiB", value / (KIB * KIB))
    } else {
        format!("{:.1} GiB", value / (KIB * KIB * KIB))
    }
}

fn sha256_bytes(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

/// Requirements for a task that was admitted as remote. Present so the control
/// layer can record the same numbers on the coordinator's task.
pub fn requirements_for(prepared: &PreparedTask) -> &TaskRequirements {
    &prepared.profile.requirements
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coordinator::ManifestEntry;
    use mesh_types::{AdmissionOutcome, ClusterId, NodeId, PriorityClass, TaskId, TaskProfile, WorkloadType};
    use std::path::PathBuf;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mesh-offload-{tag}-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn request(cwd: &Path) -> RunRequest {
        RunRequest {
            program: "python".into(),
            args: vec!["train.py".into()],
            cwd: cwd.display().to_string(),
            env: Default::default(),
            timeout_ms: Some(60_000),
            name: Some(" train ".into()),
            inputs: vec!["data/*.csv".into()],
            outputs: Vec::new(),
            memory_bytes: Some(8 * 1024 * 1024 * 1024),
            cpu_millis: Some(2_000),
            gpu_required: Some(true),
            ..Default::default()
        }
    }

    fn prepared(request: &RunRequest) -> PreparedTask {
        PreparedTask {
            profile: TaskProfile {
                task_id: TaskId("task-1".into()),
                cluster_id: ClusterId(String::new()),
                submitter_node_id: NodeId(String::new()),
                workload_type: WorkloadType::Python,
                priority: PriorityClass::Normal,
                requirements: TaskRequirements {
                    cpu_millis: 2_000,
                    memory_bytes: 8 * 1024 * 1024 * 1024,
                    vram_bytes: 0,
                    storage_bytes: 0,
                    gpu_required: true,
                    gpu_backend: None,
                    os_requirements: Vec::new(),
                    arch_requirements: Vec::new(),
                    runtime_id: None,
                    timeout_ms: request.timeout_ms,
                },
                estimated_local_ms: None,
                estimated_remote_ms: None,
                deadline_ms: None,
                max_retries: 0,
                idempotency_key: None,
                created_at_ms: 0,
            },
            declared_defaults: Vec::new(),
        }
    }

    fn decision() -> AdmissionDecision {
        let mut decision = AdmissionDecision::offload("cpu", "6 of 4 cores are already busy");
        decision.outcome = AdmissionOutcome::Offload;
        decision
    }

    fn config(data_dir: &Path) -> AgentConfig {
        let mut config = AgentConfig::default();
        config.data_dir = data_dir.to_path_buf();
        config.max_capture_bytes = 64 * 1024 * 1024;
        config
    }

    #[test]
    fn the_plan_captures_declared_inputs_and_asks_for_no_placement() {
        let cwd = temp_dir("plan");
        std::fs::create_dir_all(cwd.join("data")).unwrap();
        std::fs::write(cwd.join("data/a.csv"), b"a,b\n1,2\n").unwrap();
        std::fs::write(cwd.join("notes.txt"), b"not an input").unwrap();
        let data = temp_dir("plan-data");

        let req = request(&cwd);
        let plan = prepare(&config(&data), "task-1", &req, &prepared(&req), &decision()).unwrap();

        assert_eq!(
            plan.inputs
                .iter()
                .map(|f| f.relative.as_str())
                .collect::<Vec<_>>(),
            vec!["data/a.csv"]
        );
        assert_eq!(plan.submit.payload["inputs"], json!([{"name": "data/a.csv"}]));
        assert_eq!(plan.submit.payload["program"], json!("python"));
        assert_eq!(plan.submit.payload["args"], json!(["train.py"]));
        assert_eq!(plan.submit.payload["outputs"], json!(["**"]));
        assert_eq!(plan.submit.output_paths, vec!["**".to_string()]);
        assert_eq!(plan.output_globs, vec!["**".to_string()]);
        assert!(!plan.submit.schedule);
        assert_eq!(plan.submit.name, "train");
        assert_eq!(plan.submit.workload_type, "python");
        assert_eq!(plan.submit.timeout_ms, Some(60_000));
        assert_eq!(
            plan.submit.requirements.as_ref().unwrap().memory_bytes,
            8 * 1024 * 1024 * 1024
        );
        assert_eq!(
            plan.submit.admission_decision.as_ref().unwrap().outcome,
            AdmissionOutcome::Offload
        );
        assert_eq!(plan.input_bytes(), 8);

        let _ = std::fs::remove_dir_all(&cwd);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn declared_outputs_are_honoured_and_still_ask_for_placement() {
        let cwd = temp_dir("outputs");
        let data = temp_dir("outputs-data");
        let mut req = request(&cwd);
        req.outputs = vec!["frames/*.png".into(), "report.md".into()];
        req.inputs.clear();

        let plan = prepare(&config(&data), "task-1", &req, &prepared(&req), &decision()).unwrap();

        assert_eq!(plan.output_globs, vec!["frames/*.png", "report.md"]);
        assert_eq!(
            plan.submit.payload["outputs"],
            json!(["frames/*.png", "report.md"])
        );
        assert_eq!(plan.submit.output_paths, plan.output_globs);
        assert!(!plan.submit.schedule);

        let _ = std::fs::remove_dir_all(&cwd);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn an_over_budget_workspace_fails_before_a_task_exists() {
        let cwd = temp_dir("budget");
        let data = temp_dir("budget-data");
        std::fs::create_dir_all(cwd.join("data")).unwrap();
        // The declared inputs are what gets captured, so the big file has to be
        // one of them: an ignored file would not count against the budget.
        std::fs::write(cwd.join("data/big.csv"), vec![b'0'; 4096]).unwrap();
        let mut cfg = config(&data);
        cfg.max_capture_bytes = 1024;

        let req = request(&cwd);
        let error = prepare(&cfg, "task-1", &req, &prepared(&req), &decision()).unwrap_err();
        assert!(error.to_string().contains("cap"), "{error}");

        let _ = std::fs::remove_dir_all(&cwd);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn destinations_that_already_match_are_skipped_without_downloading() {
        let cwd = temp_dir("skip");
        std::fs::create_dir_all(cwd.join("frames")).unwrap();
        std::fs::write(cwd.join("frames/same.png"), b"identical").unwrap();
        std::fs::write(cwd.join("frames/differs.png"), b"old").unwrap();

        let manifest = Manifest {
            task_id: "task-2".into(),
            origin_node_id: "node-1".into(),
            outputs: vec![
                ManifestEntry {
                    name: "frames/same.png".into(),
                    sha256: sha256_bytes(b"identical"),
                    size: 9,
                },
                ManifestEntry {
                    name: "frames/differs.png".into(),
                    sha256: sha256_bytes(b"new bytes"),
                    size: 9,
                },
                ManifestEntry {
                    name: "fresh.txt".into(),
                    sha256: sha256_bytes(b"fresh"),
                    size: 5,
                },
            ],
        };

        let plan = plan_downloads(&manifest, &cwd, &[]).unwrap();
        assert_eq!(plan.skipped, vec!["frames/same.png"]);
        assert_eq!(plan.entries.len(), 2);
        assert_eq!(plan.bytes, 9 + 5);

        let _ = std::fs::remove_dir_all(&cwd);
    }

    #[test]
    fn the_pre_run_hash_becomes_the_overwrite_expectation() {
        let cwd = temp_dir("expect");
        std::fs::write(cwd.join("model.bin"), b"old model").unwrap();
        let before = vec![WorkspaceFile {
            relative: "model.bin".into(),
            size: 9,
            sha256: sha256_bytes(b"old model"),
            modified_ms: 0,
        }];
        let manifest = Manifest {
            task_id: "task-3".into(),
            origin_node_id: "node-1".into(),
            outputs: vec![ManifestEntry {
                name: "model.bin".into(),
                sha256: sha256_bytes(b"new model"),
                size: 9,
            }],
        };

        let plan = plan_downloads(&manifest, &cwd, &before).unwrap();
        assert_eq!(plan.entries.len(), 1);
        assert_eq!(
            plan.entries[0].expected_existing_sha256.as_deref(),
            Some(sha256_bytes(b"old model").as_str())
        );

        let _ = std::fs::remove_dir_all(&cwd);
    }

    #[test]
    fn a_traversal_entry_fails_the_whole_plan() {
        let cwd = temp_dir("traversal");
        let manifest = Manifest {
            task_id: "task-4".into(),
            origin_node_id: "node-1".into(),
            outputs: vec![ManifestEntry {
                name: "../escape.txt".into(),
                sha256: sha256_bytes(b"x"),
                size: 1,
            }],
        };

        let error = plan_downloads(&manifest, &cwd, &[]).unwrap_err();
        assert!(error.to_string().contains("../escape.txt"), "{error}");

        let _ = std::fs::remove_dir_all(&cwd);
    }

    #[test]
    fn a_clean_run_is_announced_as_restored_with_its_numbers() {
        let mut report = OffloadReport::failed("");
        report.state = "restored".into();
        report.error = None;
        report.device = Some("Studio-PC".into());
        report.bytes_in = 12 * 1024 * 1024;
        report.bytes_out = 3 * 1024 * 1024;
        report.latency_ms = 1_800;
        report.restore = Some(RestoreReport {
            restored: vec!["a.png".into(), "b.png".into()],
            skipped: vec!["c.png".into()],
            conflicts: Vec::new(),
            failed: Vec::new(),
            complete: true,
        });

        let event = notification_for(&report, &decision(), "task-7", 1_700_000_000_000);
        assert_eq!(event.kind, NotificationKind::Restored);
        assert_eq!(event.event_id, "restored:task-7");
        assert_eq!(event.title, "Restored from Studio-PC");
        assert!(event.body.contains("2 files restored"), "{}", event.body);
        assert!(event.body.contains("1 file already identical"), "{}", event.body);
        assert!(event.body.contains("12.0 MiB in"), "{}", event.body);
        assert!(event.body.contains("3.0 MiB out"), "{}", event.body);
        assert_eq!(event.strategy.as_deref(), Some("remote"));
        assert_eq!(event.progress, Some(1.0));
        assert_eq!(event.bytes_in, 12 * 1024 * 1024);
        assert_eq!(event.bytes_out, 3 * 1024 * 1024);
        assert_eq!(event.latency_ms, 1_800);
    }

    #[test]
    fn a_task_with_nothing_to_bring_back_is_completed_not_restored() {
        let mut report = OffloadReport::failed("");
        report.state = "completed".into();
        report.error = None;
        report.device = Some("ThinkPad".into());

        let event = notification_for(&report, &decision(), "task-8", 0);
        assert_eq!(event.kind, NotificationKind::Completed);
        assert_eq!(event.event_id, "completed:task-8");
        assert!(event.body.contains("no files to bring back"), "{}", event.body);
    }

    #[test]
    fn a_failure_carries_its_reason() {
        let mut report = OffloadReport::failed("the restore hit a conflict");
        report.device = Some("ThinkPad".into());
        report.restore = Some(RestoreReport {
            restored: Vec::new(),
            skipped: Vec::new(),
            conflicts: vec!["report.md".into()],
            failed: Vec::new(),
            complete: false,
        });

        let event = notification_for(&report, &decision(), "task-9", 0);
        assert_eq!(event.kind, NotificationKind::Failed);
        assert_eq!(event.event_id, "failed:task-9");
        assert!(event.body.contains("the restore hit a conflict"), "{}", event.body);
    }

    #[test]
    fn one_offload_yields_one_notification_id() {
        // The whole dedupe contract: the same task never produces two different
        // event ids for the same kind, and a repeated call for the same kind
        // reuses the id the outbox already knows.
        let mut report = OffloadReport::failed("");
        report.state = "restored".into();
        report.error = None;
        let first = notification_for(&report, &decision(), "task-10", 1);
        let second = notification_for(&report, &decision(), "task-10", 2);
        assert_eq!(first.event_id, second.event_id);
        assert_eq!(first.event_id, "restored:task-10");
    }

    #[test]
    fn sizes_are_short_and_binary() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(1023), "1023 B");
        assert_eq!(human_bytes(1024), "1.0 KiB");
        assert_eq!(human_bytes(1024 * 1024), "1.0 MiB");
        assert_eq!(human_bytes(3 * 1024 * 1024 * 1024), "3.0 GiB");
    }

    #[test]
    fn the_workload_name_matches_the_daemon_vocabulary() {
        let cwd = temp_dir("workload");
        let req = request(&cwd);
        let prepared = prepared(&req);
        assert_eq!(workload_type(&prepared), "python");
        let _ = std::fs::remove_dir_all(&cwd);
    }

    /// A killed origin process must still show the user what the remote worker
    /// produced. The tail is kept because errors land at the end of output.
    #[test]
    fn stdout_tail_is_clipped_for_the_notification() {
        let short = "done: 42 files";
        assert_eq!(clip_for_notification(short, 400), short);

        let long: String = (0..2000).map(|i| char::from(b'a' + (i % 26) as u8)).collect();
        let clipped = clip_for_notification(&long, 400);
        assert!(clipped.starts_with('…'), "elision must be marked: {clipped}");
        assert_eq!(clipped.chars().count(), 401);
        // The tail is what survives, not the head.
        assert!(clipped.ends_with(&long[long.len() - 400..]), "kept the wrong end");
    }
}
