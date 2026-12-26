# Running a local LLM with Harness Studio

This is the practical companion to `docs/providers.md` §11. It covers starting a model server on
the machine, pointing the harness CLI and the web app at it, and connecting a server that lives on
another device.

Nothing here needs an account, a key from a vendor, or network access beyond your own LAN.

---

## 1. Why a local model at all

- **No billing.** The profile is written with zero-cost capabilities, so the model never trips the
  paid-model guards.
- **Works offline.** A LAN or loopback endpoint keeps working when the internet does not.
- **Private.** Prompts never leave the machine or the subnet.
- **Testable.** Every claim in this repository about the agent loop can be re-checked without
  spending money.

The trade is speed. A 4B model on a CPU is roughly 35 tokens/second for prefill — see §6 for real
numbers from this machine.

---

## 2. Start a server

### llama.cpp (`llama-server`)

Installed with `winget install ggml.llamacpp`; the binary lands in
`%LOCALAPPDATA%\Microsoft\WinGet\Packages\ggml.llamacpp_*\llama-server.exe`.

```powershell
$bin = "$env:LOCALAPPDATA\Microsoft\WinGet\Packages\ggml.llamacpp_Microsoft.Winget.Source_8wekyb3d8bbwe\llama-server.exe"
& $bin -m C:\models\Qwen3-4B-Q4_K_M.gguf `
       --alias qwen3-4b `
       --host 127.0.0.1 --port 11434 `
       --api-key mesh-local-key `
       -c 16384 -t 8 -ngl 0 `
       --flash-attn on -ctk q8_0 -ctv q8_0 `
       --no-webui
```

Flag by flag:

| Flag | Why |
|---|---|
| `-m` | the GGUF file. 4B at `Q4_K_M` is ~2.5 GB and fits in 16 GB of RAM with room to spare. |
| `--alias` | the id `GET /v1/models` reports. This is what `--model` must match. |
| `--api-key` | makes the server require `Authorization: Bearer`. Omit it and the endpoint is open to the LAN. |
| `-c` | context window. **This must be the same number you pass to `thevel local --context-window`.** |
| `-t` | CPU threads. Leave a couple of cores for the OS. |
| `-ngl` | layers offloaded to GPU. `0` forces CPU; raise it if you have VRAM. |
| `-ctk`/`-ctv` | K/V cache quantisation. Saves memory at a small quality cost. |
| `--no-webui` | no need for the bundled browser UI on a headless box. |

`scripts/start-local-llm.ps1` does the same with a readiness check; run it with `-WhatIf` to see the
command it would run.

### Ollama

```bash
ollama serve           # listens on 127.0.0.1:11434, no key
ollama pull qwen3:4b
```

Ollama's OpenAI-compatible endpoint is `http://127.0.0.1:11434/v1`. It ignores `--api-key`, so
`thevel local` is called without one.

### LM Studio

Start the local server from the Developer tab (default port 1234), then:

```bash
thevel local --base-url http://127.0.0.1:1234/v1 --model <id-from-the-server>
```

### vLLM

```bash
vllm serve Qwen/Qwen3-4B --port 8000 --api-key mesh-local-key
thevel local --base-url http://127.0.0.1:8000/v1 --model Qwen/Qwen3-4B --api-key mesh-local-key
```

---

## 3. Connect it

```bash
thevel local --base-url http://127.0.0.1:11434/v1 \
             --model qwen3-4b \
             --api-key mesh-local-key \
             --context-window 16384 \
             --json
```

Real output from this machine:

```json
{"ok":true,"provider":"local","base_url":"http://127.0.0.1:11434/v1","model":"qwen3-4b",
 "models":["qwen3-4b"],"key_stored":true,"context_window":16384}
```

Without `--json` the same result is printed as a short block naming the endpoint, the model, the
context size and where the key went.

The command **validates before writing**. It fetches `GET /models`, so a stopped server, a wrong
port, a rejected key or a model id the server does not serve all fail here — with the server's own
message — instead of failing later inside a session.

`thevel local --clear` removes the profile and deletes the keyring entry.

---

## 4. Use it

CLI:

```bash
thevel -p "Reply with exactly: OK" --provider local --model qwen3-4b
```

Web app: the profile appears in the provider list as **Local LLM** (id `local`) once
`customProviders.local` is in `~/.harness/settings.json`. The provider list is cached for five
minutes (`GET /api/providers`), so a profile added while the app is open shows up after a refresh of
that endpoint or a restart. Pick the model, start a session, and it behaves like any other
provider: tools, streaming and abort all go through the same adapter.

Mesh-Compute: the desktop app writes the same block when it detects a local server, and calls
`thevel local-auto` when a peer announces one — see §5.

---

## 5. A model on another device

The descriptor is the contract between the mesh and the harness. On the harness side it is read
from stdin:

```bash
echo '{"provider":"local","base_url":"http://192.168.43.34:11434/v1","model":"qwen3-4b",
       "api_key":"mesh-local-key","context_window":16384}' | thevel local-auto --json
```

| Field | Aliases | Required | Default |
|---|---|---|---|
| `base_url` | `baseUrl` | yes | — |
| `provider` | `name` | no | `local` |
| `model` | — | no | first id the server lists |
| `api_key` | `apiKey` | no | none stored |
| `context_window` | `contextWindow` | no | `8192` |
| `json` | — | no | `false` |

Running it twice with the same descriptor is safe: the profile is replaced, not appended, and the
keyring entry is overwritten with the same value. That is what makes it usable from an automation
path that may retry.

Because the steps are identical to `local`, a descriptor pointing at a server that is down fails
immediately rather than leaving a dead profile behind.

---

## 6. Real numbers from this machine

Intel Core 5 210H, 16 GB RAM, integrated graphics, Qwen3-4B `Q4_K_M`, CPU only:

| Measurement | Result |
|---|---|
| `GET /v1/models` after start | HTTP 200 within 20 s of launch |
| `thevel local` round trip | under 3 s (one HTTP call + one settings write) |
| prefill, 6,144 tokens | 138.69 s → 44.30 tok/s |
| prefill, 8,192 tokens | 232.52 s → 35.23 tok/s |
| `-p "Reply with exactly: OK"`, full run | ~5 minutes, final line `OK` |

The harness prepends roughly 9k tokens of system prompt, which is why a one-word answer takes
minutes. This is prefill, not generation: the loop is dominated by reading the prompt, not by
writing two tokens.

Practical consequences:

- Use `--context-window` no larger than the server's `-c`, and keep prompts short.
- Do not put a CPU-only local model on a latency-sensitive path (interactive chat, per-turn tool
  loops). It is fine for batch jobs, offline work, and correctness testing.
- On a GPU, `-ngl 99` changes these numbers by an order of magnitude.

---

## 7. When it does not work

| Symptom | Cause | Fix |
|---|---|---|
| `no LLM server at …` | server not running, wrong port, or firewall | `curl http://127.0.0.1:11434/v1/models` from the same shell |
| `HTTP 401 … the server rejected the key` | key mismatch between `--api-key` and the client | restart the server with the same key, or rerun `thevel local` with it |
| `does not serve "<model>" … Available models: …` | `--model` does not match `--alias` | use one of the listed ids |
| `answered but lists no models` | server is up but has no model loaded | load a model first |
| Answers start with a long reasoning trace | Qwen3 thinking is on | the profile sets `extraBody.chat_template_kwargs.enable_thinking: false`; check it survived the settings write |
| Answers are cut off mid-sentence | prompt + generation exceeded the server context | raise `-c` **and** `--context-window` together |
| Works in CLI, missing in the web app | provider list cache | wait five minutes or restart the app |
| `unauthorized: Invalid API Key` lines in the server log while the harness works | another client is polling the port | find it with `Get-NetTCPConnection -LocalPort 11434`; harmless, but noisy |

---

## 8. What not to do

- Do not paste the key into `extraHeaders`. The key belongs in the keyring; `apiKeyEnv` is what the
  adapter reads.
- Do not leave `llama-server` bound to `0.0.0.0` without `--api-key`. The mesh broadcasts the
  endpoint to every device on the LAN.
- Do not point `--context-window` above what the server was started with. The harness will accept a
  prompt the server then silently truncates.
- Do not commit `~/.harness/settings.json` with a `baseUrl` that resolves from the internet. A
  profile is a place a prompt gets sent.
