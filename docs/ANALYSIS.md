# Full analysis: why only a few tasks moved, and what fixes it (22 December 2026)

## The cause, in one paragraph
The original spec (`MASTER_PROMPT_mesh_compute_v2.md`, sections 1 and 12) already had the right idea: run *your*
program on another laptop, with *your* files, without installing anything there. Pieces of it were written and
unit-tested, but the running app never called them. The worker simply ran a program name and hoped it was
installed. So only programs that happened to be on both laptops, using files in one small folder, could move.

## What the audit found
| Module | Lines | Used by the running app before today |
|---|---|---|
| `mesh-exec` (path translation, sandbox) | 2,919 | No |
| `mesh-ha` (backup coordinator) | 2,864 | No |
| `mesh-adapters` (split one render or video across laptops) | 2,132 | No |
| `mesh-cas` (send each file once) | 1,722 | No |
| `mesh-net` (encryption, discovery) | 2,295 | Pairing messages only |
| `mesh-profile` | 1,745 | AI memory estimates only |
| `mesh-stream`, `mesh-scheduler`, `mesh-transfer`, `mesh-runtime-api` | 2,557 | No |

`docs/v2/phase-8.md` says automatic offload uses the path-translation module. It did not.

## The method: your disk appears on the other laptop
New crate `crates/mesh-guest`:
1. Your laptop serves its files to **one job**, with a token that dies with the job.
2. The other laptop shows them as a drive (for example `Y:`) using **Windows Projected File System**, a built-in
   Windows feature that also works on Home. A file is fetched when the program opens it, then kept, so later
   runs are faster. Changed files are noticed and fetched again.
3. Your program starts from that drive with its paths and environment translated.
4. Text appears in your terminal as it is printed. Files are saved at their original paths on your laptop.

### Proven on one laptop with two separate agents
Every program below ran from the owner's disk through the drive; none was started from an installed copy.

| Kind | Tried | Result |
|---|---|---|
| Scripts | Python (SSL, SQLite, native modules), Python virtual environment, Node, batch file, PowerShell | Pass |
| Compilers and builds | C++ (g++), make, Java, Rust, a Rust project with cargo, npm build | Pass; the results run on the owner's side |
| Your own programs | A freshly compiled `.exe` | Pass |
| AI | A chat model with llama.cpp, model file on `D:` | Pass |
| Graphics card | FFmpeg encoding on the GPU | Pass |
| Other | .NET, zip | Pass |
| **Windowed apps** | WinRAR, VLC, HeidiSQL, VS Code, a small text app | Pass: real picture at 15 to 30 a second; mouse and keyboard tested in the text app |

**Moved by themselves, started normally:** a Python script; a home-made program Mesh had never seen (learned on its
first run, moved on its second); a windowed app marked "Allow moving". Both notifications were delivered.

**Not yet proven:** two real laptops, Blender, slow links, sound from windowed apps (not sent).

### What stays private
Password stores, SSH and key files, `.env` files and browser profiles are never served. Desktop, Documents,
Downloads, Pictures, Videos, Music and OneDrive are hidden unless the job works inside them. Programs may write
only where the job works and in AppData. **The connection is not encrypted yet.**

## Research: how others do it
| Project | Method | Used here |
|---|---|---|
| [Incredibuild](https://incredibuild.atlassian.net/wiki/x/EoAjK) | Runs your process elsewhere, files served on demand. Commercial | Same principle |
| [outrun](https://github.com/Overv/outrun) | The same for Linux, by mounting your disk remotely | Same principle, for Windows |
| [Microsoft hcsshim](https://github.com/microsoft/hcsshim) | Gives one group of processes a private view of the disk (bind filter + silo) | Next step, see below |
| [BuildXL](https://github.com/microsoft/BuildXL) | Watches file access of build steps | Not needed so far |
| [NVIDIA PAIR](https://www.nvidia.com/en-us/ai-on-rtx/personal-ai-router/) | Sends each AI request to an idle PC; does not split models | Similar to the 11500 address |
| [HTCondor](https://htcondor.readthedocs.io/) | Batch jobs on idle PCs; jobs must be described by hand | Ideas only |
| [exo](https://github.com/exo-explore/exo) | Splits AI models; macOS and Linux | llama.cpp does this here |

I found no free Windows tool that moves ordinary programs automatically without installing them. That is a real
difference for this project, though a search cannot prove none exists.

## Lessons from testing
- **A process must never open files on a drive it serves itself.** It waits for itself in the kernel and cannot
  be ended. The drive is therefore served by a separate program, `mesh-guest.exe`.
- **A guest program must be marked**, or the next laptop's watcher sends it on again.
- **With no other laptop online, nothing may be moved.** The old path sent the job back to the same laptop.
- **Do not copy results while the program runs.** Compilers failed at random because their files were being read.
- **A laptop that is resting (low battery) must say so**, or jobs given to it wait for ever.
- **Never send the screen as it is.** Only the app's own window, or the screen while nothing covers the app.
- **Learning must go on while the laptop is busy.** It used to stop exactly when it was needed.

## What each kind of work gets
| Work | Method | State |
|---|---|---|
| Known command-line tools and scripts | Your disk as a drive | Moves by itself when this laptop is busy |
| Any other command-line program | Same | Moves by itself after one full run of 5 seconds or more |
| Windowed apps | Opens there, shown and used here | Moves by itself once marked "Allow moving"; or from Tasks, "Run on another laptop" |
| Tools acting on something outside (git, docker, installers) | Stay | By design |
| AI models | Split through port 11500 | Works |
| One render or video on both laptops at once | `mesh-adapters` on top of the drive | Not connected |
| Games | Stream from the laptop that has them | Separate feature |
| A program already running | Cannot move | Not possible on Windows |

## Remaining limits of the method
- A program with your `C:\` path written **inside** its own files (not on its command line) may fail, because your
  `C:` is `Y:\C` there. Microsoft's private-view driver would remove this. Creating the private group worked here;
  attaching the view was refused to a normal user **and** to an administrator, so it probably needs a Windows
  service running as the system account. Not tested.
- Settings a program keeps in the Windows registry do not travel (HeidiSQL opened without its saved sessions).
- A program that talks to something on your own laptop (a local database, `localhost`) will not find it there.
- Each moved job adds about 2 to 4 seconds. Very short tasks should stay.
- Both laptops need Projected File System switched on; the installer must do it.

## Order of work
1. Prove it on two real laptops, then ship it.
2. Installer: switch on the feature, include `mesh-guest.exe`.
3. Encrypt the connection.
4. Split one render or video across laptops.
5. Sound, and smoother video, for windowed apps.
6. The system-account service, for programs with fixed paths.
