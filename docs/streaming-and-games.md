# Streaming & Games

Status: **Phase 4 deliverable.** Everything below was checked against this
checkout and this machine (`C:\meshcomputer(final-version-mf)`) on 2026-11-17.
Anything I could not run is explicitly marked **UNVERIFIED**.

Caveat: the working tree was being edited while this was written
(`apps/mesh-daemon/src/worker.rs`, `llm.rs`, `api.rs` all changed inside the
session). Line numbers therefore drift; the *behaviour* statements are what was
verified, and they are cited by symbol name as well as line.

---

## 1. The headline, stated honestly

**Mesh-Compute does not stream games, and this build has no video transport in it.**

What exists in the repo today:

| Thing | File | Reality |
|---|---|---|
| `StreamingManager` | `crates/mesh-runtime-streaming/src/lib.rs` | In-memory `HashMap` of `StreamingSession`. `start_session()` flips straight to `Active` — no encoder, no socket, no frames. |
| `detect_sunshine()` | same file, line 152 | `// Stub: real implementation would probe the host.` → **hard-coded `false`**. |
| `launch_moonlight()` | same file, line 158 | Rejects an empty string, then returns `Ok(())`. Never spawns a process. |
| `NoopInputForwarder` | same file, line 58 | `forward()` discards every event. |
| REST surface | `apps/mesh-daemon/src/api.rs` | Every route in the router — 26 `/api/v1/...` routes at the time of writing — and **none of them mention streaming**. A case-insensitive search for `stream` in `api.rs` returns nothing. |
| `mesh-cli` streaming commands | `apps/mesh-cli/src/commands/mod.rs` | Every subcommand prints "not yet implemented". Do not script against it. |

So the streaming crate is a state-machine sketch plus four unit tests, and it is
not wired into the daemon at all. If you want to play a game over the network
tonight, the working path is **Sunshine + Moonlight**, with Mesh-Compute not in
the loop.

That is not a defect to paper over — it is the correct architecture anyway.

---

## 2. Why a browser worker cannot stream a PC game

The cluster currently has two nodes. One of them — `Poco`, an Android 10 device
reporting `runtimes: ["web"]` — is the only "worker" with a non-empty runtime
list on this network. It is tempting to think you can push frames at it. You
cannot, and the reasons are structural, not tuning problems.

### 2.1 What a browser worker actually is

From `apps/mesh-daemon/src/worker.html`, a browser worker is a page that long-polls
`POST /api/v1/worker/next`, then runs the task payload like this:

```js
const fn = new Function('input', 'log', payload.js);
const value = fn(payload.input, log);
```

and reports back:

```json
{ "exit_code": 0, "runtime": "browser", "duration_ms": 4,
  "stdout": "...", "logs": ["sum 108"], "value": { "sum": 108 } }
```

One task in, one JSON object out, task-scoped. That is the entire contract.

### 2.2 The eight blockers

1. **No capture source.** The page can only read its own DOM/canvas. It has no
   handle on the Windows desktop, on `dwm.exe`, or on any game's swap chain.
   DXGI Desktop Duplication and Windows Graphics Capture are Win32 APIs that a
   sandboxed page cannot call.
2. **No hardware encoder.** 1080p60 needs a real H.264/HEVC encoder (QSV, NVENC,
   AMF). Browsers expose `VideoEncoder` (WebCodecs) only on secure origins *and*
   only in a page that owns the frames. Even where it exists, you are feeding it
   canvas frames that were copied through JS — measurably worse than the driver
   path and far above the CPU headroom of an Android tablet.
3. **No WASM escape hatch.** A software H.264 encoder compiled to WASM at
   1080p60 is not realtime on an 8-thread ARM tablet; it is single-digit fps at
   `-preset ultrafast`-equivalent quality. The `wasm` workload type does not even
   exist in this build — the `wasm` arm of `execute_task` returns
   `"this build has no WASM runtime enabled"`.
4. **No UDP, no low-latency transport.** Workers talk to the daemon over HTTP
   fetch. There is no WebRTC, no RTP, no QUIC datagram path in the daemon
   (`api.rs` is plain axum HTTP). A TCP-only stream buffers into seconds of
   latency the moment the link hiccups — fatal for input.
5. **No input injection.** The daemon's input path is `NoopInputForwarder`
   (discards). A page cannot synthesise OS-level input on the host either.
6. **Task lifecycle kills sessions.** A worker task has `timeout_ms`
   (default `120000`, `apps/mesh-daemon/src/state.rs`). A streaming session is
   open-ended. The worker also polls `next` in a loop, so a worker that is
   busy streaming is not available to claim tasks, and the daemon would mark it
   stale on heartbeat timeout.
7. **Background throttling.** An Android browser tab that is not foregrounded
   gets its timers clamped to ~1 Hz and its rAF paused. Streaming a game into a
   tab the user is not looking at is self-defeating; streaming *to* it requires
   the tab to be visible *and* allowed to run a decode loop — the opposite of how
   background workers are meant to idle.
8. **It is the wrong silicon.** `Poco` is an Android 10 device with 8 threads and
   no discrete GPU reported. It is a fine target for JS/WASM tasklets. It is not
   a decode endpoint that will hold 60 fps at 1080p while also being a worker.

**Conclusion:** "distribute the game across the browser cluster" is not a
scheduling problem you can solve with a better planner. The frames never enter
the system. Use a purpose-built game-streaming pair.

---

## 3. The architecture that works: Sunshine (host) + Moonlight (client)

```
 ┌──────────────────────────── Windows host ─────────────────────────────┐
 │  game.exe                                                             │
 │      │ present                                                        │
 │      ▼                                                                │
 │  DXGI Desktop Duplication  ──►  Sunshine (service)  ──►  QSV encoder  │
 │  (capture)                      (Sunshine.exe)          H.264        │
 │                                        │                              │
 │                                        │  TCP 47984/47989/48010       │
 │                                        │  UDP 47998/47999/48000       │
 └────────────────────────────────────────┼──────────────────────────────┘
                                          │  LAN / VPN
 ┌────────────────────────────────────────▼──────────────────────────────┐
 │  Moonlight client (Android tablet, TV, another PC)                    │
 │  decode → present → capture input → send back                          │
 └───────────────────────────────────────────────────────────────────────┘

 Mesh-Compute's only legitimate role: an adapter that answers
 "is Sunshine running?", "what apps are published?", "start/stop the host
  session", "surface the client's measured latency". Not the pipe.
```

Sunshine and Moonlight are two halves of one protocol (Moonlight's GameStream
protocol, reimplemented). Neither half lives in this repo. Mesh-Compute can, at
most, orchestrate their lifecycle the way it orchestrates `llama-server`.

### 3.1 What an honest Mesh-Compute adapter would look like

Not built. Do not go looking for it. If someone builds it, the honest version is
a status probe, not a stream: submit a `python` task that shells out to
`sunshine.exe --version` / reads the service state, and return that as JSON.

```jsonc
// POST /api/v1/tasks  — the shape that already works today
{
  "name": "sunshine-status",
  "workload_type": "python",     // runs on a node with runtimes:["native"]
  "priority": "NORMAL",
  "payload": {
    "code": "import subprocess;print(subprocess.run(['sc','query','Sunshine'],capture_output=True,text=True).stdout)"
  },
  "timeout_ms": 15000
}
```

Reality check on that snippet: the host node `Administrator` reports
`runtimes: ["native"]`, and `python` dispatch shells out to `python.exe`
(`execute_task` → `run_python`). So *if* Python is on `PATH` on that node, a
status probe can be scheduled — `python 3.14.7` is installed on this machine.
That is the only piece of the picture Mesh-Compute can genuinely help with, and
it is a probe, not a stream. The task above was **not** executed (Sunshine is not
installed, so it would just report a failure), hence **UNVERIFIED**.

What the adapter must never pretend to do: carry frames, carry input, or measure
"streaming metrics" it did not receive from Sunshine/Moonlight. The
`StreamingMetrics` struct (`fps`, `latency_ms`, `bitrate_kbps`,
`dropped_frames`) is currently only ever filled by a unit test.

---

## 4. Host side: install and configure Sunshine

### 4.1 Package identity (verified, not installed here)

```text
winget search sunshine   ->  LizardByte.Sunshine   2026.914.233613
```

Package id **`LizardByte.Sunshine`**, version **2026.914.233613** — read from
`winget search` on this host. **Sunshine is not installed on this machine**
(nothing appears in `winget list`, and no `sunshine.exe` was found). The install
itself is **UNVERIFIED** — I did not install it, because that changes system
state and starts a service.

```powershell
winget install --id LizardByte.Sunshine --exact --accept-package-agreements --accept-source-agreements
```

Notes taken from Sunshine's own documentation (not from running it here):

- **Windows 11 or newer** is required by the current release line. Check with
  `[System.Environment]::OSVersion.Version.Build` (`22000`+).
- The Windows installer registers Sunshine as a **service** and starts it
  elevated, which is what lets it capture the desktop and inject input.
- There is a tray app plus a web UI. It is not a background console app you can
  drive with `--flags` from a script — configuration is HTTP against the web UI.

### 4.2 First run: web UI and credentials

1. Open **`https://localhost:47990`** — self-signed certificate, so the browser
   will warn; proceed. (The web UI is TLS; plain `http://` is the wrong scheme.)
2. Create the **username and password** for the web UI on first visit. Store it
   somewhere real; there is no recovery path short of editing config.
3. Encoder: leave **`Automatic`** unless it picks the wrong adapter. On Intel
   integrated graphics you want **QuickSync (QSV)** — see 4.3.
4. Network: leave UPnP off for LAN-only play; port-forward manually only if you
   intend to stream over the internet (and prefer a VPN; do not expose 47984 /
   47989 to the public internet).

### 4.3 Settings for Intel integrated graphics at 1080p60

Sunshine's defaults target a mid-range discrete GPU. For an Iris Xe–class iGPU
(`Intel Core 5 210H` on this host) the sane starting point is a **hard ceiling of
1080p60, H.264, ~10–15 Mbps**:

| Setting | Value | Why |
|---|---|---|
| Resolution | **1920×1080** | Don't feed the encoder more pixels than the iGPU can shade. |
| FPS | **60** | 30 looks worse than 60 at this bitrate for anything with camera motion. |
| Video codec | **H.264** | QSV H.264 is the most mature path on Windows iGPUs; HEVC saves bitrate but has weaker client support and costs more encode time on older iGPUs. AV1 is not on this class of part. |
| Encoder | **`h264_qsv`** (QuickSync) | Hardware, a few ms per frame, decoupled from the 3D workload. Software `x264` steals cores from the game and is not viable at 1080p60 on 12 threads while the game also runs. |
| Bitrate | **10000–15000 kbps** | 10 Mbps is the floor on weak Wi-Fi; 15 Mbps is the sweet spot; 20 Mbps looks visibly better on fast pans (racing, shooters) **if** the client is on 5 GHz / Wi-Fi 6 with a clean channel. |
| Rate control | CBR (or VBR with 1.0× buffer) | Predictable latency beats peak quality when you are bitrate-starved. |
| `vbv` / buffer | leave default | Tuning this before you have a working stream is premature. |
| Capture | **DXGI Desktop Duplication** (Windows default) | Lowest-overhead capture on Windows; Windows Graphics Capture is the alternative if DXGI fights a specific game's exclusive fullscreen or HDR. |
| HDR | off | SDR H.264 at 1080p is the only thing that reliably survives this bitrate budget. |
| Audio | Stereo, 48 kHz, ~128–256 kbps | Surround only if the client actually has the speakers. |
| Published apps | Desktop + the specific game `.exe` | Desktop streaming captures the whole screen (notifications included) and cannot switch resolution per game. |

**Ports** (from Sunshine's documentation — confirm live in the web UI's
Configuration → Network tab, which prints the actually-bound ports):

```
TCP 47984, 47989, 48010
UDP 47998, 47999, 48000
```

Windows Firewall: the installer adds the rules. If streaming fails at "starting
stream" while the host is pingable, that is almost always a blocked UDP range,
not an encoder problem.

### 4.4 Why not `scrcpy` for the game instead

`scrcpy` mirrors **an Android device's** screen over ADB. It has no idea what
Windows is doing. It is the right tool for the section after next (Android app
and worker-page testing), and the wrong tool for PC game streaming. Don't
conflate them.

---

## 5. Client side: Moonlight

### 5.1 Install

| Platform | How | Identity |
|---|---|---|
| **Android** | Play Store | package **`com.limelight`**, "Moonlight Game Streaming", v12.2 (Sep 7 2026) — **verified via the Play Store listing** |
| Windows / macOS / Linux | `winget install --id MoonlightGameStreamingProject.Moonlight` | id **not verified on this host** — **UNVERIFIED** |
| iOS / tvOS | App Store, "Moonlight Game Streaming" | **UNVERIFIED** |

On the tablet in this cluster (`Poco`, Android 10) `com.limelight` is **not
installed** — I did not install anything on the user's device.

### 5.2 Pairing (the part everyone gets stuck on)

The PIN flows *from* the client *to* the host's web UI. Order matters:

1. On the **host**, confirm Sunshine is running and the web UI answers:
   `https://localhost:47990`.
2. On the **client**, open Moonlight. It should auto-discover the host on the
   same subnet (mDNS). If it does not: **Add PC manually → `<host-LAN-IP>`**.
   Find that IP on the host with:

   ```powershell
   Get-NetIPAddress -AddressFamily IPv4 |
     Where-Object { $_.PrefixOrigin -ne 'WellKnown' -and $_.IPAddress -notlike '127.*' } |
     Select-Object IPAddress,InterfaceAlias
   ```

   Pick the `192.168.x.x` / `10.x.x.x` on the LAN adapter.
3. Tap the host in Moonlight → it shows a **4-digit PIN**.
4. On the **host**, open `https://localhost:47990` → **PIN** tab → type the 4
   digits → **Send**.
5. Moonlight flips the host from "offline" to showing the published apps.

If step 4 rejects the PIN it expired (they are short-lived). Re-tap the host in
Moonlight and immediately re-enter the new one.

### 5.3 Client settings that match the 1080p60 / 15 Mbps host config

In Moonlight → Settings:

| Setting | Value |
|---|---|
| Resolution | **1920×1080** (do not let the client ask for 1440p; the host will refuse or downscale badly) |
| FPS | **60** |
| Video bitrate | **10–15 Mbps** (match the host table; 20 Mbps only on wired / 5 GHz) |
| Video codec | **H.264** (force it if "Auto" negotiates HEVC and the tablet stutters — some Android 10 decoders are worse at HEVC than H.264) |
| Frame pacing | **Balanced** (or "Low latency" if the game tolerates tearing) |
| HDR | off |
| Stats overlay | **on** while tuning — it is the only way to see latency vs dropped frames |
| "Optimize game settings" | game-dependent; it forces in-game resolution/fps and some titles ignore it |
| Host audio | on (and mute the host speakers, or you get echo) |

Expect **15–40 ms** added latency on a clean 5 GHz LAN from encode + network +
decode. That is **an estimate from typical QSV/Moonlight numbers**, not a
measurement on this hardware — measure it with the overlay.

---

## 6. The Android / ADB route (`scrcpy`) — a different job

`scrcpy` is for looking at an Android device's screen and injecting input over
USB / Wi-Fi ADB. Useful for the emulator and for testing the *worker page*
itself. **It does not stream PC games.**

Identity (verified via `winget search`):

```text
winget search scrcpy   ->  Genymobile.scrcpy   5.0.1
```

**Not installed on this host** — `adb` and `scrcpy` are both missing per
`scripts/check-frameworks.ps1`. Install is **UNVERIFIED**:

```powershell
winget install --id Genymobile.scrcpy --exact --accept-package-agreements --accept-source-agreements
# scrcpy needs platform-tools for adb; if adb is absent:
winget install --id Google.PlatformTools --exact
```

### 6.1 Physical device

```powershell
adb devices
# expected: a serial, then "device"
# "unauthorized" -> accept the USB debugging prompt on the tablet
# "offline"      -> adb kill-server; adb start-server; replug

scrcpy --max-size 1920 --bit-rate 8M
```

- `--max-size 1920` caps the long edge at 1920 px. scrcpy's default cap is far
  lower (it optimises for speed), so you must raise it explicitly to get a
  readable 1080p-class mirror.
- `--bit-rate 8M` is the practical ceiling for USB 2 or busy Wi-Fi ADB; above
  that you mostly buy tearing.
- Add `--window-title "Poco"` and `--stay-awake` while testing the worker page.

### 6.2 Emulator route (no physical device)

```powershell
# after starting an AVD (Android Studio, or: emulator -avd <name>)
adb connect 127.0.0.1:5555     # emulators expose adb on 5554/5555
adb devices
scrcpy --max-size 1920 --bit-rate 8M
```

Emulator caveats that matter for a *worker* test: `new Function` works fine, but
emulated ARM/x86 translation and the shared host GPU make any timing you measure
meaningless. Use the emulator to verify the **contract** (task in → JSON out),
never to benchmark.

### 6.3 What to actually verify with scrcpy

Open `http://<daemon-host>:8080/worker` in the tablet's browser and confirm it
polls and claims a `web` task. That is the one streaming-adjacent thing a browser
worker genuinely does: it *reports*. See the checklist in §8.

---

## 7. Games that actually run on an Intel iGPU

Host iGPU here is **Iris Xe-class integrated graphics on an Intel Core 5 210H**
(48-EU class part, shared system memory — `GET /api/v1/nodes` reports `vram: 0`
and no discrete GPU).

> **Every fps number below is an ESTIMATE.** They are typical 1080p results for
> this iGPU class taken from public benchmark aggregates, not measurements on
> this machine. Integrated graphics performance swings 20–40 % with memory
> configuration (single vs dual channel), thermal limits and driver version.
> Treat them as "is this worth installing", not as a score.

| Game | Settings | Estimated fps | Good over Moonlight @15 Mbps? |
|---|---|---|---|
| **Vampire Survivors** | native, uncapped | 60+ (capped) | Yes — ideal |
| **Hades / Hades II** | 1080p, default | 55–80 | Yes |
| **Stardew Valley** | 1080p, default | 60 (capped) | Yes |
| **Dead Cells** | 1080p, default | 60 (capped) | Yes |
| **Slay the Spire / Balatro** | 1080p | 60 | Yes — zero encoder stress |
| **Minecraft (Java + Sodium)** | 1080p, 8 chunks, no shaders | 60–120 | Yes |
| **Factorio** | 1080p, default | 55–70 | Yes (drops late-game with big bases) |
| **Rocket League** | 1080p, Performance preset | 55–90 | Yes, with H.264 artifacts on fast camera swings |
| **Dota 2** | 1080p, Low/Medium | 45–70 | Marginal — fine mostly, dips in teamfights |
| **CS2** | 1080p, Low | 55–95 | Marginal — competitive shooters want <20 ms glass-to-glass; LAN Moonlight is close but not free |
| **Valorant** | 1080p, Low | 65–110 | Marginal — same caveat as CS2 |
| **GTA V (legacy)** | 1080p, Normal | 30–45 | No — 30 fps plus stream latency is nauseating |
| **Elden Ring** | 720p, Low | 25–35 | No |
| **Cyberpunk 2077** | 720p, Low, FSR performance | 15–25 | No |
| **Baldur's Gate 3** | 1080p, Low | 20–30 | No |
| **Any 2024+ AAA at 1080p** | — | 10–30 | No |

Rule of thumb: if the game cannot hold **45 fps at 1080p** on the iGPU,
streaming it makes it worse, not better — you inherit the frame time *and* the
network.

The genuinely good pairing with this cluster: **the tablet is the Moonlight
client, the Windows box is the Sunshine host, and the games are the light ones.**
The browser workers keep doing JS tasklets; they are not part of the game path.

---

## 8. Verification checklist

Run top to bottom. Each line is something you can observe; nothing here requires
trusting this document.

### 8.1 Prove the code does not stream (5 minutes, no installs)

```powershell
$r = 'C:\meshcomputer(final-version-mf)'

# 1. No streaming routes exist.
Select-String -LiteralPath "$r\apps\mesh-daemon\src\api.rs" -Pattern 'stream' -CaseSensitive:$false
#    expected: no output

# 2. Sunshine detection is a hard-coded false.
Select-String -LiteralPath "$r\crates\mesh-runtime-streaming\src\lib.rs" -Pattern 'fn detect_sunshine' -Context 0,3
#    expected: "// Stub: real implementation would probe the host." then "false"

# 3. The CLI is not an interface to anything.
mesh-cli --help   # every subcommand -> "not yet implemented"
```

### 8.2 Prove the daemon is alive and knows its nodes

```powershell
curl.exe -s http://127.0.0.1:8080/health
# expected: {"status":"ok"}

curl.exe -s http://127.0.0.1:8080/api/v1/cluster
# expected: {"cluster_id":"cluster-...","network_mode":"MULTIPLE","room":"vel","node_count":2,...}

curl.exe -s http://127.0.0.1:8080/api/v1/nodes
# expected: "Administrator" (native, Intel Core 5 210H) and "Poco" (web, Android 10)
```

`8080` is fixed in code, not derived from the environment:
`apps/desktop/src-tauri/src/lib.rs:23` sets `const REST_PORT: u16 = 8080;` and
passes it to the in-process node plane, which is why `config/default.toml`
`[harness] port = 8080` agrees. The desktop app hosts the API inside
`mesh-desktop.exe` — there is no separate `mesh-daemon.exe` process to look up:

```powershell
Get-NetTCPConnection -State Listen -LocalPort 8080 |
  Select-Object LocalAddress,LocalPort,OwningProcess
# expected: 127.0.0.1 / 8080 listening, owned by mesh-desktop.exe
```

If nothing is listening, the desktop app is closed and every `curl` in this
section will fail with "connection refused".

### 8.3 Prove a browser worker reports (the only "streaming" it does)

```powershell
$body = @'
{"name":"checklist-browser","workload_type":"web","priority":"NORMAL",
 "payload":{"js":"return {ok:true, ua: input.ua}","input":{"ua":"cl"}},
 "timeout_ms":20000}
'@
curl.exe -s -X POST http://127.0.0.1:8080/api/v1/tasks -H "Content-Type: application/json" -d $body
# expected: {"task_id":"...","state":"PENDING","plan_reason":"waiting for a browser worker on this network"}

curl.exe -s http://127.0.0.1:8080/api/v1/tasks/<task_id>
# expected: state COMPLETED, assigned_node_name "Poco", result.runtime "browser"
```

If it stays `PENDING` forever, no worker page is open. That is the honest test of
whether a browser can do the job — and note the result is a JSON object, not a
frame.

### 8.4 Prove the Sunshine host is up (after the §4 install)

```powershell
Get-Service -Name '*sunshine*' | Select-Object Name,Status
# expected: Status Running

curl.exe -sk -o NUL -w "%{http_code}`n" https://localhost:47990
# expected: 401 (TLS handshake works, auth required); 000 means nothing is listening

Get-NetTCPConnection -State Listen -ErrorAction SilentlyContinue |
  Where-Object { $_.LocalPort -in 47984,47989,47990,48010 } |
  Select-Object LocalAddress,LocalPort | Sort-Object LocalPort
# expected: four listeners
```

### 8.5 Prove the stream end-to-end (after §4 + §5)

1. Moonlight shows the host by name (not just by IP).
2. Pairing completes; the host lists the published apps.
3. Launch a light title from §7 (Vampire Survivors or Hades).
4. With the stats overlay on, record **fps**, **latency**, **dropped frames** and
   **bitrate** for 60 s.
5. Acceptance for this hardware: **55–60 fps sustained, <40 ms reported latency,
   dropped frames <0.5 %/min, no audio drift.** If worse, fix in this order:
   bitrate to 10 Mbps → codec forced to H.264 → resolution to 900p.

### 8.6 Prove `scrcpy` works (optional, after §6)

```powershell
adb devices           # one line ending in "device"
scrcpy --max-size 1920 --bit-rate 8M
# expected: window opens, tablet screen mirrored, input works
```

---

## 9. Summary of what is and is not true

- **Verified on this machine:** winget ids/versions for Sunshine and scrcpy; the
  daemon's REST shape and fixed port 8080; node inventory; that `api.rs` has no
  streaming routes; that `detect_sunshine()` returns `false`; that
  `launch_moonlight()` is a stub; that `mesh-cli` is stubbed; that `wasm` is
  disabled.
- **Estimated, not measured here:** every fps figure in §7, the 15–40 ms latency
  figure in §5.3, and the 10–15 Mbps guidance (a well-known rule of thumb for
  1080p60 H.264 over LAN, not a lab result on this GPU).
- **Not done, therefore unverified:** installing Sunshine, installing Moonlight
  on the tablet, pairing, running an actual stream, installing or using scrcpy.
  Each such step is marked above.
