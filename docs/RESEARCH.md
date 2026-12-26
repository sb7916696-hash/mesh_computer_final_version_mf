# Can Mesh offload "everything"? Research and analysis (19 December 2026)

Research only. No app code was changed.

## Answer

**Not by moving any running program.** Nothing found does that on Windows.
**Yes, for far more than today, if each kind of work gets its own method** and a router picks one.
The goal becomes "every app gets the best available lane", and some apps' lane is "stays here".

## Why a running program cannot simply move

- Moving a process means recreating its memory, files, connections and devices elsewhere
  ([process migration](https://en.wikipedia.org/wiki/Process_migration)). Moving it before it starts is
  much cheaper than moving it while it runs.
- Even on Linux, [CRIU cannot dump](https://criu.org/What_cannot_be_checkpointed) a process that holds a
  hardware device, or a graphical app connected to a real display server.
- [Single system image clusters](https://en.wikipedia.org/wiki/Single_system_image) (several machines acting
  as one) are operating-system level projects. Those in the list that migrate processes, such as MOSIX,
  openMosix and Kerrighed, run on Linux or their own OS, and several have not released in years.
- I found no Windows equivalent to CRIU. Absence in a search is not proof.

## How existing systems do it

| System | Method | What to borrow | Catch |
|---|---|---|---|
| [outrun](https://github.com/Overv/outrun) | Runs your local command on another machine by mounting your whole file system there | The tool does not need installing on the helper; files fetched when needed, then cached | Linux only. Helper gets full access to your files |
| [Incredibuild](https://incredibuild.atlassian.net/wiki/x/EoAjK) | "Process virtualization": helper runs the process, OS calls for files are served from your machine; child processes are intercepted at launch | The closest thing to what you describe, on Windows | Commercial, closed. Speeds up work that splits into many processes. Page read is from 2017 |
| [Icecream](https://github.com/icecc/icecream) / distcc | Central scheduler sends compile jobs to the fastest free machine | Scheduler design | Compiling only |
| [HTCondor](https://htcondor.readthedocs.io/en/latest/users-manual/file-transfer.html) | Send input files to a sandbox, run, send new files back | Already close to what Mesh does; add resume-on-eviction | Jobs must be batch |
| [Nomad](https://developer.hashicorp.com/nomad/docs/concepts/scheduling/how-scheduling-works) | Filter machines that *can* run the job, then rank them | The router algorithm. Separate batch and service schedulers | Jobs are declared by the user |
| [Ray](https://docs.ray.io/en/latest/ray-core/walkthrough.html) | Code marks functions to run remotely | An SDK for people writing their own programs | The program must be changed |
| [llama.cpp RPC](https://github.com/ggml-org/llama.cpp/blob/master/tools/rpc/README.md) | Splits model layers across machines | Already used by Mesh | Its README calls it proof-of-concept, fragile and insecure |
| [exo](https://github.com/exo-explore/exo) | Auto-discovery, splits models by device and link speed, offers OpenAI/Ollama-compatible APIs | The compatible API idea | README covers macOS and Linux, not Windows |
| [Juice](https://github.com/Juice-Labs/Juice-Labs) | GPU over IP: an unmodified app uses a remote GPU | The only method here that could help a GPU app without moving it | Public repo's last release is 2023. Not tried. Slower on weak networks |
| Sunshine / Apollo | Run the app on the strong machine, stream the picture back | Works for graphical apps and games | The app and its files must be on that machine |

## What limits speed

- **Network.** Third-party benchmarks, not ours: splitting a small model over 2.4 GHz Wi-Fi fell from about
  25 to 3.4 tokens/s ([benchmark](https://github.com/fanqin314/distributed-llm-benchmark)); a cable instead of
  Wi-Fi helped some models a lot and others little ([write-up](https://balpars.com/posts/one-model-two-machines/)).
- **Splitting is for fitting, not speed.** It lets a model run that does not fit on one laptop.
- **[Amdahl's law](https://en.wikipedia.org/wiki/Amdahl%27s_law).** The part that cannot run in parallel caps
  the speed-up. Two laptops never give more than 2x, and usually less.

## Proposed router

Decide **when a program starts**, not after it is already running (today's Mesh freezes and kills it).

| Lane | For | How | State today |
|---|---|---|---|
| Move | Any command-line program that reads files, writes files and exits | Copy or project files to the helper, return output and console text | Partly: fixed list of programs |
| Open remotely | Desktop apps, editors, games | Start it on the helper, show it here | Game streaming exists; general apps do not |
| Split | Local LLMs too big for one laptop | One local OpenAI/Ollama-compatible address; apps point at it and Mesh chooses local, remote or split | Split exists; the address does not |
| Serve | Websites, APIs, functions | Run on the helper, forward the port | Not built |
| Parallel | Your own code, many independent items | Small SDK, or split file lists and frame ranges | Not built |
| Stay | Drivers, system services, anything tied to local hardware, unsaved open work | Leave it, and say why | Implicit |

Router steps (from Nomad): classify the program, filter helpers that can run it, rank by free resources and
network speed, compare estimated transfer plus run time with running locally, then show the reason.

### Making "any command" work
1. Replace the fixed list with: user launches through Mesh (`mesh run <anything>`, or a right-click entry).
2. Stream console output back, so the terminal keeps showing progress.
3. Send the program's folder along if the helper lacks the tool. Simple portable tools may work; installers,
   registry entries, drivers and licences will often break it.
4. Later, fetch files on demand with [ProjFS](https://learn.microsoft.com/en-us/windows/win32/projfs/projected-file-system)
   instead of copying whole folders. It needs Windows-side setup and real engineering.

### Safety
Running arbitrary commands on a friend's laptop is remote code execution. It needs an explicit join, a
per-device allow setting, a sandbox folder and a log. Do not mirror the whole disk as outrun does.

## What your examples get

| Example | Lane | Honest result |
|---|---|---|
| Python, FFmpeg, Blender command line | Move | Good |
| Blender window, pressing F12 | Stay, or open Blender remotely | The running window cannot move |
| Unreal Editor | Open remotely | Install on the strong laptop. Mesh cannot combine two machines for it |
| Unreal game | Open remotely | Picture works more easily than controls |
| LLM chat app | Split | Works only if the app lets you set the server address |
| Browser tabs, Office, video calls | Stay | No useful way to move them |

## Suggested order

1. `mesh run <anything>` with live console output. Biggest step towards "all tasks", and easy to demo.
2. The LLM address, so apps use the mesh without submitting jobs.
3. Open an app remotely (builds on streaming; input is the hard part).
4. Serve lane.
5. On-demand files. Test Juice separately before relying on it.

## Not verified
Nothing above was built or benchmarked here. Juice, exo, Apollo, outrun and Incredibuild were read about,
not run. Whether ProjFS or Juice work on your two laptops is unknown.
