# Configuration

Harness Studio is configured in three places:

1. **CLI flags** — when starting the server or running `harness` directly.
2. **Environment variables** — runtime tuning and data dirs.
3. **Settings files** — `.harness/settings.json` plus per-project and per-workspace local scopes.

Settings are stored on disk; no secret value ever leaves the vault.

## 1. Environment variables

| Variable | Default | Meaning |
|---|---|---|
| `HARNESS_PORT` | `4747` | Port for `npm start` (and `harness-server --port`). |
| `HARNESS_WORKSPACE` | cwd | Workspace the agent operates on. |
| `HARNESS_NO_OPEN` | unset | Set `1` to suppress the browser on `npm start`. |
| `HARNESS_DATA_DIR` | `~/.harness/data` | Root for `harness.db`, the vault, scratch state. |
| `HARNESS_VAULT_PASSPHRASE` | unset | Enables the encrypted-file vault (`vault.enc`) when no OS keyring is available. |
| `HARNESS_VAULT_PATH` | unset | Explicit `vault.enc` path (default `<dataDir>/vault.enc`). |
| `THEVEL_GIT_BASH_PATH` | unset | Windows: the `bash.exe` to run commands in, when it isn't somewhere THE-VEL looks. |
| `THEVEL_DISABLE_BACKGROUND_TASKS` | unset | Set `1` to turn off background commands: a command that reaches its timeout is stopped, it can't be moved by hand, and `run_in_background` is refused. |
| `THEVEL_BACKGROUND_LIMIT_MS` | `600000` | How long a `-p` or `bg` run stays open after its result for each background command, counted from when it entered the background. It's stopped at this limit. |

Examples:

```powershell
# Windows PowerShell
$env:HARNESS_PORT="5000"
$env:HARNESS_NO_OPEN="1"
npm start
```

```bash
# macOS / Linux
HARNESS_DATA_DIR=/var/lib/harness HARNESS_VAULT_PASSPHRASE=long-random-string npm start
```

## 2. Settings files

Three scopes are read, in this priority order (later wins):

| Scope | Path | Purpose |
|---|---|---|
| user | `~/.harness/settings.json` | Your defaults across all projects. |
| project | `<workspace>/.harness/settings.json` | Team defaults committed to the repo. |
| local | `<workspace>/.harness/settings.local.json` | Local overrides, gitignored by default. |

Only user and project scopes are exposed over HTTP (`GET|PUT /api/settings`). Local is read-only for
permission rules and hook configs — it is never served by the API, so a cloned project can't escalate
privileges through `settings.local.json`.

The merged view is `user → project`, one level deep per object key, so a partial UI save never erases
sibling keys you set by hand.

## 3. Permissions

Permission rules live under `permissions` in settings:

```json
{
  "permissions": {
    "allow": [ "Read(**)", "Edit(src/**)", "Bash(node:*)" ],
    "deny": [ "Write(.env)", "Bash(*rm -rf*)" ]
  }
}
```

| Rule | Effect |
|---|---|
| `deny` always wins over `allow`, regardless of order. |
| Globs match tool names; `**` matches any path segment. |
| Sensitive-file rules are enforced in code regardless of settings. |
| Mode defaults (`default`/`acceptEdits`/`plan`) gate tools by category. |

Modes:

- `default` — read and session tools allowed; everything else prompts.
- `acceptEdits` — read/session/edit allowed; mutating tools prompt.
- `plan` — read/session allowed plus a narrow read-only Bash allowlist; everything else prompts.
- `bypass` — everything allowed without prompting. Can **only** come from an explicit user action
  (UI toggle with confirmation banner, API PATCH, or `--permission-mode bypass`). Project settings
  are silently downgraded to `default` if they request bypass.

## 4. Hooks

Hooks run external commands out-of-process with a JSON payload on stdin:

```json
{
  "hooks": [
    {
      "event": "PreToolUse",
      "matcher": "Bash(*)",
      "command": "node scripts/audit-cmd.js",
      "args": [],
      "timeout": 15
    },
    {
      "event": "SessionStart",
      "command": "node scripts/welcome.js"
    }
  ]
}
```

| Field | Meaning |
|---|---|
| `event` | `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PreCompact`, `Stop`, `SubagentStop`, `SessionEnd`. |
| `matcher` | Tool-name glob for tool events; `*` matches all. |
| `command` | Required. Executed in the workspace with a sanitized environment. |
| `args` | Optional argument array. |
| `timeout` | Seconds, 1–600; default 15. |

Results: exit 0 parses stdout as `{ decision: "allow"|"block", updatedInput?, additionalContext? }`;
exit 2 hard-blocks; anything else is a non-blocking warning. Timeouts kill the process tree.

Hook configs merge user → project → local scopes (later wins).

## 5. Model providers

Provider keys are stored in the vault under `provider:<id>` (see [docs/providers.md](providers.md)).
Keys can be added in **Settings → Providers** in the UI, or via the API:

```bash
curl -X POST http://localhost:4747/api/vault/keys \
  -H "Content-Type: application/json" \
  -d '{"keyId":"provider:anthropic","value":"sk-ant-..."}'
```

Custom OpenAI-compatible endpoints go in `customProviders` (project or user settings):

```json
{
  "customProviders": {
    "internal-gateway": {
      "displayName": "Internal gateway",
      "baseUrl": "https://llm.internal.example/v1",
      "apiKeyEnv": "provider:internal-gateway",
      "headers": { "X-Team": "platform" },
      "models": [
        { "id": "internal-model", "contextWindow": 128000, "maxOutputTokens": 8192, "supportsTools": true }
      ]
    }
  }
}
```

The key id is a vault key id — never an OS environment variable name or a plaintext secret.

## 6. MCP servers

MCP servers are configured as `mcpServers` in settings. Supported transports:

- `stdio` — `command` plus optional `args` and `env`.
- `streamable-http` / `sse` — `url` plus optional `headers`.

Security rule: every env/header/args value that looks like a token must be a vault reference:
`${secret:KEY}`. Plaintext secrets are rejected when settings are parsed, and MCP bridges never return
secret values to HTTP callers.

Example:

```json
{
  "mcpServers": {
    "context7": {
      "type": "stdio",
      "command": "npx",
      "args": ["-y", "@context7/mcp-server"],
      "env": { "CONTEXT7_API_KEY": "${secret:context7-api-key}" }
    },
    "fetch-mcp": {
      "type": "streamable-http",
      "url": "https://mcp.internal.example/sse",
      "headers": { "Authorization": "Bearer ${secret:mcp-token}" }
    }
  }
}
```

Endpoints: `GET|POST /api/mcp`, `DELETE /api/mcp/:name`, `POST /api/mcp/:name/restart`.

## 7. Language servers (`lspServers`)

The `Lsp` tool asks a language server for diagnostics, hover, definition, references and
workspace symbols. Servers come from four places, lowest priority first:

1. the built-in directory (TypeScript, Pyright, gopls, rust-analyzer, clangd, Lua, Bash);
2. `.lsp.json` in an installed plugin, or `lspServers` in its manifest;
3. `lspServers` in your user settings;
4. `.lsp.json` / `lsp.json` / `lspServers` in the workspace — only in a trusted folder,
   because these start processes.

The shape is the documented plugin one:

```json
{
  "lspServers": {
    "typescript": {
      "command": "typescript-language-server",
      "args": ["--stdio"],
      "extensionToLanguage": { ".ts": "typescript", ".tsx": "typescriptreact" }
    }
  }
}
```

A server that is not installed is reported with its install line, not hidden or faked.
Configuration is read when a session starts. `GET /api/lsp` lists what is installed here
without starting anything; Settings → LSP shows the same list.

## 8. CLI (`harness`)

```bash
npx harness run "<task>"          [--provider id] [--model m]
                                   [--cwd dir] [--max-turns N] [--json]
                                   [--permission-mode default|acceptEdits|plan|bypass]
                                   [--allow Tool(pattern)] [--deny Tool(pattern)]
npx harness revert <sessionId> <ckptId> [--cwd dir]
npx harness repl                  [--cwd dir] [--max-turns N]
npx harness doctor                # environment self-check (Phase 9 gate)
npx harness --help
```

Without `--provider`, `run` uses the first provider with a key. With no keys at all it uses Anthropic, which asks you for one.

## 9. Server (`harness-server`)

```bash
harness-server [workspace] [--host=127.0.0.1] [--port=4747] [--ui-dir=dir] [--open]
               [--auth-token=...] [--db=...] [--data-dir=...]
               [--vault-passphrase=...] [--allow-origin=https://...]
```

`npm start` is the recommended entry point; it builds if needed and calls `harness-server` with the
built UI mounted.

## 10. Data locations

| Item | Location |
|---|---|
| `harness.db` | `<HARNESS_DATA_DIR>/harness.db` |
| `vault.enc` | `<HARNESS_DATA_DIR>/vault.enc` (or `HARNESS_VAULT_PATH`) |
| vault index | `<HARNESS_DATA_DIR>/vault-index.json` |
| user settings | `~/.harness/settings.json` |
| project settings | `<workspace>/.harness/settings.json` |
| project local settings | `<workspace>/.harness/settings.local.json` |
| composer uploads | `<workspace>/.harness/uploads/<sessionId>/` (gitignored; deleted with its session) |

### Composer uploads

The **Attach** button in the composer (and dropping files on the composer) copies files
from the system into the session's workspace, so the ordinary `Read`/`Bash` tools can
open them without a second sandbox:

- One file per request, raw `application/octet-stream`; the display name travels in
  `?name=`. The server does not parse multipart bodies.
- **25 MiB** per file (HTTP `413` above that); the composer also caps a single pick at
  10 files and shows the limit as a toast before any bytes leave the browser.
- Names are reduced to one safe path segment: directories and `..` are stripped,
  control/Windows-reserved characters are replaced, trailing dots/spaces are removed,
  and Windows device names get a `_` prefix. Collisions become `name (1).ext`.
- Files are written with exclusive-create and mode `0600`; a resolved path that leaves
  `<workspace>/.harness/uploads/<sessionId>/` is refused. Removing a pill deletes its
  file, and deleting the session removes the whole folder.
- Image extensions (`.png`, `.jpg`, `.gif`, `.webp`, `.avif`, `.bmp`, `.ico`, `.tif`,
  `.tiff`) and an explicit image hint mark a pill as an image; everything else is a
  file. Both kinds still travel to the model as attachment paths.

### Browser element annotation

The target button in the Browser panel turns the next click on the page screenshot into
an element selection instead of a page click:

- The click is mapped back to the shared page's 1280×800 viewport and resolved with
  `document.elementFromPoint`, so the annotation targets exactly the element under the
  pointer.
- The selector prefers a unique `#id`, then `[data-testid]`, `[data-test]`, `[name]` or
  `[aria-label]`, then the shortest `nth-of-type` path that still matches one element.
- The server returns the tag, id/classes, role/name, visible text, outer HTML, bounding
  rect and a small computed-style subset, and paints a temporary outline that appears in
  the next screenshot. The outline has `pointer-events: none`, is removed on navigation,
  Escape, or when the panel closes, and is never part of the page's own DOM state.
- The comment box appends a structured block to the composer (`page:`, `selector:`,
  `element:`, `text:`, `change:`) so the agent can act without guessing which element the
  user meant. `Ctrl+Enter` adds it; Escape cancels.

## 11. .gitignore (S12)

Sensitive files are denied by name in `.gitignore`: `.env`, `.env.*` (except the documented
allow-list), `.netrc`, `.npmrc`, `.pgpass`, `.git-credentials`, `*.key`, `*.pem`, `id_*`, `secrets.*`,
and anything under `.harness/` except `settings.json`. The repository's own
`.gitignore` also lists `.harness/cache/`, `.harness/spill/`, `.harness/skills/` and
`.harness/uploads/`. Never commit keys; use the vault.
