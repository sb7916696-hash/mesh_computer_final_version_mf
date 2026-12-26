# Mesh-Compute: what blocks "universal" offload (20 December 2026, version 2.5.0; row 8 updated for 2.7.0)

## Short version
Mesh can move work that **starts fresh, reads files, writes files and finishes**. It can split AI models.
It can show an app running on the host to another laptop. It cannot make two laptops behave as one
computer, so a program already running, or one that draws on your screen, cannot simply move.

## Tested on two real laptops
| Task | Result |
|---|---|
| Python script moved automatically | Works |
| Tool folder sent to the other laptop | Works |
| Website hosted there, opened here | Works |
| AI model split across both laptops | Works (layers on both) |
| Remote windowed app | **Not passed.** The player joined; no click or typing reached the app |
| Game stream | **Not working:** black screen reported |
| FFmpeg, Blender, Java | Not tested |

## Blockers

| # | Blocker | What it stops | Way forward | Effort |
|---|---|---|---|---|
| 1 | A running Windows program cannot move to another machine | Offloading something already lagging | No fix. Decide when it starts | Not possible |
| 2 | Mesh stops a program and restarts it elsewhere | Chats, anything interactive or with unsaved work | Decide before it starts, or keep the console connected to the remote run | Large |
| 3 | Only a list of program types is moved automatically | Unknown programs | "Allow moving" per app (command-line only). Mesh cannot guess that killing an unknown program is safe | By design |
| 4 | Programs with windows are never moved | Blender window, editors, games, browsers | Open them on the other laptop and stream the screen | Partly built |
| 5 | The other laptop needs the tool | Moving FFmpeg, Blender etc. | Install it there, or send a portable folder | Partly built |
| 6 | Only files in the job's folder travel | `llama-cli -m D:\models\...`, scripts reading other folders | Send named files from anywhere; on-demand file access later | Medium |
| 7 | Acts only when this laptop is over its limits | Work stays local while memory is free | Lower the limit in Settings | By design |
| 8 | llama.cpp run directly does not use the room | Automatic layer split for `llama-cli` | 2.7.0 adds a switch that sets `LLAMA_ARG_RPC`. Setting the variable was tested; a split run through it was not | Added |
| 9 | Split is limited by the network | Speed. Splitting lets a big model fit; it is often slower | Cable or faster Wi-Fi | Hardware |
| 10 | Game capture: full-screen DirectX games often give a black picture | Streaming such games. RE6 here is set to `FullScreen=ON` (likely cause, not proven) | Set the game to windowed; capture the whole display instead | Medium |
| 11 | Many games ignore software-sent input | Controlling them remotely | Virtual gamepad driver (e.g. ViGEmBus) | Medium to large |
| 12 | A game cannot use the other laptop's CPU, GPU or RAM | "Offloading" a running game | Run the whole game on the stronger laptop and stream it | Not possible otherwise |
| 13 | Hosted network | Website blocked on a Public network on some laptops | Set Wi-Fi to Private | Settings |
| 14 | Anyone in the room can control a shared app or run jobs | Use with strangers | Per-device approval. Not built | Medium |

## Heavy game and an AI model together
- The game stays where it is (blockers 1 and 12).
- An AI app pointed at `http://127.0.0.1:11500`: if the model does not fit in the **free** memory left by the
  game, its layers are split with the other laptop. llama.cpp shares layers by each device's free memory.
  This combined case has not been tested.
- `llama-cli` typed directly: not split. See blocker 8.

## Order of work
1. Fix the black stream (10), then input for games (11).
2. llama.cpp hook (8).
3. Keep the terminal connected to a moved job, and send named files from any folder (2, 6).
4. Device approval (14).
