# Mesh-Compute plan (19 December 2026)

## Goal
A small private cloud on your own network: a router sends each kind of job to a
laptop that can run it. Test through the web server first; build installers last.

## Test without installing
Run `start-test-server.cmd`, then open `http://<this laptop's IP>:8081` on other devices.
A browser device can join, watch and play. It does not run jobs for others.
A second laptop that should run jobs still needs the agent (`target\release\mesh-agent.exe
--coordinator http://<ip>:8081`), which needs no install.

## Routes (`apps/mesh-daemon/src/router.rs`)
| Route | State |
|---|---|
| batch | works, only goes to a device that has the tool |
| model | works; split across laptops confirmed only by hand |
| framework (Spark, Ray, Hadoop) | launches the command only; tools must be on PATH |
| container | launches Docker; Docker is not installed |
| session (games) | see blocker 1 |
| function, service, machine | refused with "not built yet" |

## Frameworks checked
- The repo adapters only start `spark-submit`, `ray`, `hadoop`, `docker`. See `framework-parity.md`.
- Ray multi-node is officially Linux-only; Windows is experimental (docs.ray.io).
- Spark and Hadoop on Windows need `winutils` and matching versions.
- So: keep them as optional routes; do not depend on them.

## Blockers and solutions
| # | Blocker | Solution | Done when |
|---|---|---|---|
| 1 | A real full-screen game cannot be both hidden and captured (RE6 showed on screen, and capture failed) | Virtual display driver, game runs on it; capture that display. Needs a driver install | RE6 plays on a phone with nothing on the host monitor |
| 2 | Games ignore window-message input | Virtual gamepad driver (ViGEm-style) | A real game responds to phone buttons |
| 3 | Audio is the whole system mix | Per-process loopback capture | Only game audio reaches the player |
| 4 | Running apps cannot be moved | Not solvable; move batch jobs only, or stream the app | - |
| 5 | Scripts that need local resources break when moved | Opt-out marker, and keep jobs that open localhost | Such a script stays local |
| 6 | Android cannot see or move other apps' work | Phone sends only its own jobs (AI prompts, files, streaming) | Phone prompt answered by a laptop |
| 7 | No encryption; model-split port is open to the network | TLS and a room key; restrict the port | Unknown device is refused |
| 8 | Phone hotspot is slow | Wi-Fi router or cable | Model loads in under a minute |

## Order of work
1. Router (done).
2. Game hiding with a virtual display (blockers 1-3).
3. Function route: store a function, call it by HTTP, run on the best peer.
4. Service route: copies on peers, request sharing, restart on failure.
5. Phone offload for AI and files.
6. Security, then installers.
