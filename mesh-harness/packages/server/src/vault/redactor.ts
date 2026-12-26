/**
 * Global redactor (spec 15 §S3): scrubs known secret values and common token
 * shapes from logs, SSE payloads, error responses and persisted error columns.
 */
import crypto from "node:crypto";

const SECRET_PATTERNS: RegExp[] = [
  /sk-ant-[A-Za-z0-9_-]{20,}/g, // Anthropic
  /sk-(?:proj-)?[A-Za-z0-9_-]{20,}/g, // OpenAI-style
  /AIza[A-Za-z0-9_-]{20,}/g, // Google API keys
  /Bearer\s+[A-Za-z0-9._~+/=-]{16,}/gi, // Authorization headers
  /gh[pousr]_[A-Za-z0-9]{30,}/g, // GitHub tokens
  /glpat-[A-Za-z0-9_-]{16,}/g, // GitLab tokens
  /xox[baprs]-[A-Za-z0-9-]{10,}/g, // Slack tokens
];

const MAX_DEPTH = 12;

export class Redactor {
  private readonly known = new Set<string>();
  private sorted: string[] = [];

  /** Registers an exact secret value (>= 8 chars) for literal scrubbing. */
  addSecret(secret: string): void {
    if (typeof secret === "string" && secret.length >= 8 && !this.known.has(secret)) {
      this.known.add(secret);
      this.sorted = [...this.known].sort((a, b) => b.length - a.length);
    }
  }

  addSecrets(secrets: Iterable<string>): void {
    for (const s of secrets) this.addSecret(s);
  }

  /** Removes a secret from the exact-match set (vault delete). */
  removeSecret(secret: string): void {
    if (this.known.delete(secret)) {
      this.sorted = [...this.known].sort((a, b) => b.length - a.length);
    }
  }

  redact(text: string): string {
    if (typeof text !== "string" || text.length === 0) return text;
    let out = text;
    for (const secret of this.sorted) {
      if (out.includes(secret)) out = out.split(secret).join("[REDACTED]");
    }
    for (const re of SECRET_PATTERNS) out = out.replace(re, "[REDACTED]");
    return out;
  }

  redactObject<T>(value: T, depth = 0): T {
    if (value === null || value === undefined) return value;
    if (typeof value === "string") return this.redact(value) as unknown as T;
    if (depth >= MAX_DEPTH) return value;
    if (Array.isArray(value)) return value.map((v) => this.redactObject(v, depth + 1)) as unknown as T;
    if (typeof value === "object") {
      const out: Record<string, unknown> = {};
      for (const [k, v] of Object.entries(value as Record<string, unknown>)) {
        out[k] = this.redactObject(v, depth + 1);
      }
      return out as unknown as T;
    }
    return value;
  }

  /** Returns a scrubbed message string for API error bodies. */
  scrubError(err: unknown): string {
    const message = err instanceof Error ? err.message : String(err);
    return this.redact(message);
  }
}

/** Process-wide redactor; server writes register secrets as they are stored/read. */
export const globalRedactor = new Redactor();

/** Stable non-secret fingerprint (audit/debug only). */
export function secretFingerprint(secret: string): string {
  return crypto.createHash("sha256").update(secret).digest("hex").slice(0, 16);
}
