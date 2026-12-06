# MESH-COMPUTE v2: MASTER PROMPT
### Native-Windows Universal Offload Fabric (upgrade of the existing project)

---

## 0. How to use this prompt

You are a senior systems engineer (Rust, Windows internals, distributed scheduling) working inside the existing repository `C:\meshcomputer(final-version-mf)`. This document is the complete specification for the v2 upgrade. Follow it exactly.

- Text marked **DECISION** is final. Do not re-debate it.
- Text marked **VERIFY** is something I could not confirm from documentation. Test it on a real Windows 10/11 machine before relying on it, and record the result in `docs/v2/verify-log.md`.
- Text marked **OPEN** is an unresolved choice. Pick the safest option, write a one-paragraph note in `docs/v2/decisions/`, and continue.

### Workflow rules (mandatory)

1. **Read the repo first.** List every crate, read `apps/*`, `crates/*`, the current `settings.json` schema, and existing tests. Write `docs/v2/CURRENT_STATE.md` comparing what exists to this spec. The baseline in section 3 was written from documentation and may be inexact.
2. **Work phase by phase** (section 18). Do not start a phase until the previous phase's acceptance tests pass. Each phase ends with: green tests, updated docs, a changelog entry, and a runnable demo script.
3. **Feature-flag everything new** (Cargo features plus runtime flags in `settings.json`). New behaviour defaults to OFF until its phase passes acceptance; once a phase passes, its features become part of the **zero-config default experience** (section 6.10). Safety features (fail-open, kill switch, mTLS) default ON.
4. **Fail-open invariant.** If any Mesh component crashes, hangs, times out or is misconfigured, the user's program must run locally exactly as if Mesh were not installed.
5. **Hard bans:** no VMs, containers or WSL; no kernel driver other than the single pre-launch gate driver specified in section 6.11 and Phase 9 (which is part of v2, not optional); no code injection into third-party processes (except the opt-in experimental Phase 8, never into protected, anti-cheat or system processes).
6. **Pure algorithms.** Everything in `mesh-algorithms` is a deterministic pure function (seeded RNG, no clock, no I/O) so it can be unit-tested, property-tested and replayed in the simulator.
7. **Windows API access** goes only through the new `mesh-winplat` crate (built on the `windows` crate). Every `unsafe` block carries a `// SAFETY:` comment and a test.
8. **Quality bar:** `cargo clippy -- -D warnings`, `cargo fmt`, no `unwrap()`/`expect()` outside tests, `thiserror` for errors, `tracing` for logs, `cargo deny` and `cargo audit` in CI. Pin all dependency versions. Justify every new dependency in the PR description.
9. **Backward compatibility:** the `mesh run` CLI, the `127.0.0.1:9797` REST API and the existing NDJSON event stream keep working. New behaviour is additive.
10. At the end of each phase print a **"Phase N report"**: what was built, tests added, measurements taken, open issues.

---

## 1. Mission and an honest definition of "offload anything"

**Mission.** When a machine joins a Mesh room, Mesh becomes an always-on layer on that Windows PC. Every process is observed and classified. Any workload that cannot run well locally (not enough RAM, CPU, VRAM or GPU, or the owner's machine is under pressure) is routed to the best peer, automatically, without the user changing how they launch programs.

**Honest scope (DECISION).** On native Windows, no tool can freeze an arbitrary running process and resume it elsewhere with its memory, handles and GPU state intact. The research for this spec confirms it: Linux checkpoint/restore (CRIU) has no Windows equivalent; NVIDIA's GPU checkpoint support does not migrate between GPUs; Hyper-V live migration with GPU partitioning works only on supported server GPUs, not consumer RTX laptops. So "anything" means **universal coverage with the best strategy per task type**:

| Class | Examples | Strategy | Decided | What moves | What is lost if moved mid-run |
|---|---|---|---|---|---|
| **A1 Restartable batch** | scripts, CLI tools, compilers, tests | Remote execution with environment virtualization | at launch, or reactively (freeze, then restart remotely) | whole task, restarted | progress since start |
| **A2 Chunkable** | ffmpeg, Blender, builds, map-style Python, test suites | Split into chunks, schedule chunks across nodes | at launch; reactive re-queue of unfinished chunks only | chunks | only in-flight chunks |
| **B Model serving** | Ollama, llama.cpp, LM Studio, OpenAI-compatible endpoints | Endpoint gateway routes each request; model placement; layer split when needed | per request | requests and model weights (via CAS) | the in-flight request's KV cache |
| **C Interactive GPU/GUI** | games, CAD, GUI apps | Run on the worker from launch; stream display back | at launch only | the whole session lives on the worker | cannot migrate mid-session |
| **D Pinned** | OS, security software, device-bound apps, anti-cheat-protected games (default compatibility safeguard, overridable) | Never offloaded by default; local relief only | n/a | nothing | n/a |
| **Relief (all classes)** | any local process that cannot be moved | Throttle, trim, deprioritize, suspend background work | continuously | nothing | nothing |

**Pause-and-continue semantics (DECISION).** "Pause for milliseconds and continue through the mesh" is implemented as the **Freeze-Decide-Resume** protocol (section 8.5): freeze the job in tens of milliseconds, decide using cached data, then either thaw locally (with throttling) or terminate-and-redispatch (restartable and chunkable classes only). State is never migrated; work is restarted or re-queued.

**Coverage metric.** The UI and the test suite report: of all "heavy" processes (those that crossed a pressure threshold), the percentage handled by each strategy (route, restart, chunk, gateway, stream, relief). The goal is that no heavy process ends in "ignored".

---

## 2. Hard constraints

1. Native Windows 10 22H2 / Windows 11, x64, on every node. No VM, container, WSL or hypervisor layer.
2. User-mode except for one small kernel pre-launch gate driver (section 6.11, Phase 9, part of v2). The product must still work, fail-open and with reduced coverage, when that driver is not loaded.
3. LAN only. No cloud dependency. Works on Wi-Fi, strongly prefers wired or 5 GHz.
4. Default-deny security: mTLS between all nodes, sandboxed remote execution, explicit consent screen when a node joins.
5. Everything Mesh does to a process is reversible, logged and visible in the UI ("why was this offloaded?").
6. Rust stable toolchain, Cargo workspace. React/TypeScript + Tauri for the desktop UI. The kernel gate driver is C with the Windows Driver Kit unless a maintained Rust driver framework proves stable (**VERIFY**).
7. **Neutral tool (DECISION).** Mesh only moves compute and display between devices the user owns or controls. It does not check, enforce or report software licenses or usage rules, and it contains no feature intended to bypass any such rule. What users run is their responsibility.

---

## 3. Baseline and delta

### 3.1 Baseline (from the project documentation; confirm against the code)

- **mesh-daemon** (`apps/mesh-daemon`): cluster coordinator. REST `:8080`, gRPC `:50051`, UDP discovery beacon `:50000` (every 2 s, directed broadcast per adapter PrefixLength), SQLite `mesh.db`, optional worker loop.
- **mesh-agent** (`apps/mesh-agent`): per-device local gate. Loopback REST `127.0.0.1:9797`, telemetry sampler, `decide()` admission against `reserve_cpu_percent`, `reserve_memory_bytes`, `reserve_vram_bytes` in `settings.json`, artifact staging (`offload::prepare`) and restore with SHA-256, worker duty.
- **mesh CLI** (`apps/mesh-cli`): `mesh run ...` to `/v1/run`, NDJSON progress.
- **mesh-desktop** (`apps/desktop`): Tauri + React. Room create/join with 6-digit pairing code, Overview, Task History, Nodes, Settings.
- **mesh-algorithms**: `placement.rs` (lowest estimated_ms), `priority.rs` (tier + age). **mesh-types**: shared structs.
- **Runtimes:** `native`, `python`, `llm` (Ollama), `render` (Blender, FFmpeg).
- **Modes:** SINGLE (host-only submit, `admin_agent_node_id` authorized) and MULTIPLE (any trusted member).
- **Lifecycle:** QUEUED, then RUNNING (lease + monotonically increasing fencing token), heartbeats about every 5 s, `reap_nodes` marks suspect/offline, then COMPLETED/FAILED with output artifacts uploaded to `/api/v1/tasks/<id>/artifacts/out/<file>`.
- **Already fixed (keep fixed, add regression tests):** /20 subnet discovery, SINGLE-mode admin 403, desktop UI bypassing the threshold gate, temp working dir for UI runs.
- **Known limitation to remove:** only jobs submitted through `mesh run` / `/v1/run` / the UI are evaluated. Standalone programs are invisible to Mesh.

### 3.2 Delta

| Area | Keep | Change | Add | Remove |
|---|---|---|---|---|
| Admission | reserve semantics, `decide()` contract | from job-submission-only to always-on watcher + governor + decision engine | Freeze-Decide-Resume, relief ladder, decision log | nothing |
| Placement | `mesh-algorithms` crate, priority tiers | from lowest-`estimated_ms` to filter, score, reserve with a resource ledger | late binding, backfill, DRF fairness, preemption, gang scheduling, calibration | single-score heuristic |
| Data | SHA-256 at the REST boundary | internal BLAKE3 content-addressed store, peer-to-peer fetch, Merkle input trees | FastCDC chunking for models | uploading every artifact through the coordinator |
| Network | REST/gRPC ports, UDP beacon | mTLS everywhere, authenticated beacons, QUIC data plane | bandwidth/RTT matrix, phi-accrual failure detector | plain HTTP control (after migration) |
| Coordinator | SQLite, lease/fencing | elected (not tied to the host laptop), reconciliation after restart | Raft replication (3+ voters) or standby failover | coordinator pinned to host |
| Workers | runtimes list | sandboxed execution (restricted token, job limits, ACL jail, firewall) | capability manifest, auto-provisioning of portable tools | unsandboxed `native` runtime |
| LLM | `llm` runtime | endpoint gateway + model placement | layer-split planner using llama.cpp RPC behind mTLS | exposing raw RPC ports |
| Interactive | nothing | n/a | streaming tier (Sunshine/Apollo + Moonlight) | n/a |

**New crates and apps (names are final):**

- `crates/mesh-winplat`: safe wrappers for ETW, Job Objects, PDH, DXGI, NVML (dynamic load), tokens, firewall rules, process control.
- `crates/mesh-classifier`: rules plus learned classification.
- `crates/mesh-profile`: resource-profile store and prediction.
- `crates/mesh-cas`: BLAKE3 content-addressed store, Merkle trees, FastCDC, transfer.
- `crates/mesh-net`: QUIC/mTLS, gRPC glue, authenticated discovery, bandwidth estimator.
- `crates/mesh-exec`: worker executor, sandbox, output capture.
- `crates/mesh-adapters`: ffmpeg, Blender, build, Python-map, test-shard planners.
- `crates/mesh-llm`: LLM gateway, model planner, RPC tunnel.
- `crates/mesh-stream`: Sunshine/Apollo orchestration.
- `crates/mesh-sim`: discrete-event simulator and trace replay.
- `apps/mesh-launch`: the IFEO launcher/proxy executable.
- `drivers/mesh-gate`: the kernel pre-launch gate driver (section 6.11, Phase 9).
- `mesh-agent` becomes a Windows service (`MeshAgent`) plus a per-session helper.

---

## 4. Research findings that shape this design

Each finding is paraphrased; sources are listed in Appendix C.

- **S1. Process virtualization is the proven way to offload arbitrary Windows processes, at launch.** Incredibuild intercepts process creation, ships the process and its inputs to an idle helper, and intercepts the remote process's file-system and registry requests so it sees the initiator's environment. The helper needs only an agent, not the toolchain. Inputs are compressed and cached. Best fit: lots of computation, little data. This is Mesh's core model for classes A1/A2.
- **S2. Job Objects give resource notifications and limits.** A notification limit sends a message to the job's completion port without stopping the process (delivery of notification-limit messages is guaranteed); an enforced limit makes allocations fail. A job can be tied to only one completion port, so Mesh must own the port. Nested jobs are supported on Windows 8+.
- **S3. ETW is a user-mode-consumable, system-wide event source.** Process start/stop events cover every process without instrumentation; ImageLoad and FileIo providers exist. Real-time delivery can lag by seconds, so ETW is for observation, not gating. It requires elevation.
- **S4. IFEO (Image File Execution Options) can put a launcher in front of a specific exe.** It is implemented in user-mode `CreateProcess`; it is skipped only when the debug creation flags are used; the caller receives the launcher's process handle, not the real program's. It is per executable name, not global.
- **S5. HTCondor is the reference design for desktop cycle scavenging.** Matchmaking with Requirements and Rank expressions; machine-owner policies START, SUSPEND, CONTINUE, PREEMPT, KILL; the owner always wins; vacate with a grace time. Mesh adopts these ideas for worker-owner protection.
- **S6. Bazel's Remote Execution API** models work as an Action (command digest + input-root Merkle digest + platform), with a content-addressable store and an action cache keyed by the action digest. Mesh's data model and cache follow this shape.
- **S7. Sparrow (power-of-two choices, batch sampling, late binding)** shows that stale load information causes placement races, and that reserving then confirming at the worker avoids them. A follow-up paper notes a node can look reservable but fail admission at commit time under multi-resource constraints, so confirmation must re-check all dimensions.
- **S8. Dominant Resource Fairness (DRF)** equalizes each user's largest resource share across CPU, memory and GPU. Mesh uses weighted DRF between users in MULTIPLE mode.
- **S9. llama.cpp RPC** can spread model layers across hosts, supports a local tensor cache and Windows builds, but its own documentation calls it insecure and says never to run it on an open network. A benchmark write-up says it is for capacity, not speed. **prima.cpp** targets heterogeneous home clusters over Wi-Fi and reports large latency reductions versus llama.cpp, exo and dllama (author-reported).
- **S10. Sunshine/Apollo + Moonlight** stream a host's screen with hardware encoding. Apollo adds a Windows virtual display (SudoVDA) that matches the client's resolution, per-client permissions, and app launch. Limits: needs a hardware encoder and 5 GHz or wired links; multiple simultaneous virtual displays are awkward.
- **S11. ProjFS (Projected File System)** is a Windows optional component (since 1809) that lets a user-mode provider project a virtual directory and hydrate files on demand. It assumes a fast backing store; for slow stores Microsoft points to the Cloud Files API.
- **S12. Chromium's Windows sandbox** is user-mode only: restricted token + job object + alternate desktop + integrity level, no driver, no admin required. It also warns that the job object can bound CPU, memory and I/O.
- **S13. BLAKE3 verified streaming over QUIC** (iroh-blobs) is a ready model for content-addressed peer transfer, though its current release is labeled not production-quality (a 0.35 release is the recommended stable line). Plan to use `quinn` + `blake3` directly and treat iroh-blobs as optional.
- **S14. openraft** (Rust, Tokio) is production-used (e.g. in Databend's meta-service) but its API is not stable before 1.0. Pin the 0.9 line.
- **S15. WDDM telemetry rules.** Under WDDM the kernel memory manager owns GPU allocations, so NVML per-process VRAM returns "not available"; DXGI `QueryVideoMemoryInfo` reports only the calling process; use PDH counters `GPU Adapter Memory\Dedicated Usage` (device) and `GPU Process Memory(*)\Dedicated Usage` (per process), and `GPU Engine(*)\Utilization Percentage` for engine load.
- **S16. Why there is no live migration:** CRIU is Linux-only; NVIDIA `cuda-checkpoint` has restrictions (no GPU migration, x64, single-process); Hyper-V GPU-P live migration is limited to supported server GPUs. See section 19.
- **S17. Chunked video encoding** (Av1an-style): detect scene or keyframe boundaries, encode chunks in parallel, concatenate, resume interrupted jobs, queue larger chunks first.
- **S18. Process freezing on Windows** uses either the job-object freeze information class (via `NtSetInformationJobObject`, undocumented class) or `NtSuspendProcess`/`NtResumeProcess` (undocumented ntdll, suspends all threads; there is no per-process suspend count, only per-thread). Both are used by malware too, so Mesh binaries must be code-signed and documented to avoid antivirus false positives.

---

## 5. Target architecture

### 5.1 Process model (per node)

```
+---------------------------------------------------------------------------+
|  Windows node                                                             |
|                                                                           |
|  MeshAgent (Windows service, LocalSystem, delayed auto-start)             |
|   |- telemetry      (PDH, GlobalMemoryStatusEx, DXGI/NVML, power, owner)  |
|   |- watcher        (ETW process start/stop; process tree; classifier)    |
|   |- governor       (Job Objects, freeze/thaw, priority/EcoQoS, relief)    |
|   |- decider        (Freeze-Decide-Resume, cost model, decision log)       |
|   |- profile store  (resource profiles, node speed factors)                |
|   |- cas            (BLAKE3 store, Merkle trees, peer fetch over QUIC)     |
|   |- exec           (worker side: sandbox, run, capture outputs)           |
|   |- llm gateway    (Ollama/OpenAI-compatible endpoint proxy, RPC tunnel)  |
|   |- stream         (Sunshine/Apollo orchestration)                        |
|   '- control client  (gRPC over mTLS to the coordinator)                   |
|                                                                           |
|  mesh-agent-user (per-session helper: foreground app, fullscreen state,   |
|                   session-bound launches, tray notifications)             |
|  mesh-launch.exe (IFEO launcher/proxy; talks to agent over a named pipe)  |
|  mesh-gate.sys   (kernel pre-launch gate, Phase 9; fail-open)             |
|  mesh.exe        (CLI)      mesh-desktop (Tauri UI)                       |
|                                                                           |
|  mesh-daemon (coordinator role; runs on the elected node, see 15.2)       |
|   |- registry (nodes, certs, policies)   |- task table + resource ledger  |
|   |- scheduler (filter, score, reserve)  |- artifact index                |
|   '- state store (SQLite; replicated by Raft when 3+ voters)              |
+---------------------------------------------------------------------------+

Control plane: gRPC over mTLS (existing :50051 extended).   REST :8080 kept, mTLS.
Data plane   : QUIC (quinn) + mTLS, ALPNs  mesh/cas/1  mesh/stream/1  mesh/rpc/1
Discovery    : UDP beacon :50000 (now HMAC-signed with a room key) + ARP/subnet fallback
```

### 5.2 Responsibilities in one sentence each

- **Watcher**: sees every process start, builds the process tree, hands each new process to the classifier.
- **Classifier**: assigns class A1/A2/B/C/D and restartability from rules plus learned profiles.
- **Governor**: owns Job Objects, limits, freeze/thaw, priority, relief actions. Never blocks the user for longer than the freeze budget.
- **Decider (agent)**: decides local, remote, chunk, gateway, stream or relief for one task, using the cost model in section 8.
- **Scheduler (coordinator)**: picks the node(s) using filter, score and reserve (section 10).
- **CAS**: moves bytes by content hash; never re-sends what a peer already has.
- **Exec (worker)**: runs the task in a sandbox, captures outputs, reports with fencing token.
- **LLM gateway / Stream orchestrator**: class B and C specializations.

### 5.3 Data flow for a heavy task (class A1), end to end

1. A program starts (via `mesh run`, the UI, the IFEO launcher, or observed by ETW).
2. Agent classifies it, looks up its resource profile, and runs the decision engine. Outcome: `Local`, `Remote`, `Chunk`, `Gateway`, `Stream` or `Relief`.
3. For `Remote`: the agent builds the `TaskSpec` (section 7), hashes inputs into a Merkle tree (reusing the learned access manifest), and submits to the coordinator.
4. The scheduler filters and scores nodes, places a reservation, the worker confirms (re-checking all resources), and the lease is issued with a fencing token.
5. The worker pulls missing blobs peer-to-peer, materializes the input tree, starts the sandboxed process, streams stdout/stderr and progress.
6. On exit, the worker uploads outputs to its CAS, reports the result digest with the fencing token. The coordinator commits it once.
7. The initiator pulls the output tree, verifies BLAKE3 (and SHA-256 at the REST boundary), restores atomically into the original working directory, and the caller sees the exit code and files as if the program had run locally.

---

## 6. Windows platform layer (`mesh-winplat`, `mesh-agent`)

### 6.1 Service model

- `MeshAgent` runs as a Windows service (LocalSystem, delayed auto-start), because ETW kernel sessions and cross-session process control need elevation. **DECISION:** by default Mesh manages only processes of interactive users it can legitimately open; it does not enable `SeDebugPrivilege` unless the admin turns on "manage all users' processes".
- `mesh-agent-user` runs in each interactive session. It reports foreground window, fullscreen/presentation state, idle time, session lock state, and performs session-bound launches (class C).
- IPC between launcher, helper and service uses named pipes with explicit ACLs. Keep the loopback REST API for the CLI and UI.

### 6.2 Activation lifecycle (the "join the room and everything just works" requirement)

**Activate() on create/join room:**
1. Show a consent screen listing exactly what Mesh will do on this PC (observe processes, throttle, route heavy tasks, accept remote tasks from the room, which folders may be staged). The user must accept.
2. Obtain the node certificate from the room CA (section 14).
3. Start telemetry, ETW watcher, governor, CAS, exec (if contribution mode allows), LLM gateway (if enabled).
4. Enable **zero-config mode** (section 6.10): no lists, folders or flags for the user. Mesh itself adds and removes IFEO entries for executables it has learned are heavy and restartable. Every Mesh-managed registry value carries a `MeshManaged=1` marker so cleanup cannot remove anything else.
5. Optionally set user-level environment variables (for example the Ollama endpoint variable, **VERIFY** the exact name and that the Ollama CLI honors it) so local LLM tools talk to the gateway.
6. Register with the coordinator and start publishing the node advertisement.

**Deactivate() on leave, uninstall, service stop or crash recovery:**
Remove all `MeshManaged` IFEO keys, restore environment variables, stop the gateway, thaw anything frozen, release job associations, flush logs. **At every service start**, reconcile: if this node is not in a room, remove all `MeshManaged` registry entries (self-healing after crashes).

### 6.3 Telemetry that is actually correct

Replace the current sampler with these sources (sample every 1 s, smooth with EWMA alpha 0.3, publish every 2 s):

| Signal | Source | Notes |
|---|---|---|
| CPU load | PDH `\Processor Information(_Total)\% Processor Utility` (fallback `% Processor Time`) | Utility accounts for frequency; also read `% of Maximum Frequency` as a throttling proxy |
| RAM | `GlobalMemoryStatusEx`, `GetPerformanceInfo` | Use **available** memory, not "free"; track **commit charge vs commit limit**; subscribe to `CreateMemoryResourceNotification(LowMemoryResourceNotification)` for an instant pressure signal |
| VRAM (device) | PDH `\GPU Adapter Memory(*)\Dedicated Usage` + DXGI adapter `DedicatedVideoMemory` | Do **not** use DXGI `QueryVideoMemoryInfo` for device-wide use: it reports the calling process only |
| VRAM (per process) | PDH `\GPU Process Memory(*)\Dedicated Usage` | NVML per-process queries are unavailable under WDDM |
| GPU engines | PDH `\GPU Engine(*)\Utilization Percentage`, aggregated per engine (3D, Compute, Video Encode); take the busiest engine | First PDH sample of a rate counter is empty; handle `PDH_NO_DATA` |
| NVIDIA extras | NVML loaded dynamically (absent is normal) | device-level free/total, clocks, temperature, power |
| Disk | free bytes on the CAS volume, queue length | |
| Network | link type and Wi-Fi band/signal (`GetAdaptersAddresses`, WLAN API), RTT and bandwidth probes | probes in section 13.4 |
| Power | `GetSystemPowerStatus` (AC/battery), power plan | laptops on battery are excluded as workers by default |
| Thermal proxy | processor performance as % of max frequency | direct temperature is unreliable on Windows; treat throttling as the signal |
| Owner activity | `GetLastInputInfo` idle time; fullscreen/busy state (**VERIFY** `SHQueryUserNotificationState`); session lock state | drives owner-first policy |

All of these go into the `NodeAd` struct (Appendix B). Validate the new sampler against Task Manager: CPU, RAM and VRAM must agree within 5%.

**Reserve semantics (DECISION):** keep the existing `settings.json` fields for compatibility, but document and implement them as: `cpu_busy_threshold_percent` (existing `reserve_cpu_percent`, offload when sustained load exceeds it), `reserve_memory_bytes`, `reserve_vram_bytes` (never let Mesh-admitted work push available memory/VRAM below these). Add an **adaptive reserve**: `effective_reserve = max(user_reserve, os_baseline + 0.5 * foreground_app_working_set)`.

### 6.4 Process watcher (ETW)

- Start a real-time ETW session `MeshProcWatch` with the kernel process provider (start/stop). Use `ferrisetw` or `windows-erg`, or raw `windows` crate calls (**VERIFY** which is stable on the pinned Rust version).
- Maintain a process tree: pid, ppid, image path, command line, session id, token elevation, start time, whether the process is already in a job (`IsProcessInJob`, `QueryInformationJobObject`).
- ETW delivery can lag by seconds, so **ETW never gates a launch**. It is used for observation, classification, tracing and reactive relief. Gating happens only in `mesh run`, the UI, shims and the IFEO launcher.
- ImageLoad and FileIo providers are enabled **only** for processes under active tracing (section 12.2) because of their volume.
- Ignore list: see 6.8. Target: miss rate below 1% over 1000 launches; record p95 detection latency.

### 6.5 Governor (Job Objects)

- Every process Mesh launches itself (CLI, UI, launcher) is created suspended, assigned to a Mesh job, then resumed. This is the reliable path.
- For processes launched by others, try `AssignProcessToJobObject` into a **nested** job (Windows 8+). If the process is already in a job that forbids it, fall back to monitor-only plus relief actions that need no job (priority, working-set trim).
- **Two job types:**
  - *Local watch jobs*: **notification** limits only (`JobMemoryLimit`, I/O bytes, user time), so Mesh learns of pressure without breaking the program. Mesh owns the single completion port.
  - *Remote sandbox jobs* (worker side): **enforced** limits (committed memory, active process count, CPU rate cap, `KILL_ON_JOB_CLOSE`).
- Relief primitives: `SetPriorityClass`, EcoQoS via `SetProcessInformation(ProcessPowerThrottling)`, job CPU rate control, `EmptyWorkingSet` for background non-critical processes, suspend background batch tasks.

### 6.6 Freeze / thaw

- Preferred: job freeze through `NtSetInformationJobObject` with the freeze information class (**VERIFY** feature detection per Windows build). Fallback 1: `NtSuspendProcess`/`NtResumeProcess` from ntdll. Fallback 2: per-thread `SuspendThread` with a thread snapshot.
- **Freeze budget:** the decision must finish within 100 ms using cached profile and cached peer advertisements. Hard cap 250 ms. If the decision is not ready, thaw and continue locally under relief while the decision completes asynchronously.
- **Dead-man timer:** any freeze auto-thaws after 2 s unless refreshed by the decider.
- Never freeze: class D, critical processes, Mesh itself, or the process owning the foreground window when the freeze would exceed 50 ms.

### 6.7 Launch gate

Four entry points, in order of preference:
1. `mesh run -- <command>` (CLI) and the desktop UI "Run with Mesh".
2. **Shims:** `C:\ProgramData\Mesh-Compute\shims\<tool>.exe` placed first on PATH for opted-in tools (ffmpeg, blender, python, cargo, etc.) that call the agent, then exec the real tool.
3. **IFEO launcher** `mesh-launch.exe` for executables that Mesh itself selects from learned profiles (the auto-managed accelerator; users never edit this list; S4):
   - Registry: `HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\<exe>\Debugger` set to the launcher path (do both 64-bit and Wow6432Node hives).
   - Launcher algorithm: (1) if the agent pipe is unreachable or not answering within 150 ms, **run the real program directly (fail-open)**; (2) read command line, environment, cwd; (3) ask the agent for a decision; (4) if local: start the real exe with `DEBUG_ONLY_THIS_PROCESS` (this is what bypasses IFEO), detach with `DebugActiveProcessStop` as early as possible, assign to a Mesh job, then stay alive as a **proxy**: inherit stdio, forward Ctrl+C/Ctrl+Break, mirror the exit code; (5) if remote: run the remote task and mirror stdout/stderr/exit code.
   - Caveats to test and document: callers get the launcher's PID/handle, not the program's; a brief debugger-attached window may be visible to some programs (maintain a bypass list); only executables Mesh has selected are redirected, and entries are removed automatically if the executable stops being heavy or the node leaves the room.
   - **Argument gating:** for broad executables (python.exe, node.exe) the launcher inspects the command line and passes through in under 15 ms (p95) unless it matches an allowlisted pattern (script path, project root).
4. Optional parent hooks for build tools: Phase 8 only.

### 6.8 Exclusions (default, core entries not user-removable)

System and session processes (System, smss, csrss, wininit, winlogon, services, lsass, svchost, dwm, explorer, fontdrvhost, and similar), security software, anti-cheat services and drivers (detect by service/driver presence; compatibility safeguard because kernel anti-cheat can flag drivers and hooks, overridable in advanced settings), remote-access and streaming hosts, VPN and password-manager clients, input-method and accessibility tools, Microsoft Store/UWP app hosts, Mesh's own binaries, any process that is protected (PPL) or more privileged than the agent can handle. Users may add more exclusions.

### 6.9 Safe mode

- `mesh panic` (CLI) and tray "Pause Mesh": remove IFEO entries, thaw everything, stop hooks and gateway redirection, return to observe-only.
- **Crash-loop detector:** three agent crashes within 10 minutes automatically disable all interception until the user re-enables it.
- Per-feature kill switches in `settings.json` and a remote "disable on this node" command from the room admin.

### 6.10 Zero-config product mode (DECISION: this is the default experience)

**Goal.** The user does exactly one thing: create or join a room and press Accept once. After that there are no lists, folders, flags or per-app setup. Everything below is automatic. Advanced overrides exist but are hidden and never required.

1. **Observe everything.** Every non-excluded process is observed from the moment it starts (ETW watcher, 6.4).
2. **Launch window.** Each new process gets a decision window (default the first 3 s, `launch_window_ms`). During it the watcher classifies the process, the profile store predicts its needs, and the decider chooses. A process predicted heavy (from a profile or from this device's known limits) is frozen inside the window and routed. After the window, only pressure monitoring continues.
3. **Capability gate (predict before start).** Each node publishes its real limits (RAM, VRAM, GPU class). Resource profiles are shared across the room (section 9), so the first time any node ran an app, every node learns what it needs. On a 4 GB host, an app known to need 6 GB is routed during the launch window without waiting for pressure.
4. **App inventory (auto-discovery).** Every node scans and publishes what is installed: Start-menu shortcuts, Uninstall registry entries, PATH tools, game-library manifests for Steam, Epic and GOG (**VERIFY** file locations), and portable tools. The decider uses this to know where each app can run. The user maintains no list.
5. **Auto-managed accelerator (IFEO).** Mesh adds and removes IFEO entries itself for executables it has learned are heavy and restartable, so repeat launches are gated **before they start** (zero lost progress). Entries are marked, reversible, fail-open and removed on leave.
6. **Interactive apps and games: auto-redirect.** If a class C app starts and this machine is predicted unable to run it well, and another node with enough GPU has the same app installed and is stream-ready, Mesh closes the local start (the user loses only the seconds of loading), starts it on that node, opens the stream and shows one toast ("Running Game X on Dharshan. Undo"). If no node has the app installed, the user gets one notification, the app continues locally with relief, and Mesh offers to ask the other owner to install it. Mesh never installs software on a worker without that worker owner's approval.
7. **No questions.** The only prompts are the one-time join consent, a first-time stream consent on the **worker owner's** side (streaming uses their interactive session), and rare errors.
8. **Undo and transparency.** Every automatic action has an Undo button in its toast and a line in the decision log. One master switch pauses everything.
9. **Safe defaults stay.** Class D exclusions, the anti-cheat compatibility safeguard (kernel anti-cheat can flag drivers and hooks; overridable in advanced settings), fail-open and the crash-loop disable all still apply.

**Honest cost.** For a process that started normally and was not caught by the accelerator, the only option is restart elsewhere, so progress made before the decision is lost. The launch window and the accelerator keep that to seconds for repeat apps. With the Phase 9 gate driver loaded, every launch is gated before it runs and nothing is lost. When the driver is not loaded (not installed, disabled, or blocked by Secure Boot policy), detection falls back to ETW delivery latency (**VERIFY** on target hardware; target p95 under 1 s).

### 6.11 Kernel pre-launch gate (`mesh-gate.sys`), part of v2

**Purpose.** Gate every process before it runs: true zero-config, zero lost progress, no per-app lists.

**Documented mechanism.** A driver registers a process-creation callback with `PsSetCreateProcessNotifyRoutineEx`. Microsoft documents that the callback runs after the new process's initial thread is created but before that thread begins running, in the context of the creating thread at PASSIVE_LEVEL, and that the driver can make the creation fail by setting `CreationStatus`. Up to 64 such callbacks can be registered system-wide.

**Design (keep the driver tiny, under about 1,000 lines, no policy in the kernel):**
- **Channel:** a filter communication port or a control device with inverted-call IOCTLs (**VERIFY** which is simpler and safer). Message to the service: `{pid, ppid, creator_pid, session_id, image_path, image_file_id, command_line, elevation}`. Verdict from the service: `Allow`, `AllowFrozen`, `Deny(NTSTATUS)`.
- **Fast path in the kernel:** a verdict cache keyed by (image file id, size, last-write time) populated by the service with a TTL. A hit allows the launch immediately with no round trip. Most launches are cache hits (known light programs).
- **Slow path:** for unknown or known-heavy images the callback waits for the service's verdict with a hard timeout of 100 ms (configurable, never above 150 ms), then **fails open (Allow)**. It also fails open if the service is not connected, if the driver is in safe mode, or if the image is on the kernel's small protected list.
- **Deadlock and safety rules:** never wait on processes created by the Mesh service or its descendants; never gate session-0 critical system processes; hold no locks while waiting; verify with Driver Verifier; every error path returns Allow.
- **Redirect for `AllowFrozen`:** the service suspends the new process before returning, so it starts frozen (a placeholder), then decides. Local: resume it. Remote: run the task on the worker and mirror the outcome onto the placeholder: duplicate its standard handles to write the remote stdout/stderr into the caller's pipes (**VERIFY** the handle technique, including shared-console cases), then terminate the placeholder with the remote exit code so the parent sees a normal exit. Class C: terminate the placeholder and start the stream. `Deny` is used only when the user explicitly blocks an app.
- **Operations:** the driver unloads on service uninstall; a kill switch (service command plus a boot-time safe-mode flag); versioned protocol; no network code in the kernel; crash-dump collection documented.
- **Build and signing:** Windows Driver Kit. Development on lab machines using test-signing (**VERIFY** the exact procedure). Release builds must be signed through Microsoft's Hardware Dev Center, which requires an EV code-signing certificate and HLK test results; Secure Boot machines load only Microsoft-signed drivers.
- **Coexistence:** other security products also register process callbacks (the 64-callback limit applies). Test with Windows Defender and common third-party antivirus.

**Fallback.** When the driver is not loaded, the ETW watcher plus the auto-managed IFEO accelerator (6.10) continue to work, with the lost-progress cost described there.

---

## 7. Task model and classification

### 7.1 TaskSpec (modeled on the Bazel Remote Execution Action, S6)

```
TaskSpec {
  task_id, attempt, origin_node_id, submitted_by, idempotency_key
  command: { argv[], env{}, cwd, path_map[] }
  input_root: Digest              // Merkle root of the input tree (section 12)
  tool_closure: Digest?           // optional: portable tool files shipped from CAS
  platform: { os_build_min/max, arch, runtimes_required[], gpu: GpuReq? }
  resources: ResourceRequest      // declared or predicted (section 9)
  class: A1 | A2 | B | C | D
  restartability: Restartable | Chunkable(planner) | AppCheckpoint | StreamOnly | Pinned
  priority: Interactive | Normal | Batch | Scavenger
  policy: { allow_remote, allow_stream, sensitivity, require_nodes[], avoid_nodes[], deadline? }
  outputs: declared files/dirs | CaptureWrites(cwd)
  timeout, progress_extractor?
}
ResourceRequest { cpu_cores, mem_bytes (peak), commit_bytes, vram_bytes, gpu_time_share,
                  disk_bytes, net_bps, wall_hint_ms }
```

The action digest (command digest + input root + platform) is the **action-cache key**: an identical task whose inputs are unchanged returns the cached result without running (opt-in per task, off for non-deterministic tools).

### 7.2 Classification pipeline (first match wins; implemented in `mesh-classifier`)

1. **User overrides**: always-local, always-offload, per-executable rules.
2. **Exclusion list** (6.8): class D.
3. **Known-tool registry** (adapters): ffmpeg, blender, cl/link/msbuild/rustc/cargo, pytest, ollama, llama-server, lmstudio, known game launchers, etc. maps to A2, B or C.
4. **Static traits**: PE subsystem (console vs GUI); imports (d3d11/d3d12/vulkan/opengl suggest GPU graphics; nvcuda/cudart suggest CUDA compute; ggml/llama suggest LLM); signer; anti-cheat markers (class D).
5. **Dynamic traits** (first 3 s, from ETW and PDH): window creation or fullscreen (interactive), console attached to a terminal with stdin reads (interactive), child-process fan-out (build-like), large writes under cwd, sustained GPU 3D/Compute load.
6. **Learned profile** (section 9) overrides defaults when confidence is high.
7. **Default**: console and non-interactive gives A1; anything with a window and unknown gives D (conservative) unless the user marks it streamable.

### 7.3 Task state machine

```
Created -> Classified -> Admitted{Local | Remote | Chunk | Gateway | Stream | Relief | Deny}
Remote path:
  Queued -> Reserved(TTL 10s) -> Confirmed -> Staging -> Running
  Running -> Suspended (owner returned / pressure) -> Running | Preempted -> Queued(attempt+1)
  Running -> Finalizing -> Committed(Completed) | Failed | Cancelled | Lost
```

Rules: every transition is persisted; every lease carries a **fencing token**; only the current token may commit a result; `Lost` (worker silent beyond the failure detector) requeues with `attempt+1` (max 3 for Restartable, then `Failed` with a clear reason).

---

## 8. Decision engine (agent side)

### 8.1 Decision points

1. **Launch-time** (CLI, UI, shim, IFEO launcher): full cost-model decision, up to 150 ms.
2. **Reactive** (Job Object notification, memory-pressure event, owner activity): Freeze-Decide-Resume (8.5).
3. **Periodic review** (every 5 s for long-running local tasks): re-evaluate if a better option now exists (for example a worker became idle). Re-migration is allowed only for Restartable or Chunkable tasks and obeys the anti-thrash rules in 8.4.

### 8.2 Inputs and outputs

Inputs: local `NodeAd`, cached peer `NodeAd`s (age-stamped), the `TaskSpec` (declared or predicted resources), policy, bandwidth/RTT matrix, resource profile, node speed factors.
Outputs: `Decision { action, target_nodes[], reason_codes[], predicted_times, scores }`. Always written to the decision log so the UI can answer "why?".

### 8.3 Cost model

```
T_total(node)   = T_wait(node) + T_stage(node) + T_compute(node) + T_return(node)

T_stage(node)   = missing_bytes(node) / BW(src->node) + 2 * RTT(src,node)
                  // missing_bytes uses the node's CAS contents (Merkle diff)
T_compute(node) = ref_seconds(class, profile) / speed(node, class)
                  * (1 + gamma * utilization_after(node))          // gamma default 0.5
T_return(node)  = output_bytes / BW(node->origin)
T_wait(node)    = predicted time until the node's ledger can fit the request

T_local         = T_wait_local + T_compute_local * (1 + gamma * utilization_after_local)
                  = infinity if the request does not fit local headroom after reserves
owner_penalty   = w_owner * predicted_UI_impact_if_run_locally   // 0 when the owner is idle
```

`speed(node, class)` starts from micro-benchmarks and is **calibrated online**: after every task, `speed <- 0.8*speed + 0.2*(ref_time/actual_time)` per node and class.

### 8.4 Choice rule and anti-thrash

- **Hard rule:** if the request does not fit local headroom (after reserves), local is infeasible and the best feasible remote is chosen. If no remote is feasible: queue (if `allow_queue`), or Relief, or Deny with an explanation.
- **Soft rule:** choose remote only if `T_local + owner_penalty - T_remote_best >= max(3 s, 0.2 * T_local)`.
- **Short-task cutoff:** if predicted wall time is under 5 s and local is feasible, run locally.
- **Hysteresis:** minimum residency 30 s on a node before re-migration; at most 2 migrations per task; after an OOM-triggered move, double the memory request on retry.
- **Staleness guard:** peer advertisements older than 3 heartbeats are treated as unavailable for new placement.

### 8.5 Freeze-Decide-Resume protocol

```
on pressure_event(proc_tree P):
    if P.class in {D} or P is critical: relief_only(P); return
    t0 = now()
    freeze(P)                                   // job freeze, <= 50 ms p95
    d = decide_cached(P)                        // cached profile + cached peer ads, budget 100 ms
    if d.action == Local:        thaw(P); apply_relief(P)
    elif d.action == RestartRemote and P.restartability in {Restartable, Chunkable}:
         terminate_tree(P); submit(TaskSpec_from(P), attempt+1)   // progress lost: logged
    elif d.action == Stream or d.action == Gateway:
         thaw(P); mark_next_launch(P.exe, route=d.action)         // applies from the next launch/request
    else:                        thaw(P); apply_relief(P)
    if now() - t0 > 250ms: thaw(P); log("freeze budget exceeded")
    dead-man timer thaws at 2 s regardless
```

**Restart vs. continue test** (for Restartable tasks): restart remotely only if
`T_remote_total + restart_penalty < T_local_remaining_under_pressure`, where `T_local_remaining = (1 - progress) * T_compute_local * pressure_factor` and `progress` comes from the progress extractor (ffmpeg `-progress`, stdout percentage, or 0 if unknown). If memory commit exceeds 95% of the limit (imminent out-of-memory), restart remotely regardless.

### 8.6 Relief ladder (when nothing can move)

In order, stopping when pressure clears: (1) lower priority and enable EcoQoS for background processes; (2) cap CPU of background jobs via job CPU rate control; (3) trim working sets of idle background processes; (4) suspend Batch/Scavenger local tasks; (5) notify the user with the specific cause ("Chrome + X use 90% of RAM"); never kill a user process without consent.

---

## 9. Resource profiling and prediction (`mesh-profile`)

- **ProfileKey** = (executable hash or path, normalized argument signature, input-size bucket = floor(log2(bytes))).
- **Stored per key:** run count; EWMA and t-digest quantiles (P50, P95) of peak working set, peak commit, peak VRAM, CPU-seconds, wall time, bytes read/written, child-process count, progress curve.
- **Admission request** = P95 x 1.15. **Cold start:** class priors (A1: 1 core, 512 MB; B: from model size; C: GPU required) plus a **probe window**: run locally under a watch job for up to 3 s or until commit grows by 256 MB, then decide (this is the "observe, pause, continue elsewhere" path for restartable tasks).
- **Progress extractors:** ffmpeg `-progress` stream, regex rules for stdout percentages, file-growth heuristics. Used for the restart-vs-continue test.
- **LLM memory model** (class B):
  - `weights_bytes` = GGUF file size.
  - `kv_bytes` = 2 x n_layers x n_ctx x n_kv_heads x head_dim x bytes_per_element (f16 = 2).
  - `compute_overhead` default 1 GiB (**VERIFY** per backend).
  - Fits on one device if `weights + kv + overhead <= vram_free - 512 MiB`.
- **Node speed calibration** as in 8.3; **link matrix** from probes (13.4).
- Profiles are local to each node and shared (anonymized key + stats only) with the coordinator so new nodes inherit priors.

---

## 10. Scheduler (coordinator, `mesh-algorithms`)

### 10.1 Overview

Filter, then Score, then Reserve (late binding), then Confirm. A central scheduler is correct for 2 to 20 nodes. Use Sparrow's lessons (S7): never trust stale load data, reserve then confirm at the worker.

### 10.2 State

- **NodeAd** (every 2 s, jittered +/-20%): resources total/available, effective reserves, GPU list with VRAM free, OS build, installed runtimes and tool versions (capability manifest), contribution mode, owner state, battery/AC, link type, CAS digest summary (Bloom filter of held blobs), speed factors.
- **Resource ledger** (coordinator): for each node, resources committed to reserved and running tasks, with predicted finish times. Reconciled from worker heartbeats; the worker is the source of truth for what is running.

### 10.3 Filters (hard constraints; any failure removes the node)

1. Online, trusted, heartbeat fresh (phi-accrual below suspect threshold), contribution mode permits this task class and priority.
2. OS build compatible (needed for system-DLL assumptions), architecture, required runtimes present or provisionable.
3. Free resources after reserves **minus ledger commitments**: CPU cores, RAM, commit, VRAM, disk for staging.
4. GPU requirements (vendor, minimum compute capability or DirectX/encoder features).
5. Power and thermal: not on battery unless allowed; not throttling below 70% of max frequency.
6. Owner policy (S5): node owner active or fullscreen app running means only tasks the owner allows; class C requires an unlocked interactive session and explicit stream consent.
7. Network: RTT and bandwidth to the origin above class minimums (stream: RTT under 20 ms, at least 30 Mbit/s).
8. Security: sandbox healthy; node not quarantined; sensitivity policy satisfied; avoid/require lists.

### 10.4 Scores (each normalized to 0..1, weighted per class; weights live in `settings.json`)

- `S_time = 1 / T_total(node)` normalized across candidates.
- `S_locality = held_input_bytes / total_input_bytes` (tie-breaker; already inside `T_stage`).
- `S_balance`: balanced-allocation score. Prefer nodes whose CPU/RAM/VRAM utilization stays balanced after placement (avoids stranding one resource).
- `S_owner = 1 - predicted_owner_impact` (HTCondor owner-first idea).
- `S_reliability`: EWMA of the node's successful completions and uptime.
- `S_fit`: best-fit packing for Batch/Scavenger (fill nearly full nodes first), least-loaded for Interactive.

| Class | w_time | w_locality | w_balance | w_owner | w_reliability | other |
|---|---|---|---|---|---|---|
| A1/A2 batch | 0.45 | 0.15 | 0.15 | 0.15 | 0.10 | |
| Interactive-priority A | 0.55 | 0.10 | 0.05 | 0.20 | 0.10 | |
| B (LLM) | 0.30 | 0.20 (model cached) | 0.05 | 0.05 | 0.05 | 0.35 `S_fit` (fewest shards, VRAM headroom) |
| C (stream) | 0.20 | 0 | 0 | 0.20 | 0.10 | 0.50 latency (RTT, bandwidth, encoder) |

Break ties with power-of-two-choices using the seeded RNG.

### 10.5 Reserve and confirm (late binding)

```
fn place(task) -> Placement:
    cands = filter(nodes, task)                        // 10.3
    ranked = sort_desc(cands, weighted_score)           // 10.4
    for node in ranked.take(3):
        r = ledger.reserve(node, task.resources, ttl=10s)       // tentative
        ok = node.confirm(task_id, r)                           // worker re-checks ALL dimensions live
        if ok:  return Placement::Granted(node, lease, fencing_token)
        ledger.release(r)                                       // stale view; try next candidate
    return Placement::Wait(estimated_start)
```

The worker's `confirm` re-evaluates real headroom including owner policy, because a node that looked free can be inadmissible at commit time (S7). Reservation expiry returns resources automatically.

### 10.6 Queues, priority, aging, backfill

- Tiers: Interactive > Normal > Batch > Scavenger. Within a tier order by (deadline, age). **Aging:** +1 tier boost per 60 s waiting, capped at Normal for Batch, so nothing starves.
- **EASY backfill:** the head-of-queue task gets a reservation at its earliest feasible start. A later task may start now only if its predicted finish is before the head's reserved start, or it does not use resources the head needs.

### 10.7 Fairness (MULTIPLE mode)

Weighted DRF (S8): `share_u = max over r in {cpu, mem, vram, gpu_time} of alloc_u,r / capacity_r`. Among tasks in the same tier, serve the user with the smallest `share_u / weight_u`. Single-user rooms skip this.

### 10.8 Preemption and owner-first policy (HTCondor-inspired)

Per-node policy expressions with these defaults:
- `START`: owner idle for at least 60 s, or the task is Interactive-priority and the owner allows it.
- `SUSPEND`: owner active and task is Scavenger/Batch.
- `PREEMPT` (vacate): suspended longer than 5 min, or the worker is under memory pressure, or a higher-priority task needs the resources.
- `KILL`: 30 s after a graceful close request (console close event / `WM_CLOSE`, then terminate the job).
Preempted tasks requeue with `attempt+1`, retain their queue age, and are never preempted twice in a row for the same cause.

### 10.9 Gang scheduling and chunk scheduling

- **Gang (multi-node tasks, LLM split):** all-or-nothing reservation with a 10 s timeout; release everything on partial failure.
- **Chunks (A2):** pull-based. Workers request chunks sized to their speed (late binding). Order by longest-processing-time-first. **Straggler mitigation:** when idle workers exist and a chunk's expected remaining time exceeds 2x the median, launch one speculative duplicate; the commit protocol (fencing token, first valid result wins) makes duplicates safe.

### 10.10 Failure handling

- Failure detector: **phi-accrual** on heartbeat inter-arrival times (suspect at phi 8, dead at phi 12) instead of a fixed reap threshold. Leases renew every 5 s with TTL 15 s.
- Retry with exponential backoff (1, 2, 4... up to 30 s), at most 3 attempts for Restartable; poison a task that fails identically twice on different nodes.
- OOM on a worker: requeue with doubled memory request and an `avoid_node` hint if repeated.

### 10.11 Calibration loop

After every completion, update: node speed factor, resource profile, link throughput estimate, node reliability. Persist and expose in the UI. The simulator (`mesh-sim`) replays recorded traces to compare weight sets offline.

### 10.12 Determinism and complexity

`place()` is a pure function of (state snapshot, task, seed). It is O(N log N) in the number of nodes. Property tests (section 17) assert: never over-commit any dimension, a task is never granted to two nodes at once, aging prevents starvation, DRF shares converge.

---

## 11. Execution backends per task class

### 11.1 Common worker executor (`mesh-exec`)

Steps for every remote task: verify the capability token and fencing token; confirm and hold the reservation; pull missing blobs by hash; materialize the input tree in a per-task directory; create the sandbox (section 14.3); start the process in a job with enforced limits; stream stdout/stderr/progress; on exit capture outputs, upload to the local CAS, report `TaskResult` with the fencing token; clean up. Enforce wall-clock timeout and kill the whole job on timeout or cancel.

### 11.2 A1: generic restartable tasks

Uses environment virtualization (section 12). If the process has no learned access manifest, run it locally under tracing for the probe window (or the first full run), build the manifest, then offload subsequent runs. If a manifest is declared (`--inputs`, globs) use it directly. Outputs: declared paths, or `CaptureWrites(cwd)` which captures every file created or changed under the working directory (and any extra declared directories).

### 11.3 A2: chunkable adapters (`mesh-adapters`)

Each adapter implements `plan(TaskSpec) -> ChunkPlan`, `run_chunk(chunk)`, `merge(results) -> outputs`, and `progress(chunk)`.

| Adapter | Split rule | Merge | Notes |
|---|---|---|---|
| **FFmpeg** | scene or keyframe-aligned segments (target 30 to 120 s each, minimum 10 s); audio handled once | concat demuxer, verify frame counts and timestamps | larger chunks first; resume from completed chunks (S17); document when output is not bit-identical to single-pass |
| **Blender** | frame ranges, or tiles for single heavy frames | stitch frames/tiles | Blender version must match across nodes (capability manifest) |
| **Builds** | one compiler invocation per process (S1): cl.exe, rustc (per crate), clang; linker stays local | outputs returned into the build tree; action cache hits skip work | needs access manifests; start with MSVC and rustc |
| **Python map/sweep** | split the input list or parameter grid by file/shard | gather results | requires the declared Python environment on the worker (hash of requirements) |
| **Test shards** | partition by file or test id (pytest, cargo test) | merge reports | duration history balances shards |
| **Generic shard** | split input files evenly by size | user-supplied merge command | escape hatch |

Chunk size rule: chunk wall time at least 30x the per-chunk overhead (stage + dispatch), never below 10 s.

### 11.3b Tool closure and provisioning

Workers advertise installed tools. If a required tool is missing and is **portable** (self-contained exe such as ffmpeg), ship it from the CAS as a `tool_closure` (cached after first use). Non-portable installs (large IDEs, SDKs) are never shipped by default: the node is simply ineligible unless the tool is installed. **OPEN:** whether to support shipping the MSVC toolchain closure as Incredibuild does; default no in v2.

### 11.4 Class B: LLM tier (`mesh-llm`)

**LLM Gateway (DECISION).** Mesh runs an endpoint proxy that speaks the Ollama API and OpenAI-compatible chat/completions with streaming (SSE) and cancellation. Applications that talk to a local LLM endpoint are redirected to the gateway (via the opt-in endpoint environment variable, or by the user pointing the app at the gateway port). Because each request is independent, "pause and continue" for LLM work happens at request granularity: if the chosen node changes, the next request carries the full prompt to the new node (prefix caching on a node is a bonus, not a requirement).

**Per-request routing:**
1. Resolve the model (name, quantization, file hash). Check which nodes hold it in CAS or already have it loaded.
2. If it fits on the local GPU with the memory model in section 9 and local is not under pressure: serve locally.
3. Else pick the single node where it fits with the best score (10.4, class B weights).
4. Else plan a **layer split**: choose the smallest set of nodes whose combined free VRAM (plus acceptable CPU-RAM spill) holds the model.

**Split planner:** let L be the layer count and for node i let `m_i` be usable memory after the KV share and 512 MiB safety, `s_i` a speed weight. Assign `n_i` layers with `sum n_i = L`, `n_i * layer_bytes <= m_i`, minimizing the slowest stage time plus link latency; use a greedy proportional assignment followed by integer repair. Fewer nodes always wins ties because pipeline hops add latency and RPC is a capacity tool, not a speed tool (S9). Prefer wired or 5 GHz links; refuse a split across links slower than a configurable minimum.

**Transport:** run llama.cpp `rpc-server` bound to loopback on each worker and expose it **only** through a Mesh mTLS tunnel (`mesh/rpc/1`), with a per-session ephemeral port and token. Never expose the raw RPC port (its own documentation says it is insecure). Enable its tensor cache so repeated loads avoid re-transfer. Use the CAS to move GGUF files peer-to-peer with FastCDC chunks.

**Warm policy:** keep a model loaded for 10 minutes after the last request (configurable); evict least-recently-used when VRAM is needed. Measure tokens/s and feed it into `speed(node, B)`.

**VERIFY:** prima.cpp's Windows support and licensing before adopting it as an alternative backend; llama.cpp RPC is the default.

### 11.5 Class C: stream tier (`mesh-stream`)

- Requires on the worker: Sunshine or Apollo installed and healthy, a hardware encoder (NVENC/AMF/QSV), an **unlocked interactive session**, the application installed, and explicit worker-owner consent for stream sessions.
- Orchestration: pick the worker (10.4 class C weights), ensure the host service is running, pair automatically (**VERIFY** Apollo/Sunshine automation API and permission model), launch the app on the worker with a virtual display matched to the initiator, start Moonlight on the initiator, monitor encode latency/bitrate, tear down on exit.
- Limits to state in the UI: the app must be installed on the worker; titles with kernel anti-cheat are skipped by default because they may refuse to run or flag the machine (overridable); one virtual-display session per host instance unless multi-instance is configured; no mid-session migration.
- If the stream session degrades (RTT or bitrate thresholds), warn the user; never silently switch machines.

### 11.6 Class D and Relief

See 6.8 and 8.6. Class D tasks are never intercepted, frozen or moved.

---

## 12. Environment virtualization on the worker

### 12.1 Goal and levels

A remote process should behave as it would locally. Build it in two levels:
- **PV-Lite (Phases 2 to 4, no injection):** manifest-based staging plus path mapping plus ProjFS fallback.
- **PV-Full (Phase 8, opt-in, experimental):** user-mode API hooks (file and registry redirection) for stubborn tools, only for explicitly allowlisted executables.

### 12.2 PV-Lite pipeline

1. **Access manifest learning (no injection).** Run the program locally once under ETW tracing (FileIo for file reads/writes, ImageLoad for DLLs, plus registry events if enabled) limited to the process tree. Normalize device paths to drive paths. Output: list of files read, files written, DLL closure, working directory, environment variables read.
2. **Input tree.** Build the Merkle tree (files are leaves hashed with BLAKE3; directories hash their children, as in S6) of: the executable and its non-system DLL closure, the manifest's read files, the working directory contents requested. Exclude system DLLs under `C:\Windows` (assumes OS build compatibility, enforced by the filter in 10.3; never redistribute Windows system files).
3. **Path mapping.** Absolute paths embedded in arguments or config break on another machine. Map the initiator's project root and drive to a stable root on the worker (for example `D:\mesh\tasks\<id>\C\...`). Options to test, in order: per-task drive-letter substitution via a per-task logon session (**VERIFY** per-session DOS device behavior), argument and environment rewriting, then fall back to "ineligible if absolute-path-sensitive". Keep a `path_map` in the TaskSpec and a deny list of tools known to be sensitive.
4. **Lazy fallback.** For files not in the manifest (a miss), project the initiator's directory on the worker with **ProjFS** and hydrate on demand (S11). Because ProjFS assumes a fast store and has no progress reporting, only use it on wired or 5 GHz links and set a miss budget; if exceeded, abort and rerun with a refreshed manifest. Cloud Files API is the alternative to evaluate (**OPEN**).
5. **Registry.** For tools that read registry values, generate a per-task private hive and load it for the process only (**VERIFY** `RegLoadAppKey` behavior for the sandboxed token). Default: tools needing registry state are ineligible in v2.
6. **Outputs.** After exit, enumerate changed or created files under the declared output roots (and under `cwd` for `CaptureWrites`), hash into the CAS, and return the output Merkle root plus stdout/stderr digests. The initiator materializes into a temporary directory, verifies BLAKE3 (and SHA-256 at the REST boundary), then atomically moves into place. Conflict policy if the initiator's files changed during the run: `--no-clobber` default, with a prompt in the UI.
7. **Terminals.** Interactive console tools need ConPTY forwarding; v2 supports non-interactive and line-oriented tools only.

### 12.3 PV-Full (Phase 8, experimental)

A user-mode hook library (for example via a Rust detours crate; **VERIFY** the maintained option) loaded only into executables on an explicit allowlist, redirecting `CreateFile`/registry calls to the virtual root. It must never load into protected, anti-cheat or system processes and must be off by default. Expect antivirus sensitivity; sign all binaries.

---

## 13. Protocols, schemas, endpoints

### 13.1 Ports and transports

| Plane | Transport | Port / ALPN | Auth |
|---|---|---|---|
| Control | gRPC over mTLS | 50051 (existing) | node cert |
| Legacy REST | HTTPS (mTLS) | 8080 | node cert; plain HTTP only with `--insecure-legacy` (off) |
| Discovery | UDP beacon | 50000 | HMAC-signed with the room key; unsigned beacons ignored |
| Data | QUIC + mTLS | `mesh/cas/1`, `mesh/stream/1`, `mesh/rpc/1` | node cert |
| Agent local | HTTP loopback + named pipe | 127.0.0.1:9797, `\\.\pipe\mesh-agent` | local ACL |

### 13.2 gRPC services (coordinator)

`Membership` (Join, Heartbeat, Leave, NodeAd stream), `Scheduler` (Submit, Place, Confirm, Release), `Tasks` (Get, List, Cancel, Result, Events stream), `Ledger` (Reconcile), `Policy` (Get/Set room and node policy), `Admin` (Disable node, rotate keys), `Profile` (shared priors).

### 13.3 Agent REST additions (loopback)

`POST /v1/decide` (dry-run decision with explanation), `GET /v1/tasks`, `GET /v1/decisions?limit=`, `PUT /v1/policy`, `GET /v1/profile/{key}`, `POST /v1/pause`, `POST /v1/resume`, `POST /v1/panic`, `GET /v1/coverage`. Existing `POST /v1/run` and the NDJSON stream stay unchanged.

### 13.4 Link measurement

Pairwise RTT every 10 s (tiny probes), bandwidth by passive observation of transfers (EWMA alpha 0.2) plus an active probe at most once per 5 min when idle. Default pessimistic bandwidth before measurement: 20 MB/s on Wi-Fi, 100 MB/s on Ethernet. Record link type and Wi-Fi band so the planner can refuse risky links.

### 13.5 `settings.json` additions (all new keys optional with safe defaults)

```
{
  "auto_offload": { "enabled": true, "mode": "zero_config", "watch": true, "ifeo_auto": true,
                    "launch_window_ms": 3000, "advanced_overrides": [] },
  "reserves": { "cpu_busy_threshold_percent": 85, "reserve_memory_bytes": 10737418240,
                "reserve_vram_bytes": 8589934592, "adaptive": true },
  "decision": { "gain_min_seconds": 3, "gain_min_fraction": 0.2, "short_task_cutoff_s": 5,
                "freeze_budget_ms": 100, "freeze_cap_ms": 250, "deadman_ms": 2000 },
  "contribution": { "mode": "idle_only|always|scheduled|off", "max_cpu_percent": 70,
                    "max_ram_bytes": 0, "max_vram_bytes": 0, "allow_on_battery": false,
                    "allow_stream_sessions": false },
  "weights": { "A": {...}, "B": {...}, "C": {...} },
  "llm": { "gateway_enabled": false, "gateway_port": 0, "warm_minutes": 10, "min_split_link_mbps": 300 },
  "exclusions": { "extra": [] },
  "cas": { "quota_bytes": 21474836480, "pin_models": true },
  "safety": { "crash_loop_disable": true, "fail_open": true }
}
```

---

## 14. Security model

### 14.1 Threat model (DECISION)

Rooms are for people who trust each other (a lab, a household), but any machine can be compromised, any task can be buggy, and any network can be hostile. Defend against: a rogue device on the LAN, a malicious or buggy task on a worker, a malicious worker returning bad output, data leaking to a worker, and Mesh itself causing harm (fail-open, kill switch).

### 14.2 Identity and pairing

- Room creation generates a **room CA**. Each node gets a short-lived certificate (ECDSA or Ed25519, via `rcgen` + `rustls`) bound to `node_id` and `room_id`, renewed automatically.
- Replace "6-digit code sent to a REST verify endpoint" with a **PAKE-based pairing** (for example SPAKE2): the short code cannot be brute-forced offline from a captured handshake. Code is single-use, expires in 2 minutes, rate-limited (5 attempts), and bound to the host's displayed fingerprint (also offered as a QR code).
- Beacons carry only room name and endpoint, signed with a room key; nodes ignore unsigned beacons from unknown rooms.

### 14.3 Worker sandbox (user-mode, S12)

For each remote task:
- Run as a dedicated low-privilege local account (`MeshWorker`, created at join, removed at leave) via a **restricted token** derived from it, optionally at low integrity.
- Place the process tree in a **job object** with enforced committed-memory limit, CPU rate cap, active-process limit (generous for build tools), UI restrictions, `KILL_ON_JOB_CLOSE`.
- Use an **alternate desktop** and deny clipboard, global hooks and global atoms.
- **Filesystem jail:** per-task directory ACL'd to the task SID only; no access to the worker owner's profile, browser data, `Documents`, `.ssh`, or other tasks.
- **Network:** default-deny outbound via Windows Firewall rules keyed to the task's executable or SID; allowlist per task only when the policy permits.
- Class C stream sessions run in the owner's interactive session by necessity and therefore require explicit consent and are not sandboxed by this mechanism. State this plainly in the UI.
- Be honest in documentation: running arbitrary code from peers cannot be made perfectly safe; the sandbox limits damage, the room trust model and consent screens do the rest.

### 14.4 Authorization

Roles: Admin, Member, Guest. Per-task **capability tokens** signed by the coordinator (task id, node id, resource limits, expiry, fencing token). Workers enforce a runtime allowlist and refuse tasks outside their contribution policy. SINGLE and MULTIPLE modes keep their current meaning but are enforced by tokens, not by comparing node ids.

### 14.5 Data protection

- Sensitivity policy per task: `local_only`, `room_trusted`, `any_member`. Default `room_trusted`.
- **Automatic exclusion** of sensitive paths from input manifests (SSH keys, browser profiles, credential stores, `.env` files unless explicitly declared) with a visible warning.
- Output verification: BLAKE3 for blobs; optionally redundant execution (run a sample of tasks on two nodes and compare) when the room marks workers untrusted.
- llama.cpp RPC only through mTLS tunnels (11.4).

### 14.6 Supply chain and operations

Sign all binaries; pin and audit dependencies; append-only hash-chained audit log of joins, task submissions, policy changes and kill-switch use; per-node disable by the admin; rotate room keys on demand.

---

## 15. Reliability

### 15.1 Failure modes (each needs a test)

| Failure | Detection | Response |
|---|---|---|
| Agent crashes or hangs | launcher pipe timeout (150 ms); service watchdog | launcher runs program locally (fail-open); service restarts; 3 crashes in 10 min disables interception |
| Agent dies while a process is frozen | dead-man timer (2 s) | auto-thaw |
| Worker disappears mid-task | phi-accrual, lease expiry | requeue `attempt+1`; fencing token blocks a zombie's late result |
| Worker returns after partition with a stale result | token mismatch | discard result, kill orphan job |
| Coordinator node dies | Raft election, or standby promotion | tasks and ledger recovered from replicated state and worker reconciliation |
| Network partition | heartbeat loss on both sides | each side keeps running tasks; reconcile when healed; no double commit |
| Output corrupted in transit | BLAKE3 mismatch | refetch from another holder or rerun |
| Worker out of memory | job limit notification, exit code | requeue with doubled memory and avoid-node hint |
| Owner returns on the worker | input idle time resets | SUSPEND, then PREEMPT per 10.8 |
| IFEO launcher missing or broken | startup reconciliation, launcher self-test | remove keys, alert the user |
| Disk full on worker or CAS | disk telemetry | evict LRU unpinned blobs; node ineligible below a threshold |
| Clock skew | token timestamps | use monotonic durations; reject certificates with skew beyond 5 min and warn |
| Duplicate delivery or retries | idempotency keys | exactly-once effect via commit protocol |

### 15.2 Coordinator placement and high availability

- The coordinator role is **not** tied to the room host. Elect it among stable, wired, AC-powered nodes; the host laptop is the worst choice when it is the one under pressure.
- With **3 or more voting nodes**, replicate the node registry, task table, ledger and policies with `openraft` (pin the 0.9 line; API is unstable before 1.0, S14) using SQLite as the state machine.
- With **2 nodes**, Raft gives no fault tolerance. Use primary plus warm standby with a manually or automatically promoted lease, and rebuild state from workers' reports on restart. State this limitation in the UI.
- **Reconciliation on restart:** the new coordinator asks every worker for its running tasks and leases and rebuilds the ledger before accepting new placements.

---

## 16. Observability and UX

- **Decision log:** every decision with inputs, candidate scores and reason codes. The UI shows "Why was this offloaded?" with a human-readable explanation ("not enough free RAM: needs 6 GB, 1.2 GB available after the 10 GB reserve; Dharshan finishes about 40 s sooner").
- **Metrics (`tracing` + optional OpenTelemetry export):** decision latency, freeze durations, offload ratio, coverage by strategy, queue wait, staging bytes, cache hit rate, link throughput, preemptions, retries.
- **Desktop UI additions:** consent screen on join; "Automatic offload" master toggle; contribution settings per node; exclusions manager; allowlist/shim manager; task timeline with class badge and chosen strategy; coverage meter; Pause Mesh and Panic buttons; stream-session consent; per-node link quality (type, band, RTT, bandwidth).
- **Explainability for refusal:** every `Deny` or `Relief` says what resource or rule blocked a better option and what the user can change.

---

## 17. Testing and simulation

### 17.1 Layers

1. **Unit tests** for every pure function in `mesh-algorithms`, the classifier rules, the cost model and the split planner.
2. **Property tests (`proptest`):** no resource over-commit in any dimension; no task granted to two nodes; at most one committed result per task; aging bounds waiting time; DRF shares converge; placement is deterministic for a given seed.
3. **Simulator (`mesh-sim`):** discrete-event replay of synthetic and recorded workloads (mixed A1/A2/B/C, owners returning, node churn, slow links). Compare the new scheduler with the old lowest-`estimated_ms` baseline; report mean and P95 completion time, utilization, preemptions.
4. **Chaos tests:** kill a worker mid-task, partition the network, delay heartbeats, duplicate messages, corrupt a blob, skew a clock, crash the agent while a process is frozen.
5. **Windows integration tests** on `windows-latest` CI with a two-process local cluster, plus a **lab matrix** on real laptops (include the RTX 4050 machine): Wi-Fi 5 GHz and wired.
6. **Security tests:** unauthenticated connection rejected; forged beacon ignored; sandboxed task cannot read the owner's profile or reach the network; pairing brute-force is rate-limited.
7. **Performance benchmarks (`criterion`):** pass-through overhead of the IFEO launcher (p95 under 15 ms), decision latency (under 100 ms cached), CAS throughput.

### 17.2 End-to-end scenarios (the coverage suite)

Run these on the lab cluster; each must end in the expected strategy:
1. A Python script needing more RAM than the host reserve allows: A1, remote, identical output hash.
2. A 4-minute video transcode: A2, chunked across two nodes, speedup of at least 1.6x, output verified.
3. A Blender frame range: A2.
4. A C++ or Rust build: A2 process-level distribution with cache hits on the second run.
5. A 4B LLM that does not fit local VRAM: B, served by the worker through the gateway.
6. A model that fits on neither GPU alone: B, split across two nodes (if the lab has the memory), tokens identical to a single-device reference at temperature 0 within tolerance.
7. A GPU game or app: C, streamed from the worker (non-anti-cheat title).
8. A title with kernel anti-cheat: D by default, untouched, only relief applied (override available).
9. A memory hog started outside Mesh: observe, freeze, decide, restart remotely (restartable) or relief (not restartable); user session stays responsive.
10. Worker killed mid-task: task completes exactly once on another node.

---

## 18. Phased roadmap with acceptance criteria

Do not skip ahead. Each acceptance list must pass in CI or the lab before the next phase starts.

**Phase 0: Foundations and safety**
- Workspace builds on Windows CI; new crates scaffolded; regression tests for the three already-fixed bugs.
- mTLS on control and data planes; signed beacons; unauthenticated connections rejected (tested).
- New telemetry sampler agrees with Task Manager within 5% (CPU, RAM, VRAM).
- Fail-open harness, kill switch, crash-loop detector, startup IFEO reconciliation.
- PAKE pairing replaces the plain 6-digit verify.

**Phase 1: Always-on observe, classify, relieve**
- ETW watcher sees at least 99% of process starts in a 1000-launch test; latency recorded.
- Classifier passes a corpus of at least 50 known executables.
- Governor: memory-limit notification within 1 s; freeze p95 at most 50 ms for a process with up to 64 threads; dead-man thaw proven.
- Relief ladder measurably improves foreground responsiveness under a synthetic memory hog.
- Decision log and Coverage view in the UI. **No offloading yet.**

**Phase 2: Remote execution v1 (class A1)**
- CAS + Merkle input trees + QUIC transfer; worker sandbox; commit protocol; manifest learning via ETW.
- `mesh run` and the UI offload a memory-hungry script; outputs identical; killing the worker mid-run yields exactly one committed result.
- Reactive OOM retry with doubled memory.
- IFEO launcher for an allowlisted exe with measured pass-through overhead under 15 ms p95 and verified fail-open.

**Zero-config acceptance (add to Phases 2 and 6).** On two freshly installed PCs: create a room, press Accept once, change no settings. Then: (a) run the memory-hungry script by normal double-click or terminal use, with no `mesh` prefix; it ends up on the worker within the launch window and the low-end host stays responsive; (b) a second launch of the same tool is gated before it starts by the auto-managed accelerator; (c) a game installed on both PCs launched on the low-end host is redirected to a stream with one toast; (d) Undo works; (e) leaving the room removes every Mesh-managed registry entry and environment variable.

**Phase 3: Scheduler v2**
- Filter/score/reserve with ledger, late binding, aging, backfill, DRF, preemption, owner-first policy, calibration.
- Simulator shows lower mean completion time than the baseline on the mixed workload; all property tests pass.

**Phase 4: Chunkable adapters (class A2)**
- FFmpeg, Blender, build (MSVC/rustc), Python-map, test-shard adapters with resume, straggler mitigation, action-cache hits.
- Video scenario meets the speedup target.

**Phase 5: LLM tier (class B)**
- Gateway (Ollama and OpenAI-compatible, streaming, cancel); model placement; warm policy; single-node offload.
- Layer-split planner and mTLS RPC tunnel; correctness check against a single-device reference.

**Phase 6: Stream tier (class C)**
- Worker readiness checks, consent flow, automated launch and teardown, metrics, anti-cheat compatibility list (overridable).

**Phase 7: Coordinator HA**
- Election, Raft (3+ voters) or standby (2 nodes), reconciliation; chaos tests pass.

**Phase 8: Experimental (opt-in, off by default)**
- PV-Full hooks for allowlisted executables; ProjFS lazy hydration tuning; evaluate Cloud Files API; research spike on user-mode checkpointing for simple single-process CPU programs. **No promises**; document findings only.

**Phase 9: Kernel pre-launch gate (REQUIRED for v2 completion)**
- Build `drivers/mesh-gate` and the service-side verdict logic from section 6.11. Development may start in parallel with Phases 3 to 8 once Phase 2 passes; v2 is not complete until Phase 9 passes.
- Acceptance: over 10,000 process launches with the service running there are zero hangs; added launch latency p95 is at most 5 ms on a cache hit and at most 120 ms on a miss; killing the service mid-launch fails open; Driver Verifier is clean; HLK results are collected for release signing; a 24-hour soak test has no crash; install and uninstall leave no residue.
- The zero-config acceptance tests (a) to (e) pass with the driver as the gate, and test (a) shows **zero lost progress** because the process is held before it runs.
- With the driver absent or disabled, the ETW and accelerator fallback still passes its own tests.

---

## 19. What we explicitly do NOT promise (put this in the user docs)

- Moving a running Windows process with its memory and handles to another PC (no supported mechanism; Linux CRIU, NVIDIA GPU checkpoint and Hyper-V GPU-P migration do not solve this on consumer Windows laptops).
- Mid-session migration of games or GPU applications. They can only be streamed from a worker from launch.
- Offloading processes tied to local hardware (webcam, USB, local screen), system or security processes, or software with kernel anti-cheat (it may refuse to run or flag the machine).
- Zero lost progress for a program that was already running when pressure appeared: it is restarted or re-queued, so the work done before the decision is lost.
- Running an app on a worker where it is not installed. Mesh tells the user and offers to ask that owner; it never installs software without the worker owner's approval.
- Sub-second migration of multi-gigabyte state. Transfer time is bounded by link speed (about a minute per 8 GB on gigabit Ethernet, several minutes on typical Wi-Fi).
- Bit-identical results for all tools (floating-point, threading and encoder differences). Adapters document known differences.
- Perfect sandboxing of untrusted code; the trust model and consent matter.

---

## 20. Assumptions and open questions (record answers in `docs/v2/decisions/`)

Assumptions I made (confirm or correct):
1. Every node runs Windows 10 22H2 or Windows 11 x64, and the user can grant administrator rights once to install the Mesh service.
2. Rooms have 2 to 6 nodes, mostly laptops, with NVIDIA GPUs (for example an RTX 4050 on one worker), connected by 5 GHz Wi-Fi, ideally wired for heavy work.
3. Workers' owners are present and may use their machines while offloaded tasks run (owner-first policy applies).
4. LAN only, no internet dependency.
5. Apps that should be redirected (games, GUI apps, non-portable tools) are installed on the worker; Mesh's app inventory (6.10) shows where each app can run.

OPEN items: shipping the MSVC toolchain closure; Cloud Files API versus ProjFS; whether prima.cpp is worth adopting beyond llama.cpp RPC; per-task drive-letter virtualization approach; registry virtualization scope.

---

## 21. Deliverables and output format for you, the coding agent

For each phase deliver: (1) the code and tests; (2) `docs/v2/phase-N.md` (design notes, measurements, known issues); (3) a demo script; (4) updated `CHANGELOG.md`; (5) the "Phase N report". Start now with `docs/v2/CURRENT_STATE.md` and a Phase 0 plan listing exact files to create or change, then wait for a green light only if a VERIFY item blocks you; otherwise proceed.

---

## Appendix A: Default constants

| Name | Value |
|---|---|
| Telemetry sample / publish | 1 s / 2 s (+/-20% jitter) |
| Heartbeat; phi suspect / dead | 2 s; 8 / 12 |
| Lease TTL / renew | 15 s / 5 s |
| Reservation TTL | 10 s |
| Freeze budget / cap / dead-man | 100 ms / 250 ms / 2 s |
| Launcher decision timeout | 150 ms |
| Offload gain threshold | max(3 s, 20% of T_local) |
| Short-task cutoff | 5 s |
| Min residency / max migrations | 30 s / 2 |
| Retry backoff / attempts | 1 to 30 s / 3 |
| Aging | +1 tier per 60 s |
| Owner idle to START / suspended to PREEMPT / grace to KILL | 60 s / 5 min / 30 s |
| gamma (contention) | 0.5 |
| Admission request | P95 x 1.15 |
| CAS chunking (files over 64 MiB) | FastCDC min 256 KiB, avg 1 MiB, max 4 MiB |
| CAS quota | 20 GiB per node, models pinned |
| Chunk target / minimum | 30 to 120 s / 10 s |
| Stream filter | RTT under 20 ms, at least 30 Mbit/s, hardware encoder |
| Pairing code | single-use, 2 min, 5 attempts |

## Appendix B: Type sketches (Rust, `mesh-types`)

```rust
pub struct NodeAd {
    pub node_id: NodeId, pub room_id: RoomId, pub os_build: u32, pub arch: Arch,
    pub cpu: CpuAd,            // logical cores, utility %, perf-% of max freq
    pub mem: MemAd,            // total, available, commit_used, commit_limit
    pub gpus: Vec<GpuAd>,      // luid, name, vram_total, vram_used, engine_util, encoders, cc
    pub disk: DiskAd, pub net: NetAd,   // link type, wifi band, rtt/bw per peer
    pub power: PowerAd,        // on_battery, plan
    pub owner: OwnerAd,        // idle_secs, fullscreen, locked, contribution_mode
    pub capabilities: Vec<Capability>,  // runtime/tool name + version + hash
    pub cas_summary: BloomSummary,
    pub speed: SpeedFactors,   // per class, calibrated
    pub reserves: Reserves, pub seq: u64, pub ts_mono: u64,
}
pub enum TaskClass { A1, A2, B, C, D }
pub enum Restartability { Restartable, Chunkable(Planner), AppCheckpoint, StreamOnly, Pinned }
pub enum DecisionAction { Local, Remote, Chunk, Gateway, Stream, Relief, Deny }
pub struct Decision { pub action: DecisionAction, pub targets: Vec<NodeId>,
    pub reasons: Vec<ReasonCode>, pub predicted: TimeBreakdown, pub scores: Vec<(NodeId, f32)> }
pub struct Lease { pub task_id: TaskId, pub node: NodeId, pub lease_id: LeaseId,
    pub fencing_token: u64, pub expires_ms: u64 }
```

## Appendix C: Research sources (paraphrased in section 4)

- Incredibuild process virtualization: Linux Journal "Build a Virtual SuperComputer with Process Virtualization"; HPCwire (2012); Microsoft C++ blog on Incredibuild and CMake.
- Job Objects: Microsoft Learn pages for `JOBOBJECT_ASSOCIATE_COMPLETION_PORT`, `JOBOBJECT_NOTIFICATION_LIMIT_INFORMATION`, `JOBOBJECT_BASIC_LIMIT_INFORMATION`; Raymond Chen's Old New Thing post on job memory notifications.
- ETW process monitoring: `windows-erg` and `ferrisetw` crate docs; Vance Morrison's TraceEvent blog.
- IFEO: Microsoft engineering blogs by Junfeng Zhang, Greg Miskelly, Mike Stall and Raymond Chen.
- HTCondor policy and matchmaking: HTCondor administrator manual (startd policy), Condor Week slides, Condor preemptive scheduling paper (2003).
- Remote Execution API: Bazel remote-apis (Go docs), CACM article on Bazel remote caching.
- Sparrow: Ousterhout et al., SOSP 2013; Dodoor (arXiv 2510.12889) on admission-confirmation gaps.
- DRF: Ghodsi et al., NSDI 2011.
- llama.cpp RPC README and PR 16441; prima.cpp (arXiv 2504.08791); llama.cpp distributed benchmarks repo.
- Sunshine/Apollo/SudoVDA and Moonlight project pages and Apollo releases.
- ProjFS: Microsoft Learn (Windows Projected File System) and the GVFS architecture article.
- Chromium Windows sandbox design document.
- iroh-blobs and xlb crate docs (BLAKE3 verified streaming over QUIC).
- openraft README and docs.rs.
- WDDM telemetry: Microsoft Q&A on PDH GPU counters; `gpuviewer-core` and `hypomnesis` crate docs.
- Checkpoint limits: NVIDIA `cuda-checkpoint` repository and NVIDIA developer blog on CRIU; Microsoft Learn and techcommunity pages on GPU partitioning in Hyper-V; an NVIDIA forum thread on GPU-P live migration failures; a CRIU issue on WSL2.
- Chunked encoding: Av1an project documentation.
- Process suspension: Chromium Crashpad notes on NtSuspendProcess; Orange Cyberdefense write-up on job-object freezing.
