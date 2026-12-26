# Task matrix: real work of every kind through the mesh

Everything below was executed by the running daemon (`mesh-desktop.exe`,
release build, 2026-11-18) and is the daemon's own recorded output. Nothing is a
fixture: no task returned a canned value, and the independent checks were run
outside the mesh on the same machine afterwards.

## What "offload" means here

A task is a **job descriptor**, not a migrated process. The coordinator plans
it, a worker claims it, an adapter executes it (`native`, `python`, `llm`,
`web`, `render`, `train`, `spark`, `ray`, `hadoop`, `docker`), and the result is
written back to the task record. The device that submitted the task owns that
record (`submitted_by` / `submitted_by_name`), which is what the worker page and
the desktop task panel display.

A result is not only JSON. A task can name files to bring in and globs to bring
back; those travel through the artifact store described in
[`task-artifacts.md`](task-artifacts.md). That is what makes a render, a training
run or a video job a normal task instead of a special case.

Work enters the system from the inbox folder, not from a form:

```json
{ "name": "spark-pi", "workload_type": "spark", "priority": "normal",
  "timeout_ms": 600000, "payload": { ... } }
```

dropped into `%APPDATA%\com.meshcompute.app\inbox\`. The watcher submits it and
moves the file to `done/`, so nothing runs twice.

## Results

| Task | Kind | Worker | State | Time | Output |
|---|---|---|---|---|---|
| `native-echo` | `native` | Administrator | COMPLETED | 720 ms | `mesh-native-ok` / `second-line` |
| `python-sha` | `python` | Administrator | COMPLETED | 1025 ms | `2f3bf7d3…ddb41`, `python 3.14.7`, `AMD64` |
| `llm-math` | `llm` | Administrator | COMPLETED | 2136 ms | `1517` from `qwen3-4b` |
| `native-missing` | `native` | Administrator | FAILED | 3847 ms | `'definitely-not-a-real-program' is not recognized…` |
| `spark-missing-tool` | `spark` | Administrator | FAILED | 1 ms | `spark adapter could not start 'spark-submit'…` |

### Independent verification

- `python-sha` returned
  `2f3bf7d3e4a76a85dfbc4aa65b67b8f74c165c7974671744dd9fba6bb79ddb41` for
  `sha256(b"0" + b"1" + … + b"199999")`. Recomputed with CPython on the same
  machine: identical. The daemon did not shortcut it.
- `llm-math` asked `37 * 41` and the model answered `1517`, which is correct.
  Real allocation from the server: 31 prompt + 5 completion tokens, model
  `qwen3-4b`, endpoint `http://127.0.0.1:11434`.
- The two failures are honest: a missing binary gives the OS error from the
  adapter, not a generic "task failed".

## What each kind proves

| Kind | What the mesh actually does |
|---|---|
| `native` | Runs a command line through the native executor and returns exit code, stdout, stderr and duration. |
| `python` | Runs Python source (or a file with args) on the worker's interpreter. |
| `llm` | Calls the configured model endpoint from the worker, so the model can live on a different device than the caller. |
| `web` / `js` | Ships `payload.js` to a browser worker, executes it there, returns JSON. |
| `render` | Runs Blender (or a caller-supplied argv) on a frame range in the task directory and counts the frames that exist on disk afterwards. |
| `train` | Runs the built-in trainer (sklearn MLP or torch) on one slice of a dataset and writes the weights plus `metrics.json`. |
| `spark` | Builds `spark-submit [--master] [--class] [--conf] [--jars] <app> [args]` and returns the real job output. |
| `ray` | Builds `ray job submit --address A -- <command>` against a live Ray cluster. |
| `hadoop` | Builds `hadoop jar <jar> [main] [args]` against a real Hadoop installation. |
| `docker` | Builds `docker run --rm [-v]… [-e]… <image> [args]`. Untested here: this machine has no Docker and no WSL2. |

## Artifact-backed work: a render and a training run, with files

The jobs above prove the adapters answer. They do not prove a task can consume a
file and hand one back, which is what rendering and training actually are. The
contract for that is [`task-artifacts.md`](task-artifacts.md); this section is the
measured result of using it.

The scene is real and reproducible: `make_scene.py` builds
`mesh-scene.blend` (161,911 B) with a keyframed torus, six emissive spheres, a
tracked camera, Cycles on CPU, 24 samples, 480×270, frames 1–8. Both batch jobs
were submitted through `POST /api/v1/tasks/batch` with the scene staged as an
input and `frames/*.png` / `model.joblib` + `metrics.json` declared as outputs.

| Task | Kind | Worker | Shard | State | Wall | Product |
|---|---|---|---|---|---|---|
| `task-4a3641aa…` | `render` | Administrator | frames 1–4 | COMPLETED | 15 s | 4 PNGs, 123–124 KB each |
| `task-4427defc…` | `render` | Administrator | frames 5–8 | COMPLETED | 13 s | 4 PNGs, 122–124 KB each |
| `task-9b8d2bd9…` | `train` | Administrator | stride 0/2, seed 0 | COMPLETED | 3.1 s | `model.joblib` 162,976 B, `metrics.json` |
| `task-a5e9dcf9…` | `train` | Administrator | stride 1/2, seed 1 | COMPLETED | 17.2 s | `model.joblib` 162,976 B, `metrics.json` |
| `task-a1fcfe41…` | `python` (merge) | Administrator | — | COMPLETED | 16 s | `ensemble.json` + 2 member models |
| `task-dca016bc…` | `render` | Administrator | frames `[2, 6]` | COMPLETED | 25 s | 2 PNGs, `frames_requested: 2`, `frames_rendered: 2` |

The second training shard took 17.2 s against the first's 3.1 s because it
started while the second render shard was still holding the CPU; the training
itself is ~3 s. Both shards reported `train_accuracy` 1.0 on their own rows, so
the interesting number is the one they never saw:

| Shard | Rows | Classes seen | Hold-out rows | `test_accuracy` |
|---|---|---|---|---|
| 0 | 719 | 10 | 359 | 0.96379 |
| 1 | 719 | 10 | 359 | 0.95822 |

### The merge, and the number that looks like a bug

The merge task pulled both shards' weights in with
`{"from_task": …, "name": "model.joblib", "as": "shard0.joblib"}`, averaged them,
and scored the result on the same deterministic hold-out (rows where
`index % 5 == 4`, which neither shard trained on):

| Merge | Shard seeds | Shard agreement | Naive weight average | Soft-vote ensemble |
|---|---|---|---|---|
| `task-a1fcfe41…` | 0, 1 | 0.94708 | **0.71031** | 0.97493 |
| `task-3423ee2c…` | 0, 0 | 0.95543 | **0.95822** | 0.97493 |

Averaging two 96% models gave 71%. That is not a bug in the transfer or the
merge: it is permutation symmetry. Two MLPs initialized from different random
weights learn the same function with their hidden units in a different order, so
adding their weight matrices adds unrelated features. Re-running both shards
from the **same seed** — the only change — raised the weight average to **95.8%**,
within a point of either member.

The merged model this task publishes is the other option: a soft-vote ensemble,
which needs no correspondence between members and beats both of them (97.49%
accuracy, 0.97338 macro-F1). It is stored as a manifest plus the member files,
not one opaque pickle, so loading it is `joblib.load` per member and one mean.

### Independent verification (outside the mesh)

- **Frames.** A standalone Blender render of frame 1 was compared with the
  mesh's frame 1 and with a second standalone render. All three are
  **pixel-identical**: max channel difference 0 over all 129,600 pixels. The PNG
  bytes differ only in `tEXt` chunks (`Date`, `RenderTime`, `cycles.ViewLayer.*`);
  every `IDAT` chunk is byte-identical. The mesh rendered exactly what local
  Blender renders, and the difference was metadata, not pixels.
- **Model.** `ensemble.json` and both member models were downloaded with plain
  HTTP and scored by a separate Python process: **0.97493** accuracy and
  **0.973379** macro-F1, exactly the numbers the task reported; the members
  score 0.963788 and 0.958217 individually. The mesh did not round or invent the
  result.

### What the frame count proves

`run_render` reports the frames it can see on disk after the renderer exits, not
the frames it asked for. A renderer that exits 0 without writing files is a
failed task, and a shard that wrote some frames reports those. That is why the
batch could be split into 1–4 and 5–8 and still be checkable: eight distinct
files exist, each differing from its neighbour as the torus rotates (mean
absolute difference per consecutive pair: 0.89, 2.00, 2.52, 4.70, 5.85, 2.67,
1.73).

A second render task exercised the non-contiguous path: `frames: [2, 6]`
(`task-dca016bc…`). It reported `frames_requested: 2`, `frames_rendered: 2`, and
the two files were compared with standalone Blender renders of the same frames:
**max channel difference 0 over 129,600 pixels, zero differing pixels**, while
frame 2 and frame 6 differ from each other (mean absolute difference 8.87). The
requested count is now computed from the jobs actually run, so a strided list is
not mistaken for the span between its first and last element.

## Per-task environment (why the adapters carry env)

Real toolchains conflict on one machine:

- Spark 4.3 needs JDK 17+; Hadoop 3.3 is built for JDK 8/11.
- Both need `HADOOP_HOME` plus `winutils.exe` on Windows.
- Spark refuses a hostname containing `_`, which is exactly what this laptop is
  called (`VELMURUGAN_J`), so it needs `SPARK_LOCAL_HOSTNAME=localhost`.

So a framework task may carry:

```json
"path_prepend": ["C:\\mesh-frameworks\\spark-4.3.0-bin-hadoop3\\bin"],
"env": { "JAVA_HOME": "...", "SPARK_LOCAL_HOSTNAME": "localhost" }
```

The adapter applies these to that child process only. No global environment is
mutated, and two tasks can use two different JDKs at the same time.

## The browser worker, measured

A Poco phone (Android, Chrome 157, 8 threads, rtt 126 ms) joined room `vel` from
`http://<lan-ip>:8080/worker` and registered as a `WORKER` with `runtimes: ["web"]`.
Placement is decided on that list, not on "any online node": the `web` task below
sat in `PENDING` with `plan_reason: "waiting for a browser worker on this network"`
while the desktop's native node was idle, and was claimed within 200 ms of the
phone registering.

| Task | Run by | Inside | Product |
|---|---|---|---|
| `task-66849d99…` | `Poco` (browser) | 210 ms | primes below 10⁶ = **78,498**, last prime **999,983**, `fnv1a-32("mesh-compute") = 8947f90c` |

Both numbers were recomputed outside the mesh and matched exactly; the browser
returned `navigator.hardwareConcurrency = 8` and its real user-agent, so the
result is attributable to the device that produced it.

### What a browser worker cannot do, and the failure that teaches it

The page is served over plain HTTP on a LAN address, which is **not a secure
context**. `crypto.subtle` is `undefined`, so the first version of this task
(hashing with `crypto.subtle.digest`) failed with:

```
Cannot read properties of undefined (reading 'digest')
```

That is the honest outcome — a clear failure, not a wrong hash. The same origin
rule withholds service workers, `SharedArrayBuffer`, WebUSB and the rest of the
privileged APIs. Browser tasks are therefore for pure computation and I/O over
`fetch`; anything needing platform APIs of that kind has to run on a native
worker. The v2 task reports `secure_context` and `typeof crypto.subtle` in its
own payload, so the limitation is visible from the phone rather than inferred.

## Framework jobs: Dask, Ray and Hadoop, through the mesh

These were submitted as ordinary tasks and executed by the daemon
(`mesh-desktop.exe`, release build, 21:02–21:04 on 2026-11-18) on `Administrator`,
the only native node online. Each job started its framework *inside* the task and
wrote a report that the artifact layer brought back.

| Task | Adapter | Engine | What actually ran | Task wall | Product |
|---|---|---|---|---|---|
| `task-b106538c…` | `native` (venv python) | Dask 2026.8.0 / distributed 2026.8.0 | a Dask cluster with 2 worker processes, 8 matrix units mapped across them | 6.8 s (2.61 s inside) | `dask-report.json` |
| `task-d4ee0c94…` | `native` (venv python) | Ray 2.60.0 | a 1-node Ray cluster (2 CPUs), 8 tasks plus one stateful actor | 24.2 s (18.48 s inside) | `ray-report.json` |
| `task-ea2a2b36…` | `hadoop` | Hadoop 3.4.3 | `hadoop jar hadoop-mapreduce-examples wordcount corpus.txt out` in the local job runner | 13.8 s (job 4.7 s) | `out/part-r-00000`, `_SUCCESS`, checksum files |

### What the reports say

- **Dask** ran the eight units on two distinct OS processes
  (pids 26736 and 36428). Trace checksum `720471.913796`.
- **Ray** reports `nodes=1`, `CPU=2.0`, and the actor saw all eight results
  (`actor.state = {seen: 8, trace_sum: 720471.913796}`). The same checksum,
  computed by a different runtime, is the point: two schedulers, one answer.
- **Hadoop** counters: 1 map split, 316 input records, 2,628 map output records,
  **1,261 reduce groups**, 17,327 bytes read. The collected `part-r-00000` was
  downloaded back through HTTP and compared with a plain-Python count of the same
  corpus: **1,261 distinct words / 2,628 tokens, 0 missing, 0 extra, 0 wrong
  counts**. MapReduce moved the data through a real shuffle and the mesh carried
  the input in and the output out.

Ray is worth a caveat: `ray start --head` **times out starting its raylet on this
host**, while `ray.init()` from the Python API brings up a working local cluster.
So this task runs Ray's runtime inside one task rather than through the `ray`
adapter's `ray job submit` (which needs a cluster started elsewhere). It is
recorded as a local runtime, not as multi-device Ray.

### Making Hadoop work on Windows (all four obstacles, measured)

1. `JAVA_HOME` **must not contain spaces** — `hadoop.cmd` mis-parses
   `C:\Program Files\Eclipse Adoptium\jdk-21…` and reports "JAVA_HOME is
   incorrectly set". A junction (`C:\mesh-frameworks\jdk21`) fixes it, and the job
   passes that as `env.JAVA_HOME`.
2. Hadoop 3.4.3 requires `winutils.exe` at **`%HADOOP_HOME%\bin\winutils.exe`**
   specifically. Having it on `PATH` is not enough; the job failed with
   `Could not locate Hadoop executable: …\bin\winutils.exe` until `winutils.exe`
   and `hadoop.dll` were copied there.
3. `hadoop` and `spark-submit` are **`.cmd` wrappers**, which `CreateProcess`
   cannot start. The framework adapter retries an extensionless program through
   `cmd /C`, and `mesh-runtime-native` now runs a `program` ending in `.cmd`/`.bat`
   through `cmd /C` as well, so a task can name the wrapper directly.
4. `SPARK_LOCAL_HOSTNAME=localhost` is still required for Spark because this host
   is named `VELMURUGAN_J` (the `_` is rejected).

## Shard modes: the strided default, measured rather than asserted

`payload.shard_mode` (or `MESH_SHARD_MODE`) selects how a training shard slices
its rows. The default is `stride` — every shard takes every n-th training row.
`contiguous` takes a block. The reason is visible in this A/B on the *same*
1,797 rows:

| Batch | Data as loaded | Mode | Rows/shard | Classes seen | Hold-out accuracy |
|---|---|---|---|---|---|
| `task-2901ea2a…`, `task-8ef6e283…` | `sklearn:digits` | `contiguous` | 719 | 10 / 10 | 0.9554 / 0.9276 |
| `task-a5bf0ac6…`, `task-240ef224…` | `csv:` same rows, **sorted by label** | `contiguous` | 719 | **5 / 6** | **0.4986 / 0.5655** |
| `task-f7dbce22…`, `task-0934c3b1…` | `csv:` same rows, sorted by label | `stride` | 719 | 10 / 10 | 0.9638 / 0.9777 |

The first row is a result about the **dataset**, not the mode: the `load_digits`
returned here has interleaved labels, so a contiguous slice still contains all
ten digits. Staging the same rows as a CSV ordered by label removes that
accident. Contiguous shards then train to 100% on their own rows and score
**~0.50 and ~0.57** on the shared hold-out — they can only predict the digits
they saw. Strided shards on the identical file score **0.9638 and 0.9777**.

That is why `stride` is the default: a shard that has not seen a class cannot be
scored on it, merged with a model that has, or averaged with one whose output
units mean something different.
