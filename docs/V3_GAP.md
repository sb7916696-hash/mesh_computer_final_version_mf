# Your v3 plan compared with what exists (20 December 2026)

A comparison only. None of the v3 phases has been started. "Seen" means found in the code, not verified to work.

## Differences from the plan's assumptions
- **Apollo is not installed** on this laptop, and no Apollo or Sunshine service is registered. A Sunshine
  folder ships inside the Mesh install. SudoVDA is therefore absent; the separate Virtual Display Driver is present.
- Mesh streams with its own capture (FFmpeg and window capture), not through Sunshine or Apollo.

| Phase | In the plan | Exists today | Gap |
|---|---|---|---|
| 0 Doctor | `mesh doctor` | Not found | All of it |
| 1 Trust | Pairing, per-peer permissions, TLS | Room codes; pairing and identity code in `mesh-security` (seen) | Per-peer permissions; TLS between agents not verified |
| 2 Agent | Background agent, telemetry, loopback API | `mesh-agent`: telemetry, heartbeats, token-protected local API (works) | Tray and start-at-login are the desktop app's job; CPU score missing |
| 3 Profiler | Learn apps, suggest once | Peak memory and CPU per app, Automatic / Allow / Never (works, simpler) | Duration, window detection, suggestion toast |
| 4 Decision | Pure function with time estimates, dry run | Admission policy and `mesh-classifier` (works); dry-run endpoint | Peer speed and transfer estimates |
| 5 Interception | IFEO shim, decide at launch | `mesh-launch.exe` shim and `ifeo.rs` registry code (seen) | Added in 2.7.0: opt-in per program (python, node, ffmpeg, blender). The shim path was tested; the registry switch needs approval and was not. Output appears when the job ends |
| 6 Files, console | Share files, live console, llama `--rpc` | Folder is copied; output shown when finished; split through port 11500 (works) | Files outside the folder, live terminal. A llama.cpp split switch was added in 2.7.0 |
| 7 Hidden streaming | Apollo/Sunshine, virtual display, window placer | Own streamer, virtual display, window placer (RE6 works hidden on the host) | Apollo/Sunshine backends |
| 8 Pressure mode | Opt-in suspend at start | Freeze and relief ladder (seen) | Opt-in list, pressure mode |
| 9 Hardening | E2E steps, recovery | Unit tests (97 agent, 123 daemon) | Written E2E steps, re-attach after restart |

## Suggested first step
Phase 5 is the biggest real improvement and reuses existing code: wire `mesh-launch` and `ifeo.rs` so Mesh
decides **before** a program starts, instead of stopping it afterwards. It changes Windows registry settings
and needs administrator approval, so it should ship with an off switch.
