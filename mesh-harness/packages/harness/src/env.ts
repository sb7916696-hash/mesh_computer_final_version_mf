/**
 * Child-process environment hygiene (spec 15 §S4).
 *
 * A spawned shell must never inherit the harness's own credentials: provider
 * keys, bearer tokens, vault passphrases and anything else that looks like a
 * secret. The scrub is default-deny and shape-based, so it also covers keys the
 * harness knows nothing about (a CI runner exporting `OPENAI_API_KEY`, a user
 * shell exporting `GH_TOKEN`, ...). Callers that genuinely need to forward a
 * variable have to name it explicitly.
 *
 * Variables removed:
 * - anything ending in `_API_KEY`, `_TOKEN`, `_SECRET`, `_PASSWORD`,
 *   `_PASSPHRASE`, `_CREDENTIAL`/`_CREDENTIALS`, `_PRIVATE_KEY`, `_AUTH`
 *   (case-insensitive, with or without an underscore before the suffix);
 * - every `HARNESS_*` variable except the explicitly harmless ones below
 *   (`HARNESS_DATA_DIR` etc. are still stripped: they describe install state,
 *   not secrets, but a child has no business seeing them);
 * - `NODE_OPTIONS`/`NODE_EXTRA_CA_CERTS` are kept: they affect the runtime, not
 *   authorization.
 */

/**
 * Suffixes that mark a variable as credential-bearing. Deliberately anchored to
 * the END of the name so paths like `SSH_AUTH_SOCK` survive while
 * `AWS_SESSION_TOKEN` and `MY_API_KEY` do not.
 */
const CREDENTIAL_SUFFIX =
  /(?:^|_)(?:API_?KEY|ACCESS_KEY(?:_ID)?|SECRET(?:_KEY)?|SECRET_ACCESS_KEY|TOKEN|PASSWORD|PASSWD|PASSPHRASE|CREDENTIALS?|PRIVATE_KEY)$/i;

/** `HARNESS_*` variables are internal; none of them belong in a child shell. */
const HARNESS_INTERNAL = /^HARNESS_/i;

/** Vars that only describe where the install lives; still not forwarded. */
const NEVER_FORWARD = new Set<string>([
  "ANTHROPIC_API_KEY",
  "OPENAI_API_KEY",
  "GEMINI_API_KEY",
  "GOOGLE_API_KEY",
  "OPENROUTER_API_KEY",
  "ZAI_API_KEY",
  "Z_AI_API_KEY",
]);

/**
 * What `npm start` sets for itself. It isn't secret, but a project the agent builds
 * must not inherit it: `npm_config_ignore_scripts` would stop `npm install` building
 * that project's native modules.
 */
const NPM_RUN_STATE = /^(?:npm_|INIT_CWD$|PROJECT_CWD$)/i;

/** True when the variable name looks secret-bearing. */
export function isCredentialEnvName(name: string): boolean {
  const upper = name.toUpperCase();
  if (NPM_RUN_STATE.test(upper)) return true;
  if (NEVER_FORWARD.has(upper)) return true;
  if (HARNESS_INTERNAL.test(upper)) return true;
  if (CREDENTIAL_SUFFIX.test(upper)) return true;
  // `AWS_SESSION_TOKEN`, `GITHUB_TOKEN` etc. are covered by the suffix rule;
  // `SSH_AUTH_SOCK` is a socket path, not a secret, and must survive.
  return false;
}

export interface SanitizeEnvOptions {
  /** Variable names the caller explicitly wants to forward (exact, case-insensitive). */
  allow?: Iterable<string>;
  /** Base environment (defaults to `process.env`). */
  env?: NodeJS.ProcessEnv;
}

/**
 * Returns a copy of `env` with credential-shaped variables removed.
 * `allow` entries are always kept, even when they look like secrets (that is
 * the user's explicit opt-in, e.g. an MCP server config that references a
 * vault entry by name).
 */
export function sanitizeChildEnv(opts: SanitizeEnvOptions = {}): NodeJS.ProcessEnv {
  const source = opts.env ?? process.env;
  const allow = new Set([...opts.allow ?? []].map((name) => name.toUpperCase()));
  const out: NodeJS.ProcessEnv = {};
  for (const [name, value] of Object.entries(source)) {
    if (value === undefined) continue;
    if (allow.has(name.toUpperCase())) {
      out[name] = value;
      continue;
    }
    if (isCredentialEnvName(name)) continue;
    out[name] = value;
  }
  return out;
}

/** Names removed from `env` (for diagnostics/tests; never values). */
export function strippedEnvNames(env: NodeJS.ProcessEnv = process.env, allow: Iterable<string> = []): string[] {
  const kept = sanitizeChildEnv({ env, allow });
  return Object.keys(env).filter((name) => !(name in kept)).sort();
}
