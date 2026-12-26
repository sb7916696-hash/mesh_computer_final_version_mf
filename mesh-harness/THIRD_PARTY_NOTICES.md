# THIRD_PARTY_NOTICES.md

Attribution and licenses for third-party software referenced or used by THE-VEL.
This file is updated as dependencies are added (Phase 2 onward). Nothing in this list
confers rights over proprietary software that was only *observed*, never copied.

## Observed references (no code, prompts, or strings copied)

- **Anthropic Claude Code** (`@anthropic-ai/claude-code`, proprietary) — observed as a
  black box for behavioral reference only, per the clean-room rule (docs/clean-room.md).
  Not a dependency; not redistributed; nothing extracted from its bundle appears in
  this repository.

## UI inspiration

- **OpenCode** (open source; MIT; https://github.com/sst/opencode) — UI/UX behavioral
  reference for `packages/web` (spec 16). Patterns extracted only (part-based message
  model, collapsible tool cards, composer popovers); zero source code or assets copied
  into this repository. Analysis artifact: shallow clone at `C:\REA-ClaudeCode\_ext\opencode`
  (analysis-only, outside the deliverable package).

  MIT License text applies to any OpenCode material consulted; not redistributed here.

## Runtime dependencies (bundled from Phase 3)

- **@vscode/ripgrep** (MIT) — vendored ripgrep binary powering the harness `Grep` tool.
- **fast-glob** (MIT; © Denis Malinochkin / mrmlnc) — workspace file matching
  for the harness `Glob` tool (forward-slash normalized output, ignores built-ins).
- **better-sqlite3** (MIT) — Phase 0-verified; becomes sessions/state storage from Phase 4.

- **@modelcontextprotocol/sdk / inspector** (MIT) — MCP protocol reference for spec 8;
  SDK becomes a runtime dependency of `packages/harness` from Phase 4.
- **@napi-rs/keyring** (used Phase 0 verification; runtime dep in Phase 5) — keyring
  backend for spec 15 (MIT-like license per project README).
- **@vscode/ripgrep**, **@ast-grep/cli**, **Playwright**, **better-sqlite3** — Phase 0
  verified tooling (licenses recorded in `docs/tooling.md`).
