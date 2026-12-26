/**
 * Request security (spec 15 §S7 / spec 14): DNS-rebinding and CSRF defense for
 * a loopback-first server, plus optional bearer-token mode when the operator
 * binds a non-loopback address.
 *
 * Rules:
 * - `Host` must be loopback whenever the socket is loopback-bound.
 * - `Origin`, when present, must be loopback or explicitly allowlisted.
 * - When a token is configured, every `/api/*` route except `/api/health`
 *   requires `Authorization: Bearer <token>` (compared in constant time).
 * - `OPTIONS` preflights are exempt from the token check (they carry no body).
 * - Repeated token failures from one address are rate-limited.
 */
import crypto from "node:crypto";
import type { FastifyReply, FastifyRequest } from "fastify";
import { forbidden, unauthorized } from "../errors.js";

export interface AuthConfig {
  /** Bearer token; required whenever the server binds a non-loopback host. */
  token?: string;
  /** Extra allowed origins, e.g. a Vite dev server on another port. */
  allowedOrigins?: string[];
  /** True when the socket is bound to 127.0.0.1 / ::1. */
  loopbackOnly?: boolean;
  /** Max failed token attempts per address inside the window. */
  maxFailures?: number;
  /** Failure window in ms. */
  windowMs?: number;
  /** Injectable clock for tests. */
  now?: () => number;
}

// Wildcard binds (0.0.0.0 / ::) are deliberately excluded: they expose the
// socket on every interface and therefore must go through token auth.
const LOOPBACK_HOSTS = new Set(["127.0.0.1", "localhost", "[::1]", "::1"]);

/** True when the bind host (or a Host header) addresses this machine only. */
export function isLoopbackAddress(host: string | undefined): boolean {
  if (host === undefined || host.length === 0) return true;
  return LOOPBACK_HOSTS.has(hostnameOf(host)) || LOOPBACK_HOSTS.has(host.trim().toLowerCase());
}

function hostnameOf(hostHeader: string): string {
  const trimmed = hostHeader.trim().toLowerCase();
  if (trimmed.startsWith("[")) {
    const end = trimmed.indexOf("]");
    return end >= 0 ? trimmed.slice(0, end + 1) : trimmed;
  }
  const colon = trimmed.lastIndexOf(":");
  return colon > 0 && /^\d+$/.test(trimmed.slice(colon + 1)) ? trimmed.slice(0, colon) : trimmed;
}

function isLoopbackHost(hostHeader: string | undefined): boolean {
  if (hostHeader === undefined) return true; // HTTP/1.1 always sends Host; tolerate tests.
  return LOOPBACK_HOSTS.has(hostnameOf(hostHeader));
}

function isLoopbackOrigin(origin: string): boolean {
  try {
    const url = new URL(origin);
    return LOOPBACK_HOSTS.has(url.hostname.toLowerCase()) || url.hostname === "[::1]";
  } catch {
    return false;
  }
}

function constantTimeEqual(left: string, right: string): boolean {
  // Hash first: timingSafeEqual requires equal lengths.
  const a = crypto.createHash("sha256").update(left, "utf8").digest();
  const b = crypto.createHash("sha256").update(right, "utf8").digest();
  return crypto.timingSafeEqual(a, b) && left.length === right.length;
}

interface FailureRecord {
  count: number;
  resetAt: number;
}

export class AuthGuard {
  private readonly token: string | undefined;
  private readonly allowedOrigins: Set<string>;
  private readonly loopbackOnly: boolean;
  private readonly maxFailures: number;
  private readonly windowMs: number;
  private readonly now: () => number;
  private readonly failures = new Map<string, FailureRecord>();

  constructor(config: AuthConfig = {}) {
    this.token = config.token;
    this.allowedOrigins = new Set(config.allowedOrigins ?? []);
    this.loopbackOnly = config.loopbackOnly ?? true;
    this.maxFailures = config.maxFailures ?? 10;
    this.windowMs = config.windowMs ?? 60_000;
    this.now = config.now ?? Date.now;
    if (this.token === undefined && !this.loopbackOnly) {
      throw new Error("Refusing to bind non-loopback without an auth token");
    }
  }

  /** Fastify `onRequest` hook. Throws `ApiError`s; the error handler renders them. */
  readonly hook = async (request: FastifyRequest, _reply: FastifyReply): Promise<void> => {
    const host = request.headers.host;
    const origin = request.headers.origin;

    if (this.loopbackOnly && !isLoopbackHost(host)) {
      throw forbidden(`Host ${host ?? "(none)"} is not a loopback address`);
    }
    if (origin !== undefined) {
      if (!isLoopbackOrigin(origin) && !this.allowedOrigins.has(origin)) {
        throw forbidden(`Origin ${origin} is not allowed`);
      }
    }

    if (this.token === undefined) return;
    if (request.method === "OPTIONS") return;
    if (request.url === "/api/health" || request.url.startsWith("/api/health?")) return;
    // A service redirects the browser here, which can't carry the token. The one-time
    // `state` value proves the sign-in was started from this app.
    if (request.url.startsWith("/api/mcp/oauth/callback?")) return;

    const ip = request.ip ?? "unknown";
    this.assertNotLocked(ip);

    const header = request.headers.authorization;
    const provided = header !== undefined && header.startsWith("Bearer ") ? header.slice(7) : null;
    if (provided === null) {
      this.recordFailure(ip);
      throw unauthorized("Missing bearer token");
    }
    if (!constantTimeEqual(provided, this.token)) {
      this.recordFailure(ip);
      throw unauthorized("Invalid bearer token");
    }
    this.failures.delete(ip);
  };

  private assertNotLocked(ip: string): void {
    const record = this.failures.get(ip);
    if (record === undefined) return;
    if (record.resetAt <= this.now()) {
      this.failures.delete(ip);
      return;
    }
    if (record.count >= this.maxFailures) {
      const retryAfterMs = record.resetAt - this.now();
      throw unauthorized(`Too many failed authentication attempts; retry in ${Math.ceil(retryAfterMs / 1000)}s`);
    }
  }

  private recordFailure(ip: string): void {
    const now = this.now();
    const record = this.failures.get(ip);
    if (record === undefined || record.resetAt <= now) {
      this.failures.set(ip, { count: 1, resetAt: now + this.windowMs });
      return;
    }
    record.count += 1;
  }
}

/** Convenience factory kept for call sites that only need the hook. */
export function createAuthHook(config: AuthConfig = {}): (request: FastifyRequest, reply: FastifyReply) => Promise<void> {
  return new AuthGuard(config).hook;
}
