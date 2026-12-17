//! Heavy-media adapters: rendering and model training.
//!
//! These are ordinary job adapters, not a separate scheduler. What makes them
//! different from a hash or an echo is that they consume files and produce
//! files, which is why they run inside a task directory and lean on the
//! artifact layer to move those files.
//!
//! Neither adapter invents its result: the frame count comes from the files the
//! renderer wrote, and the training metrics come from the script that actually
//! fitted the model.

use std::path::Path;

use serde_json::{json, Value};

use crate::worker::ExecOutcome;

/// Rendering: one worker renders one part of a frame range.
///
/// Blender gets its documented batch argv (`-b scene -o prefix -F PNG -s -e -a`).
/// Any other renderer must pass `payload.args`, and a mesh client that already
/// knows its own command line can always bypass the template.
pub async fn run_render(
    payload: &Value,
    _timeout_ms: u64,
    work_dir: Option<&Path>,
) -> ExecOutcome {
    let engine = payload
        .get("engine")
        .and_then(|v| v.as_str())
        .unwrap_or("blender")
        .to_string();

    let explicit_args: Vec<String> = payload
        .get("args")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    // A batch shard can send an arbitrary frame list (`frames`), a contiguous
    // range, or a single frame. `frames` wins because it is the explicit one.
    let frames: Vec<u64> = payload
        .get("frames")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_u64()).collect())
        .unwrap_or_default();
    let start = payload
        .get("start")
        .or_else(|| payload.get("frame_start"))
        .and_then(|v| v.as_u64())
        .or_else(|| frames.first().copied())
        .unwrap_or(1);
    let end = payload
        .get("end")
        .or_else(|| payload.get("frame_end"))
        .and_then(|v| v.as_u64())
        .or_else(|| frames.last().copied())
        .unwrap_or(start);

    let format = payload
        .get("format")
        .and_then(|v| v.as_str())
        .unwrap_or("PNG")
        .to_uppercase();
    let ext = match format.as_str() {
        "JPEG" => "jpg",
        "OPEN_EXR" => "exr",
        "WEBP" => "webp",
        _ => "png",
    };

    let output_prefix = payload
        .get("output_prefix")
        .and_then(|v| v.as_str())
        .unwrap_or("frames/frame_")
        .to_string();

    // Non-contiguous frames (a strided shard) are rendered one at a time, since
    // Blender's `-a` only walks a range.
    let jobs: Vec<(u64, u64)> =
        if explicit_args.is_empty() && frames.len() > 1 && !is_contiguous(&frames) {
            frames.iter().map(|f| (*f, *f)).collect()
        } else {
            vec![(start, end)]
        };

    let glob = match output_prefix.rfind('/') {
        Some(idx) if idx > 0 => format!("{}/*.{ext}", &output_prefix[..idx]),
        _ => format!("*.{ext}"),
    };

    // Count what was actually asked for: a contiguous range spans `end - start + 1`
    // frames, a strided list is one job of one frame each.
    let frames_requested: u64 = jobs.iter().map(|(s, e)| e.saturating_sub(*s) + 1).sum();

    let mut rendered: Vec<String> = Vec::new();
    let mut duration_ms = 0u64;

    for (job_start, job_end) in jobs {
        let (program, args) = if !explicit_args.is_empty() {
            (
                payload
                    .get("program")
                    .and_then(|v| v.as_str())
                    .unwrap_or(if engine == "blender" {
                        "blender"
                    } else {
                        "ffmpeg"
                    })
                    .to_string(),
                explicit_args.clone(),
            )
        } else if engine == "blender" {
            let scene = payload
                .get("scene")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            if scene.is_empty() {
                return ExecOutcome {
                    success: false,
                    result: Value::Null,
                    error: Some(
                        "render adapter needs payload.scene (a .blend staged as a task input)"
                            .into(),
                    ),
                };
            }
            let mut args = vec![
                "-b".to_string(),
                scene.to_string(),
                "-o".to_string(),
                render_prefix(work_dir, &output_prefix),
                "-F".to_string(),
                format.clone(),
                "-s".to_string(),
                job_start.to_string(),
                "-e".to_string(),
                job_end.to_string(),
            ];
            if let Some(engine_id) = payload.get("render_engine").and_then(|v| v.as_str()) {
                args.push("-E".to_string());
                args.push(engine_id.to_string());
            }
            args.push("-a".to_string());
            (
                payload
                    .get("program")
                    .and_then(|v| v.as_str())
                    .unwrap_or("blender")
                    .to_string(),
                args,
            )
        } else {
            return ExecOutcome {
                success: false,
                result: Value::Null,
                error: Some(format!(
                    "render engine `{engine}` needs payload.args; only blender has a built-in argv"
                )),
            };
        };

        let job = mesh_runtime_render::RenderJob {
            output_glob: glob.clone(),
            job_id: payload
                .get("job_id")
                .and_then(|v| v.as_str())
                .unwrap_or("render-job")
                .to_string(),
            frame_range: mesh_runtime_render::FrameRange::new(job_start, job_end)
                .unwrap_or(mesh_runtime_render::FrameRange {
                    start: job_start,
                    end: job_end,
                }),
            output_path: work_dir
                .map(Path::to_path_buf)
                .unwrap_or_else(|| std::path::PathBuf::from(".")),
            render_engine: engine.clone(),
        };

        match mesh_runtime_render::RenderExecutor::execute_in(
            &job,
            &program,
            &args,
            work_dir,
            Some(&glob),
        )
        .await
        {
            Ok(result) => {
                duration_ms += result.duration_ms;
                for path in result.output_files {
                    rendered.push(path.to_string_lossy().replace('\\', "/"));
                }
            }
            Err(e) => {
                return ExecOutcome {
                    success: false,
                    result: json!({
                        "engine": engine,
                        "frames_rendered": rendered.len(),
                        "frames_requested": end.saturating_sub(start) + 1,
                        "output_files": rendered,
                    }),
                    error: Some(e.to_string()),
                };
            }
        }
    }

    rendered.sort();
    rendered.dedup();

    if rendered.is_empty() {
        return ExecOutcome {
            success: false,
            result: json!({ "engine": engine, "frames_rendered": 0 }),
            error: Some(format!(
                "the renderer exited 0 but wrote no `{glob}` files in the task directory"
            )),
        };
    }

    ExecOutcome {
        success: true,
        result: json!({
            "engine": engine,
            "frames_requested": frames_requested,
            "frames_rendered": rendered.len(),
            "output_files": rendered,
            "glob": glob,
            "duration_ms": duration_ms,
        }),
        error: None,
    }
}

fn is_contiguous(frames: &[u64]) -> bool {
    frames.windows(2).all(|w| w[1] == w[0] + 1)
}

/// Blender resolves a relative `-o` prefix against the scene it loaded, not the
/// process working directory: `-o frames/frame_` with the scene in a temp
/// directory wrote to `C:\frames\frame_0001.png`. That would put the frames
/// outside the task directory, where neither the frame count nor the artifact
/// collector can see them. So the prefix handed to Blender is made absolute
/// inside the task directory; the glob stays relative, because the collector
/// walks the task directory.
fn render_prefix(work_dir: Option<&Path>, prefix: &str) -> String {
    let already_absolute = Path::new(prefix).is_absolute()
        || prefix.starts_with('/')
        || prefix.starts_with('\\');
    match work_dir {
        Some(dir) if !already_absolute => dir.join(prefix).to_string_lossy().replace('\\', "/"),
        _ => prefix.to_string(),
    }
}

/// A real training run on a real dataset, sliced per shard.
///
/// `payload.dataset` is `sklearn:<name>` (the built-in datasets) or
/// `csv:<path>` for a file staged into the task. Each shard trains on its own
/// slice of the training rows and writes `model.joblib` (or `model.pt`) plus
/// `metrics.json`, which the artifact layer collects.
///
/// The slice is strided by default (`MESH_SHARD_MODE=stride`) so every shard
/// sees every class; a contiguous slice of a label-ordered dataset would leave
/// each shard with a different label space, and the shard models could not be
/// averaged or compared. `shard_mode: "contiguous"` is available for datasets
/// where row order is already interleaved.
///
/// `payload.code` replaces the built-in trainer for projects that bring their
/// own script; the parameters below are then passed as `MESH_*` env vars.
pub async fn run_train(
    payload: &Value,
    timeout_ms: u64,
    work_dir: Option<&Path>,
) -> ExecOutcome {
    let mut exec = mesh_runtime_python::PythonExecutor::new(timeout_ms);
    if let Some(dir) = work_dir {
        exec = exec.with_current_dir(dir);
    }
    for (key, value) in payload
        .get("env")
        .and_then(|v| v.as_object())
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
    {
        exec = exec.with_env(key, value);
    }

    let result = if let Some(code) = payload.get("code").and_then(|v| v.as_str()) {
        exec.run_code(code).await
    } else {
        let text = |key: &str, default: &str| {
            payload
                .get(key)
                .and_then(|v| v.as_str())
                .unwrap_or(default)
                .to_string()
        };
        let number = |key: &str, default: u64| {
            payload
                .get(key)
                .and_then(|v| v.as_u64())
                .unwrap_or(default)
        };
        let runner = exec
            .with_env("MESH_DATASET", text("dataset", "sklearn:digits"))
            .with_env("MESH_MODEL", text("model", "mlp"))
            .with_env("MESH_EPOCHS", number("epochs", 40).to_string())
            .with_env(
                "MESH_SHARD_INDEX",
                number("shard_index", 0).to_string(),
            )
            .with_env(
                "MESH_SHARD_COUNT",
                number("shard_count", 1).max(1).to_string(),
            )
            .with_env("MESH_SHARD_MODE", text("shard_mode", "stride"))
            .with_env(
                "MESH_LR",
                payload
                    .get("learning_rate")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.01)
                    .to_string(),
            )
            .with_env("MESH_SEED", number("seed", 0).to_string());
        runner.run_code(TRAIN_SCRIPT).await
    };

    match result {
        Ok(r) => {
            let success = r.exit_code == 0;
            ExecOutcome {
                success,
                result: json!({
                    "exit_code": r.exit_code,
                    "stdout": crate::worker::truncate(&r.stdout),
                    "stderr": crate::worker::truncate(&r.stderr),
                    "duration_ms": r.duration_ms,
                }),
                error: if success {
                    None
                } else {
                    Some(format!("training exited with {}", r.exit_code))
                },
            }
        }
        Err(e) => ExecOutcome {
            success: false,
            result: Value::Null,
            error: Some(e.to_string()),
        },
    }
}

/// The built-in trainer. Reads `MESH_*` from the environment so one script
/// serves every shard; writes `model.*` and `metrics.json` into the cwd.
const TRAIN_SCRIPT: &str = r#"
import json, os, sys, time

dataset = os.environ.get("MESH_DATASET", "sklearn:digits")
model_kind = os.environ.get("MESH_MODEL", "mlp")
epochs = int(os.environ.get("MESH_EPOCHS", "40"))
shard = int(os.environ.get("MESH_SHARD_INDEX", "0"))
shards = max(1, int(os.environ.get("MESH_SHARD_COUNT", "1")))
lr = float(os.environ.get("MESH_LR", "0.01"))
seed = int(os.environ.get("MESH_SEED", "0"))

started = time.time()

if dataset.startswith("sklearn:"):
    name = dataset.split(":", 1)[1]
    from sklearn import datasets as skd
    loader = getattr(skd, "load_" + name, None)
    if loader is None:
        print(f"unknown sklearn dataset: {name}", file=sys.stderr)
        sys.exit(2)
    bunch = loader()
    X, y = [list(map(float, row)) for row in bunch.data], list(bunch.target)
elif dataset.startswith("csv:"):
    import csv
    path = dataset.split(":", 1)[1]
    rows = list(csv.reader(open(path, newline="")))
    header, body = rows[0], [r for r in rows[1:] if r]
    X = [[float(v) for v in r[:-1]] for r in body]
    labels = sorted({r[-1] for r in body})
    index = {label: i for i, label in enumerate(labels)}
    y = [index[r[-1]] for r in body]
    print("csv rows=%d features=%d classes=%d" % (len(X), len(header) - 1, len(labels)))
else:
    print("unsupported dataset: %s" % dataset, file=sys.stderr)
    sys.exit(2)

# A 20% hold-out that every shard computes identically, so a shard model and a
# merged model are scored on rows none of them trained on. Rows are selected by
# index, not by label, so the hold-out and every shard keep all the classes.
n = len(X)
holdout_rows = [i for i in range(n) if i % 5 == 4]
train_rows = [i for i in range(n) if i % 5 != 4]
test_X = [X[i] for i in holdout_rows]
test_y = [y[i] for i in holdout_rows]

shard_mode = os.environ.get("MESH_SHARD_MODE", "stride")
if shard_mode == "contiguous":
    m = len(train_rows)
    lo = m * shard // shards
    hi = m * (shard + 1) // shards
    chosen = train_rows[lo:hi]
else:
    # Strided slices: every shard sees every class, which is what makes the
    # shard models averageable and comparable. Contiguous slices of a
    # label-ordered dataset would each see only part of the label space.
    chosen = train_rows[shard::shards]

X = [X[i] for i in chosen]
y = [y[i] for i in chosen]
if not X:
    print("shard %d/%d is empty; increase shard_count or reduce shards" % (shard, shards), file=sys.stderr)
    sys.exit(3)
print("shard %d/%d mode=%s rows=%d holdout=%d features=%d" % (
    shard, shards, shard_mode, len(X), len(test_X), len(X[0])))

if model_kind == "torch":
    import torch
    torch.manual_seed(seed)
    Xt = torch.tensor(X, dtype=torch.float32)
    yt = torch.tensor(y, dtype=torch.long)
    classes = int(yt.max()) + 1
    model = torch.nn.Sequential(
        torch.nn.Linear(Xt.shape[1], 64), torch.nn.ReLU(),
        torch.nn.Linear(64, classes),
    )
    opt = torch.optim.Adam(model.parameters(), lr=lr)
    loss_fn = torch.nn.CrossEntropyLoss()
    for epoch in range(epochs):
        opt.zero_grad()
        loss = loss_fn(model(Xt), yt)
        loss.backward()
        opt.step()
    with torch.no_grad():
        acc = float((model(Xt).argmax(1) == yt).float().mean().item())
        test_acc = (
            float((model(torch.tensor(test_X, dtype=torch.float32)).argmax(1)
                   == torch.tensor(test_y, dtype=torch.long)).float().mean().item())
            if test_X else None
        )
    torch.save(model.state_dict(), "model.pt")
    metrics = {"framework": "torch", "final_loss": float(loss.item()),
               "train_accuracy": acc, "test_accuracy": test_acc}
    artifact = "model.pt"
else:
    from sklearn.neural_network import MLPClassifier
    from sklearn.linear_model import LogisticRegression
    if model_kind == "logreg":
        model = LogisticRegression(max_iter=max(100, epochs * 10), random_state=seed)
        n_iter = model.fit(X, y) and getattr(model, "n_iter_", 0)
    else:
        model = MLPClassifier(hidden_layer_sizes=(64,), max_iter=epochs,
                              random_state=seed, learning_rate_init=lr)
        model.fit(X, y)
        n_iter = model.n_iter_
    acc = float(model.score(X, y))
    test_acc = float(model.score(test_X, test_y)) if test_X else None
    import joblib
    joblib.dump(model, "model.joblib")
    metrics = {"framework": "sklearn", "train_accuracy": acc,
               "test_accuracy": test_acc,
               "n_iter": int(n_iter) if isinstance(n_iter, int) else int(max(n_iter))}
    artifact = "model.joblib"

metrics.update({
    "dataset": dataset,
    "model": model_kind,
    "shard_index": shard,
    "shard_count": shards,
    "shard_mode": shard_mode,
    "rows": len(X),
    "holdout_rows": len(test_X),
    "classes": len(set(y)),
    "epochs": epochs,
    "learning_rate": lr,
    "artifact": artifact,
    "duration_s": round(time.time() - started, 2),
})
with open("metrics.json", "w") as fh:
    json.dump(metrics, fh, indent=2)
print(json.dumps(metrics))
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_render_prefix_is_rooted_in_the_task_dir() {
        let dir = Path::new("C:/tmp/mesh-tasks/task-1");
        assert_eq!(
            render_prefix(Some(dir), "frames/frame_"),
            "C:/tmp/mesh-tasks/task-1/frames/frame_"
        );
        // No task directory (the in-process executor): hand it through untouched.
        assert_eq!(render_prefix(None, "frames/frame_"), "frames/frame_");
        // An absolute prefix is the caller's choice and is never rewritten.
        assert_eq!(render_prefix(Some(dir), "C:/abs/frame_"), "C:/abs/frame_");
    }
}

