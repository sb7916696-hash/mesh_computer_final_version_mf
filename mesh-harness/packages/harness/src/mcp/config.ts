/**
 * MCP server configuration (spec 8): typed `.harness/settings.json →
 * mcpServers` entries with `${ secret:KEY }` vault references resolved at
 * connect time via the auth bridge (never persisted plaintext).
 */
import { z } from "zod";

/** Common fields shared by every transport. */
const BaseServerFields = {
  timeoutMs: z.number().int().min(1_000).max(600_000).optional(),
  disabled: z.boolean().optional(),
};

export const StdioServerConfigSchema = z.object({
  type: z.literal("stdio"),
  command: z.string().min(1),
  args: z.array(z.string()).optional(),
  /** env vars for the child process; values may be `${ secret:KEY }` refs */
  env: z.record(z.string(), z.string()).optional(),
  cwd: z.string().optional(),
  ...BaseServerFields,
});

export const HttpClientConfigSchema = z.object({
  type: z.enum(["streamable-http", "sse", "websocket"]),
  url: z.string().min(1),
  /** request headers; values may be `${ secret:KEY }` refs */
  headers: z.record(z.string(), z.string()).optional(),
  ...BaseServerFields,
});

export const McpServerConfigSchema = z.discriminatedUnion("type", [
  StdioServerConfigSchema,
  HttpClientConfigSchema,
]);

export type StdioServerConfig = z.infer<typeof StdioServerConfigSchema>;
export type HttpClientConfig = z.infer<typeof HttpClientConfigSchema>;
export type McpServerConfig = z.infer<typeof McpServerConfigSchema>;

export const McpServersMapSchema = z.record(z.string(), McpServerConfigSchema);
export type McpServersMap = z.infer<typeof McpServersMapSchema>;

/**
 * Plaintext-credential refusal (spec 15 §S10). A project-controlled
 * `.harness/settings.json` must never be able to smuggle a raw token in, so
 * every env/header/arg value either references the vault — `${secret:KEY}` —
 * or is rejected. Shapes are matched independently of the variable name so
 * `env: { FOO: "sk-ant-..." }` is caught too.
 */
const TOKEN_SHAPES: RegExp[] = [
  /sk-ant-[A-Za-z0-9_-]{16,}/,
  /sk-(?:proj-)?[A-Za-z0-9_-]{20,}/,
  /gh[pousr]_[A-Za-z0-9]{20,}/,
  /glpat-[A-Za-z0-9_-]{16,}/,
  /xox[baprs]-[A-Za-z0-9-]{10,}/,
  /AIza[A-Za-z0-9_-]{20,}/,
  /AKIA[0-9A-Z]{16}/,
  /eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}/, // JWT
  /Bearer\s+[A-Za-z0-9._~+/=-]{20,}/i,
];

/** Environment variable names whose value must therefore be a vault ref. */
const SECRET_ENV_NAME =
  /(?:^|_)(?:API_?KEY|ACCESS_KEY(?:_ID)?|SECRET(?:_KEY)?|SECRET_ACCESS_KEY|SESSION_TOKEN|TOKEN|PASSWORD|PASSWD|PASSPHRASE|CREDENTIALS?|PRIVATE_KEY)$/i;

/** Request headers that always carry credentials. */
const SECRET_HEADER = /^(?:authorization|proxy-authorization|cookie|set-cookie|x-api-key|api-key|x-auth-token|x-access-token)$/i;

/** A value that is exactly one vault reference (surrounding space allowed). */
const VAULT_REF_ONLY = /^\s*\$\{\s*secret:[A-Za-z0-9_-]+\s*\}\s*$/;

/** Any vault reference anywhere in a value. */
const VAULT_REF = /\$\{\s*secret:[A-Za-z0-9_-]+\s*\}/g;

/**
 * Literal text that may sit next to a reference without being a credential
 * itself: an auth scheme word (`Authorization: Bearer ${secret:...}`).
 */
const BENIGN_REF_REMAINDER = /^\s*(?:Bearer|Basic|Token|Bot|ApiKey|Key)?\s*$/i;

function stripRefs(value: string): string {
  VAULT_REF.lastIndex = 0;
  return value.replace(VAULT_REF, " ");
}

/**
 * True when a value is a vault reference, optionally wrapped in a non-secret
 * auth-scheme prefix. Any other literal text next to the ref means the caller
 * is storing part of the credential in plaintext, which stays refused.
 */
function isRefBackedValue(value: string): boolean {
  if (VAULT_REF_ONLY.test(value)) return true;
  VAULT_REF.lastIndex = 0;
  if (!VAULT_REF.test(value)) return false;
  const remainder = stripRefs(value);
  if (hasTokenShape(remainder)) return false;
  return BENIGN_REF_REMAINDER.test(remainder);
}

function hasTokenShape(value: string): boolean {
  return TOKEN_SHAPES.some((re) => re.test(value));
}

function assertNoPlaintextSecrets(name: string, servers: Record<string, unknown>): void {
  const problems: string[] = [];
  for (const [serverName, raw] of Object.entries(servers)) {
    if (!isRecord(raw)) continue;
    const where = "mcpServers." + serverName;

    const env = isRecord(raw.env) ? raw.env : {};
    for (const [key, value] of Object.entries(env)) {
      if (typeof value !== "string" || value.trim() === "") continue;
      if (isRefBackedValue(value)) continue;
      if (SECRET_ENV_NAME.test(key) || hasTokenShape(value)) {
        problems.push(where + ".env." + key);
      }
    }

    const headers = isRecord(raw.headers) ? raw.headers : {};
    for (const [key, value] of Object.entries(headers)) {
      if (typeof value !== "string" || value.trim() === "") continue;
      if (isRefBackedValue(value)) continue;
      if (SECRET_HEADER.test(key) || hasTokenShape(value)) {
        problems.push(where + ".headers." + key);
      }
    }

    const args = Array.isArray(raw.args) ? raw.args : [];
    args.forEach((arg, i) => {
      if (typeof arg === "string" && hasTokenShape(stripRefs(arg))) problems.push(where + ".args[" + i + "]");
    });
  }
  if (problems.length > 0) {
    throw new Error(
      "Invalid mcpServers config: plaintext secrets are not allowed (" + problems.join(", ") + "). " +
        "Store the value in the vault and reference it as ${secret:KEY}.",
    );
  }
}

/** Names (never values) of the env vars and headers that hold a literal credential. */
export function plaintextSecretFields(server: Record<string, unknown>): Array<{ field: "env" | "headers"; key: string }> {
  const out: Array<{ field: "env" | "headers"; key: string }> = [];
  const env = isRecord(server.env) ? server.env : {};
  for (const [key, value] of Object.entries(env)) {
    if (typeof value !== "string" || value.trim() === "" || isRefBackedValue(value)) continue;
    if (SECRET_ENV_NAME.test(key) || hasTokenShape(value)) out.push({ field: "env", key });
  }
  const headers = isRecord(server.headers) ? server.headers : {};
  for (const [key, value] of Object.entries(headers)) {
    if (typeof value !== "string" || value.trim() === "" || isRefBackedValue(value)) continue;
    if (SECRET_HEADER.test(key) || hasTokenShape(value)) out.push({ field: "headers", key });
  }
  return out;
}

/** True when a command-line argument carries something shaped like a credential. */
export function argHoldsSecret(arg: string): boolean {
  return hasTokenShape(stripRefs(arg));
}

/**
 * Converts the documented `.mcp.json` server shape (`type: "http"`, or no type
 * with a `command`) to this harness's config. Null = a transport we cannot run.
 */
export function normalizeExternalMcpServer(raw: unknown): Record<string, unknown> | null {
  if (!isRecord(raw)) return null;
  const type = raw.type;
  if (typeof raw.command === "string" && (type === undefined || type === "stdio")) {
    return { ...raw, type: "stdio" };
  }
  if (typeof raw.url === "string") {
    if (type === "http" || type === "streamable-http" || type === undefined) return { ...raw, type: "streamable-http" };
    if (type === "sse") return { ...raw, type: "sse" };
  }
  return null;
}

/** Parses and validates a settings.json `mcpServers` value. */
export function parseMcpServers(value: unknown): McpServersMap {
  if (value === undefined || value === null) return {};
  const result = McpServersMapSchema.safeParse(value);
  if (!result.success) {
    const issues = result.error.issues.slice(0, 4).map((i) => i.path.join(".") + ": " + i.message).join("; ");
    throw new Error("Invalid mcpServers config: " + issues);
  }
  assertNoPlaintextSecrets("mcpServers", result.data as unknown as Record<string, unknown>);
  return result.data;
}

const SECRET_REF = /\$\{\s*secret:([A-Za-z0-9_-]+)\s*\}/g;

export type SecretResolver = (key: string) => Promise<string | null>;

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

/**
 * Resolves every `${ secret:KEY }` occurrence in a config object against the
 * vault (auth.getSecret). Throws a clear error when a secret is missing so a
 * half-authorized server never starts silently.
 */
export async function resolveSecretRefs<T>(value: T, getSecret: SecretResolver): Promise<T> {
  const missing: string[] = [];
  // depth-first walk replacing every `${ secret:KEY }` occurrence with a
  // vault lookup (partial values keep surrounding text)
  const walks = async (v: unknown): Promise<unknown> => {
    if (typeof v === "string") {
      const refs = [...v.matchAll(SECRET_REF)].map((m) => m[1] ?? "");
      if (refs.length === 0) return v;
      const parts: string[] = [];
      let last = 0;
      for (const m of [...v.matchAll(SECRET_REF)]) {
        const start = m.index ?? 0;
        parts.push(v.slice(last, start));
        const key = m[1] ?? "";
        const secret = await getSecret(key);
        if (secret === null || secret === undefined) {
          missing.push(key);
          parts.push("");
        } else {
          parts.push(secret);
        }
        last = start + m[0].length;
      }
      parts.push(v.slice(last));
      return parts.join("");
    }
    if (Array.isArray(v)) return Promise.all(v.map(walks));
    if (isRecord(v)) {
      const out: Record<string, unknown> = {};
      for (const [k, sub] of Object.entries(v)) out[k] = await walks(sub);
      return out;
    }
    return v;
  };
  const resolved = (await walks(value)) as T;
  if (missing.length > 0) {
    throw new Error("MCP secret not available in vault: " + [...new Set(missing)].join(", "));
  }
  return resolved;
}
