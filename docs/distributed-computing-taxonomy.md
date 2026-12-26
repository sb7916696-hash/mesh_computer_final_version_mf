# Distributed computing: what the workloads actually are, and what each framework solves

This is the map behind the adapters. Mesh-Compute can launch `spark-submit`,
`ray job submit`, `hadoop jar` and `docker run`, and it can shard a render or a
training run itself — but "distributed computing" is not one problem, and the
frameworks people name are not interchangeable. They are answers to different
questions. This document names the questions.

Written 2026-11-18 against the running release build. The taxonomy is
framework-neutral; the last section says which parts this mesh actually performs
and which it delegates.

---

## 1. The four axes that define a workload

Every workload is a point in this space, and the point determines which
framework is the right tool.

| Axis | Endpoints | What changes |
|---|---|---|
| **Task granularity** | One long job ↔ millions of milliseconds-long tasks | Scheduler overhead per task, whether failure costs a retry or a restart |
| **Coupling** | Independent ↔ all-to-all per step | Whether you need a shuffle or a collective, and therefore a fast interconnect |
| **Data volume moved** | Bytes ↔ terabytes per step | Whether data locality matters more than CPU placement |
| **State and time** | Stateless, finite input ↔ stateful, unbounded stream | Whether you need checkpoints, watermarks, exactly-once |

Two consequences follow immediately, and they explain most of the confusion in
this field:

- **A task queue and a data engine are not the same tool.** A queue moves *work*
  to where data already is not; a data engine moves *data* between stages. If
  your step needs a group-by over 10 TB, no amount of task-queue cleverness
  helps; if your step is "render frame 417", a shuffle engine is pure overhead.
- **Coupling decides the network requirement.** Independent tasks tolerate a
  100 ms LAN. Gradient all-reduce does not: it needs sub-millisecond, high
  bandwidth links, which is why DDP lives inside one machine or one datacenter
  and why "distributed training" over Wi-Fi is a different algorithm (federated
  averaging), not a slower version of the same one.

## 2. The workload classes

### 2.1 Independent tasks (map-only, embarrassingly parallel)

*Examples:* render frames, transcode files, run a hyper-parameter point, resize a
million images, score a dataset with a model, run one test shard.

*Shape:* N tasks, no communication, output per task, no ordering requirement.

*What must be solved:* queueing and backpressure, placement, retry on worker
loss, progress aggregation, result collection, and — the one people forget —
**idempotence**, so a retried task does not double-charge or double-append.

*Frameworks:* Celery, RQ, Dask `delayed`, Ray tasks, Slurm job arrays, HTCondor,
BOINC (best-effort, with redundant verification), render farms (OpenCue,
Flamenco, Deadline).

*Typical failure:* the tail. 1,000 tasks of 10 s each finish in 11 s only if you
have 1,000 slots; with 8 slots it is 21 minutes, and the last slow task decides
the end time. Independent does not mean easy — it means *predictable*.

### 2.2 Bulk data-parallel batch (map-reduce and DAG engines)

*Examples:* word count over a corpus, log aggregation, ETL, a SQL group-by,
joining two large tables.

*Shape:* stages of map → shuffle → reduce, or a DAG of such stages. The shuffle —
repartitioning every key across the cluster — is the defining cost.

*What must be solved:* **data locality** (ship the computation to the block, not
the block to the computation), **shuffle** (partition, spill, fetch over the
network), **skew** (one key with 40% of the rows stalls one reducer), **lineage
based recovery** (recompute a lost partition from its parents instead of
restarting the job), and **predicate/projection pushdown** so you never read
columns you do not need.

*Frameworks:* Hadoop MapReduce (the original two-stage model), Apache Spark
(in-memory DAG, lineage, `RDD`/`DataFrame`), Apache Tez, Flink batch, Presto/
Trino and Hive (SQL over the same shape).

*Why Spark displaced MapReduce:* MapReduce writes every stage to HDFS. Spark
keeps intermediate partitions in memory and recovers by lineage, which removes
most of the disk barrier between stages. It does not remove the shuffle; nothing
does.

### 2.3 Stream processing

*Examples:* fraud detection on a card-authorisation feed, live dashboards, log
anomaly detection, clickstream sessionisation.

*Shape:* unbounded input, per-event or per-window computation, low latency, state
that persists across events.

*What must be solved:* **event time vs processing time** (a phone that was
offline uploads an hour of events at once), **watermarks** (when is a window
"done"), **exactly-once with checkpointed state** (Kafka offsets + operator state
committed atomically), and **backpressure** (a slow sink must slow the source, not
grow a queue until the process dies).

*Frameworks:* Apache Flink (the strongest event-time/state model), Kafka Streams
(library, not a cluster), Spark Structured Streaming (micro-batch by default),
Beam (a portable API with runners underneath).

*The distinction from batch is not size, it is the absence of an end.* A batch job
knows when it is finished; a stream job is correct or incorrect continuously.

### 2.4 Model training

This is the class with the most misleading vocabulary, because five different
algorithms all get called "distributed training".

| Method | What is split | Communication per step | Consequence |
|---|---|---|---|
| **Data parallel (DDP)** | The batch | All-reduce of gradients, every step | Fastest for models that fit on one device; needs a fast interconnect |
| **Pipeline parallel** | Layers across devices | Activations between stage boundaries | Fits large models; bubbles idle at stage boundaries |
| **Tensor parallel** | Individual layers | All-reduce inside every layer | Fits very large layers; needs the fastest links |
| **Parameter server** | Parameters across servers | Push/pull to servers | Scales to many workers on slow links; server becomes the bottleneck |
| **Federated averaging** | Data stays local | One weights exchange per round | Works over WAN and unreliable devices; convergence is not the same as DDP |

*What must be solved:* gradient synchronisation cost, **stragglers** (one slow
worker delays every step, because all-reduce is a barrier), memory (activations,
optimizer state, sharded optimizer state), and deterministic data splitting so
every worker sees a representative sample.

*Frameworks:* `torch.distributed` (NCCL/Gloo), DeepSpeed, Horovod, Ray Train,
Kubeflow Training Operator, JAX `pmap`/`shard_map`.

*The trap Mesh-Compute's own demo hit:* averaging the weights of two models
trained from different random initializations collapsed accuracy from 96% to 71%.
Hidden units are permutation-symmetric, so weight space is not a meaningful
average. This is the same reason federated averaging is studied as its own
algorithm rather than treated as "DDP with lag".

### 2.5 Inference serving

*Examples:* an LLM endpoint, an image classifier behind an API, embedding
generation.

*Shape:* many short requests against a fixed model, latency-sensitive.

*What must be solved:* **dynamic batching** (group requests to fill the device),
**KV-cache memory management** (the real constraint for LLMs), **replica routing**
(least-loaded or cache-aware), **tail latency** (p99, not mean), and **cold starts**
(loading 8 GB of weights is not free).

*Frameworks:* vLLM, TensorRT-LLM, Triton Inference Server, Ray Serve, KServe,
llama.cpp's server (what this mesh's `llm` adapter talks to).

### 2.6 Graph processing

*Examples:* PageRank, shortest paths, community detection, dependency analysis.

*Shape:* iterative, vertex-centric, communication at every superstep.

*What must be solved:* **partitioning** (minimise edges crossing machines),
**superstep barriers**, and the fact that real graphs are power-law skewed — a few
vertices have millions of edges.

*Frameworks:* Pregel (the model), Apache Giraph, GraphX (Spark), Gunrock (GPU),
NetworkX/igraph for single-machine work.

### 2.7 Workflow orchestration (a control plane, not an engine)

*Examples:* "extract, then train, then evaluate, then publish if the metric beats
the last one".

*Shape:* a DAG of *jobs*, where each node is itself one of the classes above.

*What must be solved:* dependency scheduling, retries with backoff, idempotent
re-runs, **backfills** (re-run yesterday's partition), lineage of artifacts,
visibility, and the human approval step that no data engine models.

*Frameworks:* Airflow, Prefect, Dagster, Temporal, Argo Workflows, Step Functions.

*This is the closest category to Mesh-Compute itself.* The daemon is a control
plane: it plans, queues, leases, times out, retries and records. It is not a data
engine, and it should not pretend to be one.

### 2.8 Tightly coupled HPC (MPI)

*Examples:* CFD, molecular dynamics, weather models, finite-element simulation.

*Shape:* thousands of ranks exchanging halo regions every timestep.

*What must be solved:* latency (microseconds matter), collective operations
(broadcast, reduce, all-to-all), topology-aware placement, and checkpoint/restart
for week-long jobs.

*Frameworks:* MPI (OpenMPI, MPICH), Slurm/PBS as the scheduler, Charm++,
Legion.

*A LAN of laptops is not this.* Wi-Fi latency is 1–10 ms and jittery; an
InfiniBand fabric is ~1 µs and predictable. The algorithm does not degrade
gracefully — it stalls.

### 2.9 Best-effort and volunteer computing

*Examples:* Folding@home, SETI@home, BOINC projects, and — in a small way — a mesh
of personal devices.

*Shape:* untrusted, churning, heterogeneous workers, no guarantee a task returns.

*What must be solved:* **redundant execution and voting** (the same unit run
twice; disagreement means one is wrong or malicious), credit accounting,
checkpointing at a granularity small enough that losing a worker is cheap, and
work-unit validation.

*This is the honest category for a fabric of phones and laptops.* It is not a
datacenter, and the mechanisms that make it work (redundancy, small units,
idempotent collection) are different from the ones that make a datacenter fast.

## 3. What each framework actually solves

Read this as "the problem is real, this is the mechanism". A framework that does
not appear in a row does not solve that problem.

| Problem | Mechanism | Where it lives |
|---|---|---|
| Run N independent tasks with retries | Queue + lease + heartbeat | Celery, Ray tasks, Slurm arrays, **Mesh-Compute** |
| Move computation to the data | Scheduler consults block locations | Hadoop, Spark, HDFS |
| All-to-all regroup by key | Shuffle: partition, spill, fetch | MapReduce, Spark, Flink, Tez |
| Recover without restarting | Lineage / recompute a partition | Spark, Flink |
| Recover a stateful stream | Checkpoint + exactly-once commit | Flink, Kafka Streams |
| Synchronise gradients fast | All-reduce over NCCL | DDP, Horovod, DeepSpeed |
| Train on data that cannot move | Federated averaging, secure aggregation | Federated learning stacks |
| Fill a GPU with concurrent requests | Dynamic batching, paged KV cache | vLLM, Triton |
| Order jobs with dependencies | DAG scheduler + artifact lineage | Airflow, Dagster, Argo |
| Isolate a job's dependencies | Container + namespaces + cgroups | Docker, Kubernetes, YARN containers |
| Tolerate malicious or flaky workers | Redundant execution + voting | BOINC, and any honest volunteer fabric |
| Microsecond collectives | RDMA / InfiniBand | MPI, NCCL |

The pattern: **every framework is a solution to a cost that its users refuse to
pay.** Spark exists because disk barriers between MapReduce stages are expensive.
Flink exists because micro-batch latency is unacceptable for some streams. Ray
exists because writing a distributed Python program should not require a data
engine's programming model. YARN/Kubernetes exist because a cluster shared by
different engines needs a resource arbiter underneath all of them. None of these
subsumes the others, which is why real clusters run several at once.

## 4. Where Mesh-Compute sits

Mesh-Compute is a **control plane with a transfer layer and an adapter host**.
Its own primitives are: a task descriptor, placement, leases and heartbeats,
timeouts, retries, an artifact store, and a batch fan-out. Everything else is
delegation.

| Class | Performed by the mesh itself? | How |
|---|---|---|
| Independent tasks | **Yes** | Batch endpoint, inbox watcher, per-shard tasks, artifact collection |
| Render-farm work | **Yes** | `render` adapter: frame range per shard, Blender argv, frame count from disk |
| Shard-and-average training | **Yes, but it is federated averaging, not DDP** | `train` adapter, strided shards, deterministic hold-out, soft-vote merge |
| Bulk data-parallel batch | No — orchestrates, and that was **executed and verified** | `hadoop` adapter ran a real MapReduce WordCount through the mesh: 1 map split, 1,261 reduce groups, output collected as an artifact and matched an independent count exactly. Spark is wired and verified as a local submit; the shuffle is always the engine's |
| In-task multi-process engine (Dask, Ray) | No — hosts, does not emulate | `native` adapter starts a real cluster inside one task: Dask 2026.8.0 with 2 worker processes, Ray 2.60.0 with 1 node / 2 CPUs + an actor. Same 8-unit computation, same checksum `720471.913796` from both runtimes |
| Stream processing | No | `payload.program`/`args` can launch a Flink job; no event-time semantics are modelled |
| DDP / model parallel | No | No collectives, no gradient transport. A GPU-less LAN could not sustain them anyway |
| Inference serving | Partly | `llm` adapter calls an endpoint; the mesh does not batch or route per-request |
| Graph processing | No | Orchestration only |
| Workflow DAGs | Partly | Tasks can consume another task's output (`from_task`), which is a two-node DAG; there is no multi-step DAG type |
| HPC/MPI | No | Wrong network, wrong scheduler |
| Volunteer computing | **Partly, and this is the relevant category** | Leases, retries, per-task isolation; no redundancy or result voting yet |

### What that means in practice

- **The mesh is good at class 2.1 and 2.9**, which is exactly what a room full of
  personal devices is: independent units of work, executed on whichever machine
  is free, with results returned to the submitter. Rendering and shard training
  are the two heavy members of that class, and both are measured end to end.
- **It is a coordinator for classes 2.2/2.4/2.6/2.8**, not an implementation of
  them. `spark-submit` inside a task is honest: the engine does the shuffle, the
  mesh does the placement and the files. That is no longer a claim about wiring —
  a Hadoop WordCount ran as an ordinary task and its `part-r-00000` came back
  through the artifact layer with the right 1,261 word counts.
- **A framework runtime can live inside one task.** Dask and Ray were each
  started by a `native` task and ran 8 units across their own workers; the two
  independent schedulers produced the identical trace checksum, which is the
  useful part — the mesh does not change the answer, it only decides where the
  job runs and carries the files. Ray on this host had to use `ray.init()`
  because `ray start --head` times out starting its raylet, so that measurement
  is a local runtime, not a multi-device Ray cluster.
- **It cannot be a datacenter.** No shuffle, no collectives, no streaming state,
  no GPU fleet. Saying so is cheaper than discovering it under load. The engine
  you hand it keeps its own limits; the mesh adds placement, retries and
  transfer, and nothing else.

## 5. The problems that do not go away

Independent of framework, five costs recur, and a mesh of personal devices feels
all five:

1. **Data movement dominates.** Staging a 100 MB scene to a worker costs more
   wall time than most frames take to render. The artifact store moves whole
   files deliberately; there is no deduplication and no delta transfer.
2. **Stragglers set the finish time.** A batch finishes when its slowest shard
   does. Sharding helps only if shard cost is roughly equal — which is why frames
   are sharded by count, not by estimated complexity.
3. **Partial failure is the normal case.** A phone that sleeps, a laptop that
   closes its lid, a worker that dies mid-task. Leases and heartbeats detect it;
   only idempotent work makes retrying safe.
4. **Heterogeneity breaks assumptions.** A 12-core laptop next to an Android
   phone is not a cluster of equals. Placement by capability (native vs browser)
   is the minimum; placement by measured throughput is the honest next step.
5. **Held-out evaluation is not optional.** Two shards each reporting 96% on
   their own rows says nothing. The merge demo only means something because both
   shards were scored on the same 359 rows neither trained on — and because a
   naive merge was measured too, and failed.

## 6. Reading list, and what to read it for

Not a bibliography; a reason to open each one.

- **MapReduce (Dean & Ghemawat, 2004)** — the two-stage model and why the
  shuffle is the cost.
- **Resilient Distributed Datasets (Zaharia et al., 2012)** — lineage as a
  recovery mechanism, and the in-memory argument against MapReduce.
- **Ray (Moritz et al., 2018)** — a distributed futures model instead of a data
  engine: tasks and actors, with the scheduler as a library.
- **Flink's event-time model** — watermarks, and why "when is a window done" is a
  research problem, not a config flag.
- **Horovod / NCCL papers and docs** — ring all-reduce, and why the interconnect
  decides the algorithm.
- **Federated Learning (McMahan et al., 2017)** — averaging models trained on
  data that never moves, and the non-IID problem.
- **BOINC architecture** — redundancy, validation and credit for workers you do
  not control.
- **Pregel (Malewicz et al., 2010)** — vertex-centric iteration and superstep
  barriers.
- **The Tail at Scale (Dean & Barroso, 2013)** — why p99 and stragglers dominate
  any fan-out system, which is what a mesh is.
