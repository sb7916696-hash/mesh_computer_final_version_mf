/**
 * Static UI serving (Phase 9).
 *
 * In production the server and the built React UI share an origin:
 * `packages/web/dist` is mounted at `/` and unknown, extension-less GET paths
 * fall back to `index.html` so the client router can take over.
 *
 * Rules:
 * - `/api/*` is never served from disk; unknown API paths keep the JSON 404.
 * - Path traversal (`..`, encoded `%2e%2e`) and dotfiles are rejected.
 * - Files outside the UI root are unreachable even via symlinks (realpath).
 * - Hashed `/assets/*` are immutable; `index.html` is `no-store` so a rebuild
 *   is picked up on the next reload.
 * - Every response carries a restrictive CSP and other hardening headers.
 */
import fs from "node:fs";
import { promises as fsp } from "node:fs";
import path from "node:path";
import type { FastifyInstance, FastifyReply, FastifyRequest } from "fastify";

const MIME_TYPES: Record<string, string> = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".mjs": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".map": "application/json; charset=utf-8",
  ".txt": "text/plain; charset=utf-8",
  ".md": "text/markdown; charset=utf-8",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".gif": "image/gif",
  ".webp": "image/webp",
  ".avif": "image/avif",
  ".ico": "image/x-icon",
  ".woff": "font/woff",
  ".woff2": "font/woff2",
  ".ttf": "font/ttf",
  ".otf": "font/otf",
  ".wasm": "application/wasm",
  ".webmanifest": "application/manifest+json",
};

/**
 * The UI is a local app: no remote origins, no inline scripts, no eval. Inline
 * styles are allowed because React sets `style` attributes for layout; fonts
 * and images may be data/blob URLs produced by the bundler.
 */
// Chromium rejects IPv6 literals in CSP sources (with or without a port), so
// loopback is covered by 127.0.0.1 and localhost; listing `[::1]` only adds a
// console error and no permission.
const CONTENT_SECURITY_POLICY = [
  "default-src 'self'",
  "script-src 'self'",
  "style-src 'self' 'unsafe-inline'",
  "img-src 'self' data: blob:",
  "font-src 'self' data:",
  "connect-src 'self' http://127.0.0.1:* http://localhost:* ws://127.0.0.1:* ws://localhost:*",
  "object-src 'none'",
  "base-uri 'none'",
  "form-action 'self'",
  "frame-ancestors 'none'",
].join("; ");

export interface StaticUiOptions {
  /** Absolute or relative path to the built UI directory. */
  root: string;
  /** Serve `index.html` for extension-less unknown paths (default true). */
  spaFallback?: boolean;
}

interface ResolvedFile {
  path: string;
  /** True when this is the SPA fallback document. */
  index: boolean;
}

/** Applies the hardening headers shared by every static response. */
export function applyStaticSecurityHeaders(reply: FastifyReply): void {
  void reply
    .header("Content-Security-Policy", CONTENT_SECURITY_POLICY)
    .header("X-Content-Type-Options", "nosniff")
    .header("X-Frame-Options", "DENY")
    .header("Referrer-Policy", "no-referrer")
    .header("Cross-Origin-Opener-Policy", "same-origin")
    .header("Cross-Origin-Resource-Policy", "same-origin");
}

function contentTypeFor(filePath: string): string {
  return MIME_TYPES[path.extname(filePath).toLowerCase()] ?? "application/octet-stream";
}

/**
 * Maps a request pathname to a file under `root`.
 *
 * Returns `null` when the request must 404 (traversal, dotfile, missing asset,
 * or an `/api` path). Unknown extension-less paths resolve to `index.html`
 * when `spaFallback` is enabled.
 */
export function resolveStaticFile(
  root: string,
  requestPath: string,
  spaFallback = true,
): ResolvedFile | null {
  let decoded: string;
  try {
    decoded = decodeURIComponent(requestPath);
  } catch {
    return null; // malformed percent-encoding
  }
  if (decoded.includes("\0")) return null;

  // Normalize Windows separators so `..\` cannot slip past the posix check.
  const posix = decoded.replace(/\\/g, "/");
  if (posix === "/api" || posix.startsWith("/api/")) return null;

  const normalized = path.posix.normalize(posix);
  if (normalized.includes("..")) return null;
  if (normalized.split("/").some((segment) => segment.startsWith(".") && segment !== ".")) {
    return null; // dotfiles such as .env, .git, .DS_Store
  }

  const absoluteRoot = path.resolve(root);
  const indexFile = path.join(absoluteRoot, "index.html");
  const candidate = path.resolve(absoluteRoot, "." + normalized);

  if (!isInside(absoluteRoot, candidate)) return null;

  const exists = fs.existsSync(candidate) && fs.statSync(candidate).isFile();
  if (exists) {
    if (!isRealPathInside(absoluteRoot, candidate)) return null;
    return { path: candidate, index: candidate === indexFile };
  }

  // Missing hashed asset: 404, never the SPA shell (a JS request must not
  // receive HTML — that produces confusing MIME errors instead of a clean fail).
  if (path.extname(normalized) !== "") return null;
  if (!spaFallback || !fs.existsSync(indexFile)) return null;
  if (!isRealPathInside(absoluteRoot, indexFile)) return null;
  return { path: indexFile, index: true };
}

function isInside(root: string, candidate: string): boolean {
  const relative = path.relative(root, candidate);
  return relative === "" || (!relative.startsWith("..") && !path.isAbsolute(relative));
}

/** Blocks symlinks that point outside the UI root. */
function isRealPathInside(root: string, candidate: string): boolean {
  try {
    const realRoot = fs.realpathSync(root);
    const realCandidate = fs.realpathSync(candidate);
    return isInside(realRoot, realCandidate);
  } catch {
    return false;
  }
}

/**
 * Builds the request handler. Exported so tests can drive it without a full
 * server, but normal code calls `registerStaticUi`.
 */
export function createStaticHandler(
  options: StaticUiOptions,
): (request: FastifyRequest, reply: FastifyReply) => Promise<void> {
  const root = path.resolve(options.root);
  const spaFallback = options.spaFallback ?? true;

  return async (request, reply) => {
    const pathname = (request.url.split("?")[0] ?? "/") || "/";
    const resolved = resolveStaticFile(root, pathname, spaFallback);
    if (resolved === null) {
      const body = {
        error: { code: "not_found", message: `No route for ${request.method} ${pathname}` },
      };
      void reply.code(404).type("application/json; charset=utf-8").send(body);
      return;
    }

    let data: Buffer;
    try {
      data = await fsp.readFile(resolved.path);
    } catch {
      void reply.code(404).type("application/json; charset=utf-8").send({
        error: { code: "not_found", message: `No route for ${request.method} ${pathname}` },
      });
      return;
    }

    applyStaticSecurityHeaders(reply);
    void reply
      .code(200)
      .type(contentTypeFor(resolved.path))
      .header("Content-Length", String(data.byteLength))
      .header(
        "Cache-Control",
        resolved.index || pathname === "/" ? "no-store" : "public, max-age=31536000, immutable",
      )
      .send(data);
  };
}

/**
 * Registers the UI catch-all. Call after API routes: Fastify prefers static
 * routes over wildcards, so `/api/*` handlers keep priority.
 */
export function registerStaticUi(app: FastifyInstance, options: StaticUiOptions | string): void {
  const opts = typeof options === "string" ? { root: options } : options;
  const root = path.resolve(opts.root);
  const indexFile = path.join(root, "index.html");
  if (!fs.existsSync(indexFile)) {
    throw new Error(`UI directory has no index.html: ${indexFile}`);
  }
  const handler = createStaticHandler({ ...opts, root });
  app.get("/*", handler);
}
