# Phase 8 — Security & Hardening report

Master prompt §13 / spec 15. This report records how each control (S1–S12) is
enforced, where, and which automated test proves it. The gate is
`npm run test:security` (build + `vitest run --config vitest.config.security.ts`).

## Gate result

| Check | Result |
| --- | --- |
| `npm run build` | exit 0 (web 243.40 kB JS / 23.24 kB CSS) |
| `npm test` | harness 78/78 · providers 58/58 · server 64/64 |
| `npm run doctor` | 11/11 ok |
| `npm run verify:harness` | 12/12 PASS |
| `npm run test:security` | **12 files / 65 tests passed** |
| `npm run typecheck --workspace @harness-studio/web` | clean |
| `npm run test:e2e --workspace @harness-studio/web` | 6 scenarios / 31 assertions PASS |

```
tests/security/no-browser-secrets.test.ts     1 test   S1
tests/security/vault.test.ts                  3 tests  S2
tests/security/redactor.test.ts               5 tests  S3
tests/security/child-env.test.ts              5 tests  S4
tests/security/path-guard.test.ts             6 tests  S5
tests/security/sensitive-files.test.ts        9 tests  S6
tests/security/origin.test.ts                 6 tests  S7
tests/security/ssrf.test.ts                   8 tests  S8
tests/security/bypass.test.ts                 4 tests  S9
tests/security/mcp-secrets.test.ts            8 tests  S10
tests/security/caps.test.ts                   7 tests  S11
tests/security/gitignore-audit.test.ts        3 tests  S12
```

The suite runs serially (`fileParallelism: false`) because several files bind
loopback ports, drive Chromium, and share the process-wide redactor. Browser
suites serve the **built** `packages/web/dist` through a small static+proxy
server, so the assertions cover the shipped bundle rather than a dev server.

## Control-by-control

### S1 — No secrets in browser storage or response bodies
`tests/security/no-browser-secrets.test.ts`

- Vault routes return `keyId`, `updatedAt`, `hint`, `storageBackend` only —
  never the secret (`packages/server/src/routes/vault.ts`).
- Provider views expose connection status and a masked hint, not the key
  (`packages/server/src/routes/providers.ts`).
- The Settings drawer writes keys straight to `POST /api/vault/keys` and clears
  the input on success (`packages/web/src/components/SettingsDrawer.tsx`).
- Test seeds a key over the API, types a second one through the UI, then scans
  `localStorage`, `sessionStorage`, IndexedDB (every object store), cookies, the
  rendered DOM, form values, every captured `/api` response body, a live SSE
  snapshot, and the redacted log file. All 7 haystacks are clean for both keys.

### S2 — Vault backends
`tests/security/vault.test.ts`

- Primary backend: `@napi-rs/keyring` → Windows Credential Manager
  (`packages/server/src/vault/secret-store.ts`).
- Fallback: AES-256-GCM encrypted file with a scrypt-derived key from the
  passphrase; blob contains salt/IV/tag only (`packages/server/src/vault/vault.ts`).
- Tests: real OS keyring round-trip under a unique `test:security:<uuid>` keyId
  (deleted in `finally`); encrypted-file round-trip that greps the blob for the
  plaintext; "locked" status when the file backend has no passphrase.

### S3 — Global redactor
`tests/security/redactor.test.ts`

- `Redactor` scrubs registered literal secrets (longest-first) plus Anthropic /
  OpenAI / Google / GitHub / GitLab / Slack / bearer token shapes
  (`packages/server/src/vault/redactor.ts`).
- Enforcement points: `SseHub.publish` (durable + transient frames, so SQLite
  replay is scrubbed too), the Fastify error handler (`ApiError` bodies), and
  the opt-in file logger (`packages/server/src/logging.ts`, 5 MB cap, owner-only
  where the platform supports it; default is stderr-only).
- Tests cover literal + shape scrubbing, nested objects, thrown provider errors,
  SSE wire + persisted `sse_events` rows, and an `ApiError` rendered through
  `app.inject`.

### S4 — Child environment sanitization
`tests/security/child-env.test.ts`

- `sanitizeChildEnv` (`packages/harness/src/env.ts`) is default-deny and
  shape-based: credential-suffixed names (`*_API_KEY`, `*_TOKEN`, `*_SECRET`,
  `*_PASSWORD`, `*_PASSWD`, `*_CREDENTIALS`, …) are dropped unless whitelisted;
  socket paths (`SSH_AUTH_SOCK`, `DBUS_SESSION_BUS_ADDRESS`) survive.
- Wired into the Bash spawn (`packages/harness/src/tools/bash.ts`) and MCP stdio
  spawn (`packages/harness/src/mcp/manager.ts`); `Vault.sanitizeEnv` delegates to
  the same function, and `ctx.extra.envWhitelist` is the explicit escape hatch.
- Tests spawn a real shell with a polluted parent env and assert the values are
  absent (value-based, since `cmd /c echo %VAR%` prints the literal on Windows),
  plus the whitelist path and delegation.

### S5 — Path guard
`tests/security/path-guard.test.ts`

- `PathGuard` (`packages/harness/src/permissions/path-guard.ts`) resolves the
  deepest existing ancestor with `fs.realpath`, rejects `..` escapes, UNC paths,
  alternate drives, and junction/symlink hops that leave the root; `extraRoots`
  widen the jail only for explicit `--add-dir` roots.
- Tests use a real junction and a sibling directory sharing a name prefix.

### S6 — Sensitive file rules
`tests/security/sensitive-files.test.ts`

- Path tools (`Read`/`Write`/`Edit`/MCP) hard-deny `.env`, `.env.*`,
  `*.pem`, `*.key`, `*.p12`, `*.pfx`, `*.keystore`, `vault.enc`, private SSH
  keys, `.netrc`, `.npmrc`, `.pgpass`, `.git-credentials` in **every** mode,
  including bypass. `.env.example` / `.env.sample` / `.env.template` are
  allow-listed before the `.env.*` deny rule (a user deny rule still wins).
- Bash is text, so `sensitiveFileInCommand` scans the command and returns an
  **ask** in non-bypass modes (a broad `Bash(cat:*)` allow does not bypass it);
  plan mode denies outright; bypass keeps its explicit opt-out semantics.

### S7 — Loopback binding, Host/Origin validation
`tests/security/origin.test.ts`

- Default bind is `127.0.0.1`; `AuthGuard` rejects non-loopback `Host` headers
  (DNS rebinding), cross-site `Origin`s, and allows loopback dev origins.
- Non-loopback binds refuse to construct without a bearer token;
  `Authorization: Bearer` is compared in constant time, `/api/health` and
  `OPTIONS` are exempt, and repeated failures are rate-limited per address.
- Tests drive raw `http.request` (to forge `Host`) and a guard with an injected
  clock for the rate-limit window.

### S8 — WebFetch SSRF
`tests/security/ssrf.test.ts`

- `assertPublicUrl` (`packages/harness/src/net/ssrf.ts`) accepts only
  credential-free HTTP(S), rejects dotted/decimal/octal IPv4, IPv6,
  IPv4-mapped IPv6, and every non-public v4/v6 range *before* connecting; DNS is
  resolved and **every** answer must be public (mixed answers rejected);
  internal hostnames (`localhost`, `*.localhost`, `*.internal`, metadata hosts)
  are refused even if DNS would resolve publicly.
- The WebFetch tool re-validates each redirect hop (max 3), caps the download at
  5 MB, and times out (`packages/harness/src/tools/webfetch.ts`).
- Tests include a live loopback HTTP server that must record **zero** hits.

### S9 — Bypass is never implicit
`tests/security/bypass.test.ts`

- `resolveRequestedMode` (`packages/harness/src/permissions/modes.ts`) accepts
  `bypass` only from `user`, `cli`, or `session` origins; `project-settings` and
  `user-settings` are downgraded to `default` with a reason and a warning log.
- Server-side, session creation reads the project `permissionMode` through this
  resolver; the UI mode pill requires `window.confirm` and renders a persistent
  red `role="alert"` banner (`data-testid="bypass-banner"`,
  `packages/web/src/app/App.tsx`), cleared when leaving bypass.
- Tests cover the pure resolver matrix, a project-settings downgrade with the
  log line, an explicit API bypass accepted, and the full Chromium flow
  (dismiss → stays in plan, accept → `data-mode="bypass"` + banner, exit → banner
  detached) with zero page errors.

### S10 — MCP secrets are vault references
`tests/security/mcp-secrets.test.ts`

- `parseMcpServers` (`packages/harness/src/mcp/config.ts`) refuses plaintext
  credentials at parse time: credential-shaped env names, token-shaped values
  (Anthropic/OpenAI/GitHub/GitLab/Slack/Google/AWS/JWT/bearer), credential
  headers, and token-shaped args, naming every offending field in one error.
- A value may mix literal text with a reference only when the remainder is an
  auth scheme word (`Bearer ${secret:remote-token}`); any other plaintext next
  to the ref is rejected.
- `resolveSecretRefs` resolves every `${secret:KEY}` at connect time and fails
  closed when a key is missing; `POST /api/mcp` maps parse failures to 400.
- Tests cover accepted refs, refused shapes/names/headers/args, aggregated error
  field names, ordinary config passthrough, resolution, and the HTTP 400 path
  (asserting the raw token never appears in the body).

### S11 — Resource caps
`tests/security/caps.test.ts`

- Read: 8 MB text window, implicit full reads over 2000 lines refused unless
  `limit`/`offset` is given, binary detection (NUL/ELF) refuses instead of
  dumping, oversized images refused before base64 inlining
  (`packages/harness/src/tools/read.ts`).
- Bash: 200k character capture cap (keeps the tail), per-call timeout 1s–600s,
  process-tree kill, external abort support (`packages/harness/src/tools/bash.ts`,
  `loop/cancellation.ts`).
- Tests assert bounded output/heap, refusal messages, a runaway loop killed in
  ~2 s with the process still serving a follow-up command, and abort handling.

### S12 — Repository hygiene
`tests/security/gitignore-audit.test.ts`

- `.gitignore` covers `.env*` (with `!.env.example`, `!.env.sample`), `vault.enc`,
  `*.enc`, `*.db`/`-wal`/`-shm`/`-journal`, `*.log`, `logs/`,
  `.harness/settings.local.json`, `.harness/cache/`, `.harness/spill/`,
  `.harness/uploads/`.
- Since the repo is not a git repository, the test copies the real `.gitignore`
  into a scratch `git init` directory, creates every protected artifact, stages
  with `git add -A`, and asserts git tracks none of them (`check-ignore` also
  passes for each) while `.env.example`/`.env.sample` stay tracked; `git status`
  is parsed per path so `.env.example` cannot mask a `.env` hit.
- A second test scans the live tree for committed `.db`/`.enc`/`.env`/`.log`
  artifacts and a third asserts every pattern is declared.

## Behaviour changes made to satisfy the gate

- New `packages/harness/src/env.ts` (S4) with the default-deny child env
  sanitizer, wired into Bash and MCP stdio.
- New `packages/harness/src/net/ssrf.ts` + `tools/webfetch.ts` (S8).
- `permissions/modes.ts`: `resolveRequestedMode` + `DEFAULT_PERMISSION_MODE`
  (S9); context reads the project default through it and logs downgrades.
- `permissions/engine.ts` (S6): `.env.example` allow-list before the deny rule,
  private-key/credential name coverage, Bash sensitive-file ask, plan-mode
  protected-file deny.
- `mcp/config.ts` (S10): ref-aware plaintext detection + `resolveSecretRefs`
  export from the harness root.
- `server/logging.ts` (S3): opt-in redacted file logger; error handler and SSE
  hub use `globalRedactor`.
- `server/mcp/controller.ts`: parse failures are 400s, not 404s.
- Web: confirmation dialog + persistent bypass banner (S9).

## Known limitations (accepted for v1)

- `WebSearch` ships disabled (no backend chosen); SSRF guards apply to
  `WebFetch`, which is the only outbound HTTP tool enabled.
- The redactor matches known token shapes, not arbitrary high-entropy strings;
  a custom secret must be registered via `globalRedactor.addSecret` (vault
  writes do this) to be scrubbed literally.
- S12 runs against a scratch repository because this checkout is not a git
  repo; the pattern list is therefore the source of truth, verified by git in
  the scratch repo.
- Windows `realpath` behaviour is exercised on this host; junction tests are
  skipped where the platform cannot create them (none here).
