# Framework Parity

How Mesh-Compute compares to Hadoop YARN, Ray and Apache Spark — and what
"parity by adapter" actually buys you.

Written 2026-11-17 against `C:\meshcomputer(final-version-mf)` on this host.
The working tree was being edited during the session (`worker.rs`, `llm.rs`,
`api.rs` all changed), so line numbers drift; statements are cited by symbol.

**The one-sentence version:** Mesh-Compute reaches *invocation* parity with these
frameworks (it can launch `spark-submit`, `ray job submit`, `hadoop jar`,
`docker run` and return their exit codes and output), and it reaches *none* of
their execution parity (no shuffle, no data locality, no lineage, no containers,
no executor fleet).

---

## 0. Addendum, 2026-11-18: the inventory changed, and two rows are now stale

This document was written before anything was installed. Since then the picture
moved on, and leaving the old text alone would misrepresent the host:

| Then (§1) | Now, measured |
|---|---|
| `spark-submit`, `pyspark`, `ray`, `hadoop`, `docker` all MISSING | **Spark 4.3.0** (JDK 21, `SPARK_LOCAL_HOSTNAME=localhost`), **Hadoop 3.4.3** (JDK 21 via a space-free `JAVA_HOME` junction, `winutils.exe` in `%HADOOP_HOME%\bin`), **Ray 2.60.0** and **Dask 2026.8.0** in `C:\mesh-ray\venv`. Docker still absent (no Docker, no WSL2). |
| "Every adapter is wired but unexercised" | `hadoop` ran a real MapReduce WordCount through the mesh (1 map, 1,261 reduce groups, output collected as an artifact and verified exactly). Ray and Dask ran real clusters inside `native` tasks (8 units each, identical checksum `720471.913796`). Spark still runs as a local submit. |
| "Data locality = none; the payload is inline JSON" | **Half of this is no longer true.** `payload.inputs` are now staged into `<db_dir>/artifacts/<task_id>/in/`, downloaded to the worker's task directory before the job starts, and `payload.outputs` globs upload the products. That is *ship the data to the task*, not *place the task next to the data*: there are still no block locations and no deduplication. Hadoop reads its staged input with `file:` paths and a real local shuffle; HDFS locality is not involved. |
| "Result return: JSON only, stdout/stderr capped at 64 KiB" | Also stale: files come back through the artifact store (512 MiB per file), and the task view lists them. |

What did **not** change: no shuffle engine of its own, no lineage, no containers,
no executor fleet, no HA, no queue fairness, no stream operator. The adapter is
still a launcher. See [`mesh-task-matrix.md`](mesh-task-matrix.md) for the
measured rows and [`task-artifacts.md`](task-artifacts.md) for the transfer
contract.


---

## 1. What this host actually has

Measured, not assumed — `scripts/check-frameworks.ps1` (read-only, installs
nothing):

```text
Mesh-Compute :: framework capability check
Host: VELMURUGAN_J   Microsoft Windows NT 10.0.26300.0

  TOOL           STATUS      VERSION
  java           [AVAILABLE] 21.0.12.1 2026-08-18 LTS
  spark-submit   [MISSING]
  pyspark        [MISSING]
  ray            [MISSING]
  hadoop         [MISSING]
  docker         [MISSING]
  nvidia-smi     [MISSING]

6 of 7 core tools are MISSING: spark-submit, pyspark, ray, hadoop, docker, nvidia-smi
```

Consequences you should internalise before reading the rest:

- `java` works, so the **JVM is not the obstacle** on this machine.
- **None of the three frameworks is installed.** Every adapter for them is
  therefore *wired but unexercised* here. Submitting a `spark`/`ray`/`hadoop`/
  `docker` task today produces a deterministic, informative failure — see §3.4.
- `nvidia-smi` missing matches `GET /api/v1/nodes` reporting `vram: 0`: this is
  an Intel-integrated-GPU box, so GPU parity is theoretical for both sides.

---

## 2. The matrix

| Dimension | Mesh-Compute | Hadoop YARN | Ray | Apache Spark |
|---|---|---|---|---|
| **Resource model** | Nodes self-register: logical cores, memory, storage, `gpus[]`+VRAM, `runtimes[]`. A task asks for `cpu_millis` + `memory_mb`. No cgroups, no per-task isolation. | NodeManagers advertise vcores/RAM/labels; workloads run in cgroup containers. | Head + workers; logical CPU/GPU/custom resources; long-lived actors and tasks. | Executors (JVMs) inside YARN/K8s/standalone; cores + memory per executor. |
| **Scheduling** | One-shot greedy planner (`mesh-algorithms`) over online *native* nodes; priority strings 0–5; no queue, no preemption, no fairness. Browser work is deliberately never planned. | Capacity/Fair queues, preemption, locality-aware delays. | Distributed bottom-up scheduler, spillback, placement groups. | Job → stage → task DAG; task retries; speculative execution. |
| **Data locality** | **None.** The payload is inline JSON in the task row. No shared filesystem, no block locations. | NODE / RACK / OFF_SWITCH locality from HDFS block placement. | Per-node object store; locality preferred, not required. | HDFS/S3 locality; shuffle files local to executors. |
| **Fault tolerance** | Liveness only: node goes `suspect` at 15 s, `offline` at 45 s (`reap_nodes`). Tasks are requeued on daemon restart; **no in-flight re-dispatch** when a worker dies. No checkpointing. | AM/container retry, NodeManager blacklisting, RM HA. | Lineage-based reconstruction, actor restart, GCS HA. | RDD lineage recompute, stage retry, checkpointing. |
| **Task types** | `python`, `native` (arbitrary process), `llm`, `harness`, `render`, `web` (browser JS), `wasm` (disabled in this build), plus CLI adapters `spark`/`ray`/`hadoop`/`docker`/`stream`. | Any container payload, via a framework's AM. | Python/Java/C++ tasks and long-lived actors. | SQL / DataFrame / RDD / PySpark. |
| **Transport** | HTTP/JSON REST (axum) + gRPC control plane (50051) + UDP discovery (50000). | Hadoop RPC for control; data on HDFS. | gRPC control; Plasma object store + TCP. | Netty RPC + shuffle service. |
| **Result return** | JSON `result` + `error` stored on the task row; polled via `GET /api/v1/tasks/:id`. stdout/stderr capped at 64 KiB. | App status/logs via RM proxy; outputs on HDFS. | Object refs + `ray.get`; job logs. | Driver collects, or writes to storage. |
| **Streaming** | **None.** One-shot tasks with a bounded timeout. The workload string `"stream"` means "run an arbitrary command", not stream processing. | Long-lived containers (Flink, etc.). | Long-lived actors + streaming libraries. | Structured Streaming (micro-batch). |
| **GPU** | Reports `gpus[]`/VRAM and scores a `vram_bytes` dimension — but no CUDA check, no fractional GPUs, no driver validation, no GPU-aware dispatch. | `yarn.io/gpu` + device plugin. | First-class `num_gpus`, fractional. | `spark.executor.resource.gpu.amount` + discovery script. |
| **Ecosystem** | Tauri desktop app, daemon, browser-worker page, llama.cpp/`harness` integration. No connectors. | HDFS, Hive, HBase, Tez, Flink, Spark. | RLlib, Tune, Train, Serve, Data. | SQL, MLlib, GraphX, Delta/Iceberg/Hudi. |
| **Install footprint** | **One 16.7 MB exe** (`target/release/mesh-desktop.exe`, measured) + a **4 KB** `mesh-compute.db` (+ optional llama.cpp). No JVM, no Python needed for the core. | JVM services + DataNode + ZooKeeper per host; gigabytes. | `pip install ray` + cluster processes. | JVM + ~400 MB distribution + shuffle service. |
| **What it does NOT do** | No shuffle, no locality, no lineage/checkpointing, no containers, no JVM executors, no HA, no queue/fairness, no stream operator. | — | — | — |

### 2.1 Reading the matrix honestly

Three rows do most of the work:

- **Data locality = none.** This is the row that decides whether you can call it
  a data-processing framework. It cannot be fixed by a better scheduler: there is
  no distributed filesystem underneath, so there is nothing to be local *to*.
- **Fault tolerance = liveness only.** YARN/Ray/Spark will re-run a lost task.
  Mesh-Compute will note that the node went offline and leave the task's state
  alone. Any job whose duration exceeds a worker's patience is a job you have to
  babysit.
- **Streaming = none.** The word appears in the dispatch table and means the
  opposite of what a Flink/Spark user expects.

The rows where Mesh-Compute is genuinely *ahead* for its niche: **install
footprint** (16.7 MB vs gigabytes), **heterogeneity** (it schedules onto a phone
browser tab, which none of the others will ever do), and **zero-dependency
startup** (no JVM/Python/cluster required for the core).

---

## 3. Parity by adapter: how it is actually implemented

This is not aspirational. The dispatch table in `execute_task` already routes
framework workload strings:

```rust
"spark"  => run_framework("spark",  payload, timeout_ms).await,
"ray"    => run_framework("ray",    payload, timeout_ms).await,
"hadoop" => run_framework("hadoop", payload, timeout_ms).await,
"docker" | "container" => run_framework("docker", payload, timeout_ms).await,
"stream" => run_framework("stream", payload, timeout_ms).await,
```

`run_framework` builds an argv and spawns a child process — nothing more. It is
a **launcher**, and everything in this section follows from that.

### 3.1 The argv it builds (exact, from source)

| `workload_type` | Command produced |
|---|---|
| `spark` | `spark-submit [--master M] [--class C] [--conf k=v]... [--jars J]... <app> [args...]` |
| `ray` | `ray job submit [--address A] -- <command...>` |
| `hadoop` | `hadoop jar <jar> [main] [args...]` |
| `docker` / `container` | `docker run --rm [-v v]... [-e e]... <image> [args...]` |
| `stream` (or anything else) | `<payload.command> [args...]` |
| **any kind** | if `payload.program` is set, it wins: `<program> [args...]` |

Details that matter:

- The child gets `stdin = null`, piped stdout/stderr, `kill_on_drop(true)`, and
  `CREATE_NO_WINDOW` on Windows (so adapters launched from the Tauri app do not
  flash a console).
- Timeout is `timeout_ms` clamped to **[5 s, 6 h]**; on expiry the child is
  killed and you get `"{kind} adapter timed out after N ms"`.
- Output is truncated at **64 KiB** (`MAX_OUTPUT_BYTES`) per stream.
- `payload.env` (object of strings) is applied to the child only, and
  `payload.path_prepend` (array of directories) is put in front of the child's
  `PATH`. This exists because real toolchains disagree about their own
  environment: Spark 4 needs JDK 17+, Hadoop 3.3 is built for JDK 8/11, and on
  Windows both need `HADOOP_HOME` plus `winutils.exe`. One global environment
  cannot serve all three, so the job carries what it needs.


### 3.2 The result contract

```json
{ "adapter": "spark", "program": "spark-submit",
  "args": ["--master","local[*]","C:\\work\\pi.py","1000"],
  "exit_code": 0, "stdout": "...", "stderr": "...", "duration_ms": 8412 }
```

Stored as the task's `result`; `error` is `null` on exit 0, otherwise
`"{kind} exited with Some(1): <first stderr line>"`. Absent binary produces:

```text
spark adapter could not start `spark-submit`: <os error>.
Install it or send payload.program.
```

That last sentence is the whole design in one line: **Mesh-Compute supplies the
cluster plumbing, you supply the engine.**

The result above is the JSON half of a task. A framework job that reads an input
file or writes an output file also uses the artifact contract — `payload.inputs`
staged onto the worker, `payload.outputs` globs collected back — documented in
[`task-artifacts.md`](task-artifacts.md). The adapter itself never touches those
files: `spark-submit` runs in the task directory and reads its inputs from the
cwd, the same way it would on an edge node.

### 3.3 There is no framework-aware placement

`parse_workload` maps `spark`, `ray`, `hadoop`, `docker` to
`WorkloadType::Native` (`_ => WorkloadType::Native`). The planner therefore has
no idea that a `spark` task needs `spark-submit` on the target. What it *does*
know is that a browser-only node cannot run native work:

```rust
let browser_only = runtimes.contains("web") && !runtimes.contains("native");
```

so `Poco` (Android, `runtimes:["web"]`) is excluded from every native/framework
task. That is correct but coarse: on a network with two Windows boxes where only
one has Spark installed, the planner may well pick the one without it. There is
no capability declaration for "has spark-submit".

### 3.4 What each kind can and cannot express

| Kind | Can express | **Cannot** express (use `program` override) |
|---|---|---|
| `spark` | `--master`, repeated `--jars`, app path, app args | `--conf`, `--executor-memory`, `--num-executors`, `--py-files`, `--deploy-mode` |
| `ray` | `--address`, the command after `--` | `--num-cpus`, `--num-gpus`, `--runtime-env`, `--working-dir` |
| `hadoop` | jar, main class, args | `-D` properties, `-files`, `-libjars`, `classpath` |
| `docker` | `--rm` (forced), `-v`, `-e`, image, args | `--gpus`, `--network`, `-p`, `--memory`, `--cpus` |

Because `args` for `spark` are appended *after* the app path, passing
`--executor-memory` there would hand it to your application, not to
`spark-submit`. The escape hatch is deliberate and always available:

```jsonc
{"workload_type":"spark","payload":{
  "program":"spark-submit",
  "args":["--master","spark://head:7077","--executor-memory","2g",
          "--num-executors","2","C:\\work\\pi.py","1000"]}}
```

Now the argv is exactly yours, and Mesh-Compute contributes only scheduling, the
queue, the timeout and the captured output.

---

## 4. Command templates

Each block shows the adapter JSON and the process that results. **All four are
UNVERIFIED as executions on this host** — the binaries are MISSING per §1 — but
the argv is taken directly from `run_framework`, so it is what will run once the
tools are installed.

### 4.1 Spark

```jsonc
// POST /api/v1/tasks
{
  "name": "pi-estimate",
  "workload_type": "spark",
  "priority": "NORMAL",
  "payload": {
    "master": "local[*]",
    "app": "C:\\work\\pi.py",
    "args": ["1000"]
  },
  "timeout_ms": 600000
}
```

```text
spark-submit --master local[*] C:\work\pi.py 1000
```

For a real cluster instead of local mode, either set `"master":
"spark://spark-head:7077"` — and accept that **Spark** is distributing, with
Mesh-Compute merely holding the launcher process — or use the `program` override
from §3.4 when you need executor sizing.

### 4.2 Ray

```jsonc
{
  "name": "ray-train",
  "workload_type": "ray",
  "priority": "NORMAL",
  "payload": {
    "address": "http://ray-head:8265",
    "command": ["python", "C:\\work\\train.py", "--epochs", "3"]
  },
  "timeout_ms": 1800000
}
```

```text
ray job submit --address http://ray-head:8265 -- python C:\work\train.py --epochs 3
```

Note `command` (preferred) vs `args`: if `command` is empty the adapter falls
back to `args`. Both are appended after `--`.

### 4.3 Hadoop

```jsonc
{
  "name": "wordcount",
  "workload_type": "hadoop",
  "priority": "BATCH",
  "payload": {
    "jar": "C:\\work\\wordcount.jar",
    "main": "com.example.WordCount",
    "args": ["/input", "/output"]
  },
  "timeout_ms": 1800000
}
```

```text
hadoop jar C:\work\wordcount.jar com.example.WordCount /input /output
```

### 4.4 Docker

```jsonc
{
  "name": "container-job",
  "workload_type": "docker",
  "priority": "NORMAL",
  "payload": {
    "image": "python:3.12-slim",
    "volumes": ["C:\\work:/work"],
    "env": ["PYTHONUNBUFFERED=1"],
    "args": ["python", "/work/job.py"]
  },
  "timeout_ms": 900000
}
```

```text
docker run --rm -v C:\work:/work -e PYTHONUNBUFFERED=1 python:3.12-slim python /work/job.py
```

`--rm` is not optional — the adapter always injects it, so containers do not
accumulate on the worker.

### 4.5 The generic escape hatch (`stream`)

Anything the four kinds cannot express:

```jsonc
{
  "name": "ffmpeg-probe",
  "workload_type": "stream",
  "payload": { "command": "ffmpeg", "args": ["-version"] },
  "timeout_ms": 60000
}
```

This is also the honest answer to "what does `stream` mean in this codebase" —
it means "run this program", nothing about streams.

---

## 5. The three ways to use this, and what each one really is

| Mode | How | Who distributes | Honest label |
|---|---|---|---|
| **A. Local mode** | `--master local[*]`, `ray` with no address, `docker run` on one node | Nobody — one machine, many cores | Mesh-Compute is a **job queue with capture** |
| **B. Framework cluster** | `--master spark://…`, `ray job submit --address …`, `hadoop jar` against a cluster | Spark / Ray / YARN — **not Mesh-Compute** | Mesh-Compute is a **launcher and scheduler of launchers** |
| **C. Mesh fan-out** | Many independent `python` / `native` / `web` tasks, one per device | Mesh-Compute, one task per node | Genuinely distributed, with **no shared state** |

Mode B is where people get confused. If the task succeeds with `spark://`, the
credit belongs to Spark's master and executors; Mesh-Compute only decided
*which machine ran the client*. Pull the Mesh-Compute node out and the Spark job
still runs — by hand. That is the definition of an adapter, and it is fine, as
long as nobody calls it "Mesh-Compute runs Spark".

---

## 6. "Can it distribute tasks like them?"

**No.** Not in the sense those systems mean. Specifically:

1. **No shuffle.** There is no partition-exchange step and no place to put
   intermediate data. A `groupByKey`, a join, a `reduceByKey` across partitions,
   or a Spark `repartition` has no implementation here. If your job needs one,
   either you reduce on the submitting node after collecting per-task results, or
   you use Mode B and let Spark do it.
2. **No HDFS locality.** No block placement, no rack awareness, no
   `OFF_SWITCH`/`NODE`/`RACK` levels. Task payloads are inline JSON rows in
   SQLite; results come back as JSON. There is no distributed filesystem in the
   product at all.
3. **No checkpointing, no RDD lineage.** Nothing recomputes a lost partition.
   A dead worker's task does not restart; node liveness (`suspect` 15 s →
   `offline` 45 s) is bookkeeping, not recovery.
4. **No YARN-style containers.** `requirements.memory_mb` and
   `requirements.cpu_millis` influence *placement scoring* only. Nothing enforces
   them: a task can allocate the entire machine's RAM and take the node down with
   it. There are no cgroups, no vcores, no queue ACLs.
5. **Workers are browser tabs and native processes — not an executor fleet.**
   `Poco` runs `web`: JavaScript in a page via `new Function('input','log', code)`.
   You cannot make it a Spark executor, a Ray worker, or a YARN NodeManager, and
   there is no JVM there. The homogeneous-server assumption those systems rest on
   does not hold.

What it *does* distribute, credibly, today: independent, short, side-effecting
tasks across heterogeneous machines including a phone browser — with a queue,
priorities, timeouts, retries-on-restart, and JSON results. That is a task grid,
not a data engine.

---

## 7. Test plan: three real jobs, two real devices

Design constraint accepted up front: **the two devices are not
interchangeable.** `Administrator` is native (Windows, 12 threads, Intel Core 5
210H); `Poco` is browser-only (Android 10). A native job cannot be placed on
`Poco` — the planner excludes browser-only nodes from native work, correctly. So
the plan exercises both devices with the work each can actually do, rather than
pretending either can run Spark.

Prerequisites: the desktop app is running (daemon in-process on **8080**),
`Poco` has `http://<host>:8080/worker` open in a browser tab, and
`curl.exe` is available (`curl 8.22.0` here). The bodies below deliberately omit
`submitted_by`: a *wrong* `submitted_by` is rejected in `SINGLE` network mode,
and omitting it is always accepted.

### Baseline — confirm the cluster before submitting anything

```powershell
curl.exe -s http://127.0.0.1:8080/health
# {"status":"ok"}

curl.exe -s http://127.0.0.1:8080/api/v1/nodes | ConvertFrom-Json |
  Select-Object display_name,status,@{n='runtimes';e={$_.runtimes -join ','}}
# Administrator  online  native
# Poco           online  web
```

If `Poco` is absent or `offline`, no `web` job will run. Open the worker page
first.

### Job 1 — native compute on `Administrator` (`python`)

```powershell
$body = @'
{"name":"parity-python-1","workload_type":"python","priority":"NORMAL",
 "payload":{"code":"import hashlib\nh=hashlib.sha256()\nfor i in range(200000):\n    h.update(str(i).encode())\nprint(h.hexdigest())"},
 "timeout_ms":120000}
'@
curl.exe -s -X POST http://127.0.0.1:8080/api/v1/tasks -H "Content-Type: application/json" -d $body
```

Expected: HTTP 200 with `"state":"ASSIGNED"`, `"assigned_node_name":"Administrator"`,
and a `plan_reason` naming the chosen node. Then poll:

```powershell
curl.exe -s http://127.0.0.1:8080/api/v1/tasks/<task_id> | ConvertFrom-Json |
  Select-Object task_id,state,assigned_node_name,@{n='exit';e={$_.result.exit_code}}
# state COMPLETED, assigned_node_name Administrator, exit 0
```

Pass criteria: `COMPLETED`, exit 0, a 64-character hex digest in
`result.stdout`. This proves payload → subprocess → captured result.

### Job 2 — browser compute on `Poco` (`web`)

```powershell
$body = @'
{"name":"parity-web-1","workload_type":"web","priority":"NORMAL",
 "payload":{"js":"var s=0; for (var i=1;i<=input.n;i++) s+=i; log('sum '+s); return {sum:s,n:input.n};",
            "input":{"n":100}},
 "timeout_ms":30000}
'@
curl.exe -s -X POST http://127.0.0.1:8080/api/v1/tasks -H "Content-Type: application/json" -d $body
```

Expected immediately: `"state":"PENDING"` with
`"plan_reason":"waiting for a browser worker on this network"` — **that pending
state is the correct behaviour, not a bug.** The Rust planner never places
browser work; the page claims it via `POST /api/v1/worker/next`.

```powershell
curl.exe -s http://127.0.0.1:8080/api/v1/tasks/<task_id> | ConvertFrom-Json |
  Select-Object state,assigned_node_name,@{n='runtime';e={$_.result.runtime}},
                @{n='sum';e={$_.result.value.sum}},@{n='ms';e={$_.result.duration_ms}}
# COMPLETED, Poco, browser, 5050, a few ms
```

Pass criteria: `COMPLETED` on `Poco` with `result.runtime == "browser"` and
`result.value.sum == 5050`. This exact path has already produced a completed
task on this network (a `web` task returning `{"count":6,"sum":108,...}` with
`duration_ms: 4`).

### Job 3 — framework adapter, twice: failure then escape hatch (on `Administrator`)

**3a. Prove the adapter is wired and detects absence.**

```powershell
$body = @'
{"name":"parity-spark-3a","workload_type":"spark","priority":"BATCH",
 "payload":{"master":"local[*]","app":"C:\\work\\pi.py","args":["100"]},
 "timeout_ms":120000}
'@
curl.exe -s -X POST http://127.0.0.1:8080/api/v1/tasks -H "Content-Type: application/json" -d $body
# -> ASSIGNED to Administrator
```

```powershell
curl.exe -s http://127.0.0.1:8080/api/v1/tasks/<task_id_3a> | ConvertFrom-Json |
  Select-Object state,@{n='err';e={$_.error}}
# FAILED / "spark adapter could not start `spark-submit`: ... Install it or send payload.program."
```

Pass criteria: a **clean, specific** failure naming `spark-submit` — not a
timeout and not a silent success. That is the adapter contract working.

**3b. Prove the escape hatch runs a real JVM job with `java` (which *is*
installed).**

```powershell
$body = @'
{"name":"parity-java-3b","workload_type":"spark","priority":"BATCH",
 "payload":{"program":"java","args":["-version"]},
 "timeout_ms":60000}
'@
curl.exe -s -X POST http://127.0.0.1:8080/api/v1/tasks -H "Content-Type: application/json" -d $body
```

```powershell
curl.exe -s http://127.0.0.1:8080/api/v1/tasks/<task_id_3b> | ConvertFrom-Json |
  Select-Object state,@{n='adapter';e={$_.result.adapter}},@{n='program';e={$_.result.program}},
                @{n='exit';e={$_.result.exit_code}},@{n='stderr1';e={($_.result.stderr -split "`n")[0]}}
# COMPLETED, spark, java, 0, "openjdk version \"21.0.12.1\" ..."
```

Pass criteria: `exit_code 0` and the JDK banner **in `stderr`** — which also
demonstrates that both streams are captured, since `java -version` writes to
stderr by design.

### Status calls you will actually use

```powershell
# everything, newest first
curl.exe -s http://127.0.0.1:8080/api/v1/tasks | ConvertFrom-Json |
  Sort-Object created_at_ms -Descending |
  Select-Object -First 10 task_id,name,state,assigned_node_name,priority

# only the ones still moving
curl.exe -s http://127.0.0.1:8080/api/v1/tasks | ConvertFrom-Json |
  Where-Object { $_.state -in 'PENDING','ASSIGNED','RUNNING' } |
  Select-Object task_id,state,plan_reason

# only what the tablet is running
curl.exe -s http://127.0.0.1:8080/api/v1/tasks | ConvertFrom-Json |
  Where-Object assigned_node_name -eq 'Poco' |
  Select-Object task_id,name,state

# one task, full body (result, error, payload)
curl.exe -s http://127.0.0.1:8080/api/v1/tasks/<task_id>

# cancel something stuck
curl.exe -s -X POST http://127.0.0.1:8080/api/v1/tasks/<task_id>/cancel -H "Content-Type: application/json" -d "{}"
```

Node and cluster state, for when a task will not place:

```powershell
curl.exe -s http://127.0.0.1:8080/api/v1/nodes
curl.exe -s http://127.0.0.1:8080/api/v1/cluster
curl.exe -s http://127.0.0.1:8080/api/v1/metrics
```

### Making the plan real (after installing Spark)

```powershell
# e.g. Spark 3.5 with a bundled Hadoop, then:
pip install pyspark
# verify the scan sees it
& '.\scripts\check-frameworks.ps1'
```

Then re-run 3a with a real app and `"master": "local[*]"`. Expect
`COMPLETED`, `exit 0`, and Spark's own `Pi is roughly 3.14…` in `result.stdout`.
That is the moment "parity by adapter" stops being a claim — and it will still be
local mode, on one node, which is the point.

---

## 8. Verification status

| Claim | How verified | Status |
|---|---|---|
| Framework CLIs present/absent on this host | ran `scripts/check-frameworks.ps1` | **Verified** |
| `spark`/`ray`/`hadoop`/`docker`/`stream` dispatch exists | read `execute_task` in `worker.rs` | **Verified** |
| Exact argv each adapter builds | read `run_framework` | **Verified** |
| Result JSON shape, 64 KiB cap, 5 s–6 h clamp, `CREATE_NO_WINDOW` | read `run_framework` | **Verified** |
| Missing binary → "Install it or send payload.program" | read the `Ok(Err(e))` arm | **Verified in source, not executed** |
| Browser-only nodes excluded from native placement | read `candidates()` in `state.rs` | **Verified** |
| `spark`/`ray`/`hadoop` map to `WorkloadType::Native` (no capability match) | read `parse_workload` | **Verified** |
| Requeue only at startup; no in-flight re-dispatch | read the DB load path + absence of a task reaper | **Verified by reading** (absence of code) |
| 16.7 MB release binary, 4 KB DB | measured on disk | **Verified** |
| REST shapes and port 8080 | read `api.rs` + `lib.rs`, and exercised earlier this session | **Verified** |
| A `web` task completing on `Poco` with `runtime:"browser"` | observed in this session's cluster | **Verified, live** |
| Jobs 1–3 end-to-end | **not executed** (daemon was stopped when the tree was being edited) | **UNVERIFIED — run §7** |
| `spark-submit` / `ray job submit` / `hadoop jar` / `docker run` actually running | binaries MISSING on this host | **UNVERIFIED** |

The two UNVERIFIED lines are the only ones that involve running the engines
themselves. Everything about *how* Mesh-Compute would launch them is read
straight from the code that does it.
