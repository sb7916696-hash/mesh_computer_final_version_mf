# Spec 15 — Security: Vault, Redaction & Hardening Controls

Status: draft (Phase 1) | Master prompt: §9 (vault/secrets), §13 (checklist S1–S12) | Owner: `packages/server/src/vault/` + `packages/shared/src/redactor.ts`

## Purpose

Store API keys and MCP secrets so they never leak: OS keyring primary storage, encrypted
file fallback, vault-reference indirection for config files, runtime-only injection,
aggressive redaction, plus the 12 automated hardening controls that gate Phase 8.

## Execution Flow — key entry flow (master §9.1)

1. User enters key in Web UI (Settings → Providers, or MCP Secrets).
2. `POST /api/vault/keys { keyId: "provider:anthropic", secret }` — **accepted only on
   `127.0.0.1` with strict `Origin`/`Host` verification** (S7 ties in; rejects
   DNS-rebinding & cross-site CSRF).
3. Input cleared client-side immediately; server response NEVER contains raw secrets:
   `{ keyId, configured: true, hint: "sk-a…9f2a", storageBackend: "os-keyring" | "encrypted-file" }`.

## Storage backends (master §9.2–§9.3)

| Backend | Mechanism | Failure mode |
|---|---|---|
| **Primary: OS keyring** | `@napi-rs/keyring` service `"HarnessStudio"`, account `keyId` (Windows Credential Manager / macOS Keychain / Linux Secret Service) | init throws (headless container/SSH) → fallback |
| **Fallback: `vault.enc`** | AES-256-GCM, random 96-bit IV per write, 128-bit auth tag; key via scrypt (`N=2^17, r=8, p=1`, random 32-byte salt) from `HARNESS_VAULT_PASSPHRASE` or Windows DPAPI (CryptProtectData, per-user SID); file ACLs restricted to current user (`icacls` / `0600`) | corruption/auth-tag mismatch → refuse load, prompt re-entry; never auto-recreate silently |

## Data Shapes (TypeScript/Zod)

```ts
interface VaultEntry { keyId: string; /* "provider:anthropic" | "mcp:<server>:<field>" */
                      updatedAt: number; hint: string; storageBackend: "os-keyring"|"encrypted-file"; }
const SECRET_REF = z.string().regex(/^\$\{\s*secret:[A-Za-z0-9_.-]+\s*\}$/); // config grammar
```

## Runtime injection & redaction (master §9.4)

- Secrets load **in-memory at call time** inside `packages/server` when an adapter makes
  an outbound request. Never serialized into session state; never written to SQLite.
- **Child-process hygiene (S4):** `Bash` and MCP-stdio spawns receive a stripped env —
  any `*_API_KEY`/`*_TOKEN` in the harness process env removed unless the user explicitly
  whitelists a var by name.
- **Global redactor (`redactor.ts`, S3):** in-memory set of active secret values (≥ 8
  chars) + regex patterns (`sk-ant-…`, `sk-…`, `AIza…`, `Bearer …`). Applied to: log
  lines, SSE error payloads, SQLite error columns, tool outputs on their way to history
  (tool_result text), and hook stdin/stdout passthrough. Replacement token `[REDACTED]`.

## Vault-referenced config (S10)

`.harness/settings.json` stores `${ secret:KEY }` placeholders only (spec 8 example);
resolution happens at connect/stream time. A settings file containing a plaintext key
matching known key patterns is refused at parse time with a pointer to the vault flow.

## Hardening checklist S1–S12 (Phase 8 gate; tests in `tests/security/`)

| # | Control | Test file |
|---|---|---|
| S1 | Zero secrets in localStorage/sessionStorage/IndexedDB/cookies/GET/POST bodies | `no-browser-secrets.test.ts` |
| S2 | Keyring roundtrip + AES-256-GCM fallback roundtrip | `vault.test.ts` |
| S3 | Redactor scrubs provider errors, SSE errors, logs | `redactor.test.ts` |
| S4 | Child Bash env carries no vaulted secrets | `child-env.test.ts` |
| S5 | Path guard: realpath symlinks/junctions, `..`, UNC, drive escapes | `path-guard.test.ts` |
| S6 | Built-in denies: `.env`, `*.pem`, `*.key`, `vault.enc` | `sensitive-files.test.ts` |
| S7 | Strict `127.0.0.1` default bind + Origin/Host validation (DNS-rebind/CSRF) | `origin.test.ts` |
| S8 | WebFetch SSRF block: loopback/`::1`/link-local/RFC1918 | `ssrf.test.ts` |
| S9 | Bypass off by default; project settings alone cannot enable; red banner | `bypass.test.ts` |
| S10 | MCP secrets only as `${secret:...}` refs in project files | `mcp-secrets.test.ts` |
| S11 | Oversized reads/binary dumps/`yes` loops hit byte/time caps without OOM | `caps.test.ts` |
| S12 | `git status` audit: no `.db`/`.enc`/`.env`/log artifacts committable | `gitignore-audit.test.ts` |

## Edge Cases & Failure Modes

- Keyring locked / access denied mid-session → adapter call fails with typed `auth`
  error (spec 13); UI prompts re-entry; no silent re-prompt of system keyring in a loop.
- Same secret entered twice → hint updated; values compared at redactor level only
  (set semantics), no plaintext comparison persisted.
- User downgrades backend (keyring → file) → migration copies secrets, deletes old
  entries; done one entry at a time with rollback on error.
- Redactor false positives (user legitimately prints a key-shaped string) → acceptable
  over-redaction; documented trade-off, no config to disable in v1.
- `HARNESS_VAULT_PASSPHRASE` unset + DPAPI unavailable → vault refuses writes (not a
  silent plaintext fallback — master §9 requires no plaintext persistence).
- Log ring buffer retains redacted lines only; raw strings never admitted (S11 caps size).

## Authorized Sources

- Master prompt §9 (requirements, design) and §13 checklist items S1–S12 (verbatim control definitions).
- `@napi-rs/keyring` public README (exports `Entry`/`AsyncEntry`; usage patterns) — permissive OSS.
- Node `node:crypto` public docs (AES-256-GCM, scrypt) and Windows DPAPI public docs.
- Web UI origin-verification pattern from public Fastify docs (`@fastify/helmet`, hook examples).
