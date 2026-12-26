/**
 * WebFetch tool (master §7.2): fetches one HTTP(S) document, refuses private
 * networks (spec 15 §S8), follows at most three redirects (each re-validated),
 * enforces a 5 MB download cap and a hard timeout, then converts HTML to a
 * compact Markdown-ish text block.
 *
 * Deliberately dependency-free: the HTML reducer keeps the readable structure
 * (headings, list items, paragraphs, links, code) and drops scripts/styles.
 */
import { z } from "zod";
import { assertPublicUrl, SsrfError } from "../net/ssrf.js";
import { defineTool, errorOut, textOut } from "./registry.js";
import type { ToolOut } from "./registry.js";

const params = z.object({
  url: z.string().min(1),
  /** Truncate the extracted text (default 100k chars). */
  max_chars: z.number().int().min(1_000).max(400_000).optional(),
  timeout: z.number().int().min(1_000).max(60_000).optional(),
});

const MAX_BYTES = 5 * 1024 * 1024;
const MAX_REDIRECTS = 3;
const DEFAULT_TIMEOUT = 30_000;
const DEFAULT_MAX_CHARS = 100_000;
const USER_AGENT = "THE-VEL/0.1 (+local coding assistant)";

const TEXTUAL_TYPES = [
  "text/",
  "application/json",
  "application/xml",
  "application/xhtml+xml",
  "application/javascript",
  "application/ld+json",
  "application/rss+xml",
  "application/atom+xml",
];

function isTextual(contentType: string): boolean {
  const type = contentType.toLowerCase();
  return TEXTUAL_TYPES.some((prefix) => type.startsWith(prefix));
}

const ENTITIES: Record<string, string> = {
  amp: "&", lt: "<", gt: ">", quot: '"', apos: "'", nbsp: " ",
  mdash: "—", ndash: "–", hellip: "…", rsquo: "’", lsquo: "‘",
  ldquo: "“", rdquo: "”", copy: "©", reg: "®", trade: "™",
};

function decodeEntities(text: string): string {
  return text.replace(/&(#x?[0-9a-fA-F]+|[a-zA-Z]+);/g, (whole, body: string) => {
    if (body.startsWith("#x") || body.startsWith("#X")) {
      const code = Number.parseInt(body.slice(2), 16);
      return Number.isFinite(code) ? String.fromCodePoint(code) : whole;
    }
    if (body.startsWith("#")) {
      const code = Number.parseInt(body.slice(1), 10);
      return Number.isFinite(code) ? String.fromCodePoint(code) : whole;
    }
    return ENTITIES[body.toLowerCase()] ?? whole;
  });
}

/** Small, predictable HTML → text reducer (structure kept, styling dropped). */
export function htmlToText(html: string): string {
  let text = html
    .replace(/<!--[\s\S]*?-->/g, " ")
    .replace(/<(script|style|noscript|svg|template)\b[\s\S]*?<\/\1>/gi, " ")
    .replace(/<(nav|footer|aside)\b[\s\S]*?<\/\1>/gi, " ");
  text = text
    .replace(/<a\b[^>]*href=["']([^"']+)["'][^>]*>([\s\S]*?)<\/a>/gi, (_m, href: string, label: string) => {
      const clean = label.replace(/<[^>]+>/g, " ").replace(/\s+/g, " ").trim();
      return clean.length > 0 ? clean + " (" + href + ")" : href;
    })
    .replace(/<h([1-6])\b[^>]*>/gi, (_m, level: string) => "\n\n" + "#".repeat(Number(level)) + " ")
    .replace(/<\/(h[1-6])>/gi, "\n\n")
    .replace(/<li\b[^>]*>/gi, "\n- ")
    .replace(/<\/(p|div|section|article|tr|table|ul|ol|blockquote|pre)>/gi, "\n\n")
    .replace(/<br\s*\/?>/gi, "\n")
    .replace(/<(td|th)\b[^>]*>/gi, " | ")
    .replace(/<[^>]+>/g, "");
  return decodeEntities(text)
    .replace(/[ \t]+/g, " ")
    .replace(/ ?\n ?/g, "\n")
    .replace(/\n{3,}/g, "\n\n")
    .trim();
}

/** Reads at most `limit` bytes, aborting the stream once the cap is passed. */
async function readCapped(response: Response, limit: number): Promise<{ text: string; truncated: boolean }> {
  const declared = Number(response.headers.get("content-length") ?? "0");
  if (Number.isFinite(declared) && declared > limit) {
    throw new Error("response is " + declared + " bytes, over the " + limit + "-byte cap");
  }
  const body = response.body;
  if (body === null) return { text: "", truncated: false };
  const reader = body.getReader();
  const chunks: Uint8Array[] = [];
  let total = 0;
  let truncated = false;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    const chunk = value as Uint8Array;
    if (total + chunk.byteLength > limit) {
      chunks.push(chunk.subarray(0, Math.max(0, limit - total)));
      total = limit;
      truncated = true;
      await reader.cancel().catch(() => undefined);
      break;
    }
    chunks.push(chunk);
    total += chunk.byteLength;
  }
  const merged = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    merged.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return { text: new TextDecoder("utf-8").decode(merged), truncated };
}

export const webFetchTool = defineTool({
  name: "WebFetch",
  description:
    "Fetch an http(s) URL and return its readable text (HTML is reduced to Markdown-ish text). " +
    "Private, loopback and link-local addresses are refused; responses are capped at 5 MB and 30 s.",
  isReadOnly: true,
  parameters: params,
  async execute(args, ctx): Promise<ToolOut> {
    const a = params.parse(args) as { url: string; max_chars?: number; timeout?: number };
    const timeout = a.timeout ?? DEFAULT_TIMEOUT;
    const maxChars = a.max_chars ?? DEFAULT_MAX_CHARS;

    let current = a.url;
    let response: Response | null = null;
    for (let hop = 0; hop <= MAX_REDIRECTS; hop += 1) {
      // Validate BEFORE every request, including each redirect target.
      try {
        await assertPublicUrl(current);
      } catch (e) {
        return errorOut(e instanceof SsrfError ? "WebFetch blocked: " + e.message : "WebFetch failed: " + (e as Error).message);
      }
      const controller = new AbortController();
      const timer = setTimeout(() => controller.abort(), timeout);
      const onAbort = () => controller.abort();
      ctx.signal.addEventListener("abort", onAbort, { once: true });
      try {
        response = await fetch(current, {
          redirect: "manual",
          signal: controller.signal,
          headers: { "user-agent": USER_AGENT, accept: "text/html,application/json,text/plain;q=0.9,*/*;q=0.5" },
        });
      } catch (e) {
        if (controller.signal.aborted) {
          return errorOut(
            ctx.signal.aborted
              ? "WebFetch aborted"
              : "WebFetch timed out after " + timeout + " ms (" + current + ")",
          );
        }
        return errorOut("WebFetch request failed: " + (e as Error).message);
      } finally {
        clearTimeout(timer);
        ctx.signal.removeEventListener("abort", onAbort);
      }

      const status = response.status;
      if (status >= 300 && status < 400) {
        const location = response.headers.get("location");
        await response.body?.cancel().catch(() => undefined);
        if (location === null) return errorOut("WebFetch: redirect without a Location header (" + status + ")");
        current = new URL(location, current).toString();
        continue;
      }
      break;
    }

    if (response === null) return errorOut("WebFetch: no response");
    if (response.status >= 300 && response.status < 400) {
      await response.body?.cancel().catch(() => undefined);
      return errorOut("WebFetch: too many redirects (max " + MAX_REDIRECTS + ")");
    }
    if (!response.ok) {
      await response.body?.cancel().catch(() => undefined);
      return errorOut("WebFetch: HTTP " + response.status + " " + response.statusText + " for " + current);
    }

    const contentType = response.headers.get("content-type") ?? "text/plain";
    if (!isTextual(contentType)) {
      await response.body?.cancel().catch(() => undefined);
      return errorOut(
        "WebFetch: refusing non-text content (" + contentType + "). " +
          "Only text, HTML, JSON and XML documents are supported.",
      );
    }

    let body: { text: string; truncated: boolean };
    try {
      body = await readCapped(response, MAX_BYTES);
    } catch (e) {
      return errorOut("WebFetch: " + (e as Error).message);
    }

    const isHtml = contentType.toLowerCase().includes("html") || /^\s*<(!doctype|html)\b/i.test(body.text);
    const extracted = isHtml ? htmlToText(body.text) : body.text.trim();
    const clipped = extracted.length > maxChars ? extracted.slice(0, maxChars) : extracted;
    const header = "Fetched " + current + " (" + contentType + ", " + body.text.length + " bytes)";
    const notes: string[] = [];
    if (body.truncated) notes.push("body truncated at the " + MAX_BYTES + "-byte cap");
    if (extracted.length > maxChars) notes.push("text truncated at " + maxChars + " chars");
    return textOut(header + (notes.length > 0 ? " [" + notes.join("; ") + "]" : "") + "\n\n" + clipped);
  },
});
