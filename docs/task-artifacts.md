# Task artifacts: getting real files in and out of a job

A task result used to be JSON only. That is enough for a hash or a model answer,
and it is not enough for anything that consumes or produces files: a render needs
its `.blend`, a training run produces weights, a video job produces an `.mp4`.
This document is the contract for those files. It was written on 2026-11-18
against the running release build, and every example in it was executed through
`mesh-desktop.exe` on this host.

**The one-sentence version:** the coordinator owns a per-task directory with two
roles (`in`, `out`), a task declares inputs by name and outputs by glob, the
worker stages the inputs into a private working directory, runs the job there,
and uploads every file that matches an output glob — so a task's products land
back on the device that submitted it, whether it renders frames or trains a
model.

---

## 1. Where the files live

```
<db_dir>/artifacts/<task_id>/in/    inputs, as declared by the submitter
<db_dir>/artifacts/<task_id>/out/   products, as collected from the worker
```

`<db_dir>` is the directory holding the SQLite database, so a backup of the data
directory carries the rendered frames and the checkpoints with it
(`AppState::open`, `state.rs`). For the desktop application that is
`%APPDATA%\com.meshcompute.app\artifacts\…`; for the standalone daemon it is
whatever `--db` points at.

Rules the store enforces (`artifacts.rs`):

| Rule | Why |
|---|---|
| Names are relative and `/`-separated | `../x`, `a/../../b` and `C:/windows/x` are rejected, not followed. A task cannot read the host through its own artifact path. |
| 512 MiB per file (`MAX_ARTIFACT_BYTES`) | A worker must not be able to fill the coordinator's disk with one job. The limit applies to staged inputs and to uploaded outputs. |
| `role` is `in` or `out` | Anything else is a 400. There is no third namespace to hide files in. |
| Paths are validated per component | `safe_relative` normalises `\` to `/` and refuses traversal; the on-disk name is the name the API returns. |

The store is intentionally dumb: bytes in, bytes out, keyed by
`(task_id, role, name)`. All of the meaning — what a file is for, which task
produced it — lives in the task record and in the payload.

## 2. The worker's side of the contract

The worker does not run a job inside its own installation directory. For every
task it claims (`worker.rs`, `run_loop`):

1. `transfer::prepare_work_dir(task_id)` creates `%TEMP%\mesh-tasks\<task_id>`
   and **deletes it first**, so no file from an earlier attempt can satisfy a
   later glob.
2. `transfer::download_inputs` fetches every name in `payload.inputs` from
   `/api/v1/tasks/:id/artifacts/in/<name>` into that directory. A missing input
   is a task failure before the job starts — a render must not be able to
   "succeed" because its scene was absent.
3. The adapter runs with that directory as its working directory, so a job can
   write `model.joblib` or `frames/frame_0001.png` and mean it.
4. `transfer::upload_outputs` walks the directory, matches every file against
   `payload.outputs`, and PUTs each match to the `out` role. This happens even
   when the job failed, because a partial frame range is useful evidence.
5. The task directory is removed after the run; the durable copies are the
   artifacts on the coordinator.

The upload list is reported in the task result as `result.artifacts`, so a
client can see what was collected without a second request:

```json
"result": {
  "exit_code": 0,
  "artifacts": [
    { "name": "frames/frame_0001.png", "bytes": 123185,
      "url": "/api/v1/tasks/task-4a36…/artifacts/out/frames/frame_0001.png" }
  ]
}
```

### A note on renderer output prefixes

Blender resolves a relative `-o` prefix against the **scene**, not the process
working directory: with the scene in a temp directory, `-o frames/frame_` wrote
`C:\frames\frame_0001.png`. That is outside the task directory, where neither
the frame count nor the collector can see it. `run_render` therefore passes an
absolute prefix rooted in the work directory and keeps the declared glob
relative (`adapters.rs::render_prefix`, covered by a unit test). Any other
renderer is the caller's argv, so the caller is responsible for the same rule.

## 3. Declaring inputs

`payload.inputs` is an array. Four shapes are accepted (`state.rs::stage_inputs`):

| Shape | Meaning |
|---|---|
| `"scene.blend"` | A path on the **coordinator's** filesystem if it exists; otherwise the name of a file the client already uploaded to `in/`. |
| `{"name": "scene.blend", "path": "D:/work/scene.blend"}` | Explicit pair: stage this file under this name. `file` is accepted as an alias for `path`. |
| `{"name": "scene.blend"}` | Already-uploaded name, no local path. |
| `{"from_task": "task-…", "name": "model.joblib", "as": "shard0.joblib"}` | Reuse another task's **output** as this task's input, optionally renaming it. |

Staging happens inside `submit_task`, before the task can be scheduled, and the
stored payload keeps only the resolved names. That is deliberate: the worker
downloads exactly what the coordinator accepted, and there is no second lookup
that could resolve differently later.

A local path wins over an already-uploaded file of the same name, so a stale
upload cannot shadow a fresh path. If neither exists, the task still submits —
the failure arrives when the worker tries to stage, and the error names the file
instead of the job silently running without it.

`as` exists because two shards of one batch both write `model.joblib`. Without a
rename the second staged copy would overwrite the first, and a merge task would
average a model with itself.

## 4. Declaring outputs

`payload.outputs` is an array of globs relative to the task directory:

```json
"outputs": ["frames/*.png", "model.joblib", "metrics.json"]
```

The matcher is small on purpose (`artifacts.rs::glob_match`):

| Pattern | Matches |
|---|---|
| `*` | Any run of characters **inside one path segment** |
| `?` | One character inside a segment |
| `**` | Zero or more whole segments |

So `frames/*.png` does not match `frames/sub/frame_0001.png`, while
`**/*.png` does; `frame_????.png` matches `frame_0007.png` and not
`frame_00007.png`. Directories are never uploaded, only files. An empty or
absent `outputs` means nothing is collected — the task result is JSON only.

Names are preserved relative to the task directory, which is why the collected
frame is `out/frames/frame_0001.png` and not `out/frame_0001.png`.

## 5. Reading the products back

| Request | Returns |
|---|---|
| `GET /api/v1/tasks/:id/artifacts` | `{ "task_id": …, "artifacts": [ {name, bytes, role, url}, … ] }`, sorted by role then name |
| `GET /api/v1/tasks/:id/artifacts/:role/*name` | The file body with a type inferred from the extension and `Content-Disposition: attachment` |
| `PUT /api/v1/tasks/:id/artifacts/:role/*name` | Store a file body (this is what the worker uses; a client can use it to pre-upload an input) |

A task view also carries `artifacts`, so one `GET /api/v1/tasks/:id` is enough to
see both the outcome and the files.

```powershell
$b = 'http://127.0.0.1:8080'
Invoke-RestMethod "$b/api/v1/tasks/$id/artifacts" |
  Select-Object -ExpandProperty artifacts |
  Format-Table role, name, bytes
Invoke-WebRequest "$b/api/v1/tasks/$id/artifacts/out/frames/frame_0001.png" -OutFile frame_0001.png
```

Spaces in names are percent-encoded for transfer (`transfer.rs::encode_path`), so
`my scene.blend` is fetchable as `my%20scene.blend` while the stored name keeps
its space.

## 6. Fan-out: one endpoint for frames, shards and sweeps

Rendering a range, training on data shards and sweeping hyper-parameters are the
same problem: one job description, many instances that differ in a few fields.
`POST /api/v1/tasks/batch` submits them together:

```json
{
  "name": "blender ring",
  "workload_type": "render",
  "payload": {
    "engine": "blender",
    "scene": "mesh-scene.blend",
    "output_prefix": "frames/frame_",
    "inputs": ["C:/Users/sb791/AppData/Local/Temp/opencode/mesh-scene.blend"],
    "outputs": ["frames/*.png"]
  },
  "shards": [ { "start": 1, "end": 4 }, { "start": 5, "end": 8 } ],
  "timeout_ms": 900000
}
```

Each shard object is merged over the template (**top level only**, so an `env`
override replaces the whole `env` object), and every resulting payload gets
`shard_index` and `shard_count`. The response lists one task per shard with its
own `task_id` and placement. Limits: at least one shard, at most 512.

The inbox accepts the same shape — a job file with a `shards` array fans out
identically (`jobs.rs`), which is how the admin path submits work without a
form.

### 6.1 A framework job uses the same contract

Nothing about the artifact layer is specific to rendering or training. A Hadoop
job stages its corpus as an input and declares its output directory:

```json
{ "name": "hadoop wordcount", "workload_type": "hadoop", "timeout_ms": 600000,
  "payload": {
    "jar": "C:\\mesh-frameworks\\hadoop-3.4.3\\share\\hadoop\\mapreduce\\hadoop-mapreduce-examples-3.4.3.jar",
    "args": ["wordcount", "corpus.txt", "out"],
    "inputs": [{ "name": "corpus.txt", "path": "C:\\work\\corpus.txt" }],
    "outputs": ["out/*"],
    "env": { "HADOOP_HOME": "C:\\mesh-frameworks\\hadoop-3.4.3",
             "JAVA_HOME": "C:\\mesh-frameworks\\jdk21" },
    "path_prepend": ["C:\\mesh-frameworks\\hadoop-3.4.3\\bin", "C:\\mesh-frameworks\\jdk21\\bin"]
  } }
```

`hadoop jar … wordcount corpus.txt out` runs with the task directory as its cwd,
so the relative paths resolve inside it. Measured (`task-ea2a2b36…`): 1 map
split, 316 input records, 2,628 map output records, 1,261 reduce groups, and a
collected `out/part-r-00000` whose 1,261 word counts matched an independent count
exactly.

Two consequences worth knowing:

- **The glob is literal.** `out/*` collects everything Hadoop left there,
  including `_SUCCESS` and its Windows `.crc` checksum files. That is honest —
  those files were produced — but a client that wants only the data should glob
  `out/part-*`.
- **The engine is the caller's.** The adapter builds the argv; it does not know
  what a MapReduce job is. If the toolchain needs its own environment, that comes
  from `payload.env` and `payload.path_prepend`.

## 7. What this bought, measured

Full numbers and the independent verification are in
[`mesh-task-matrix.md`](mesh-task-matrix.md). In short:

| Job | Shards | Result |
|---|---|---|
| Blender render, 8 frames, 480×270, Cycles CPU | 2 (frames 1–4, 5–8) | 8 PNGs in `out/frames/`, 122–124 KB each, all distinct and pixel-identical to a standalone render |
| Blender render, frames `[2, 6]` (non-contiguous) | 1 | `frames_requested: 2`, `frames_rendered: 2`, both pixel-identical to standalone renders |
| MLP training on `sklearn:digits` | 2 strided | 719 rows/shard, 10 classes, held-out accuracy 0.9638 / 0.9582 |
| Merge of both shard models | 1 | soft-vote ensemble 0.97493 accuracy, 0.97338 macro-F1, reproduced outside the mesh |
| Hadoop 3.4.3 WordCount, 17 KB corpus | 1 | 1,261 reduce groups; `part-r-00000` matched an independent count exactly |
| Dask 2026.8.0 cluster inside a task | 1 | 2 worker processes, 8 units, checksum `720471.913796` |
| Ray 2.60.0 runtime inside a task | 1 | 1 node / 2 CPUs, 8 tasks + 1 actor, same checksum |

The failure mode worth remembering is also measured: naive weight averaging of
the two shards scored **0.7103** because they started from different random
initializations. Re-running with a shared seed raised the same merge to
**0.9582** without changing a line of code. Averaging weights is only meaningful
when the hidden units correspond; soft voting does not care.

### The shard slice matters, and the data can hide it

`payload.shard_mode` is `stride` by default: every shard takes every n-th
training row. The reason was measured on the same 1,797 rows twice. As
`sklearn:digits` loads them (interleaved labels), a contiguous split still saw
all ten digits and scored 0.9554 / 0.9276. Staged as a CSV **sorted by label**,
contiguous shards saw 5 and 6 classes and scored **0.4986 / 0.5655** on the
shared hold-out, while strided shards on the identical file scored
**0.9638 / 0.9777**. A shard that never saw a class cannot be scored on it, so
`stride` is the safe default and `contiguous` is opt-in for data whose row order
is already mixed.

## 8. Limits, stated plainly

- **One device today.** Both shards ran on `Administrator` because it is the only
  native node online. The artifact path is device-neutral, but cross-device
  transfer has not been measured here yet.
- **Browser workers cannot render or train.** They run `web`/`js` only; a frame
  or a checkpoint needs a native worker with the toolchain installed.
- **No streaming.** A file is uploaded when the task finishes, so an hour-long
  render shows progress in the task record but not as partial frames.
- **No deduplication.** Two tasks that stage the same 100 MB scene store it
  twice.
- **512 MiB per artifact.** Bigger checkpoints or EXR sequences need chunking,
  which does not exist yet.
