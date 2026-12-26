/**
 * The address bar's decision: what did the user type?
 *
 *   a full address            https://example.com/x      -> that page
 *   a domain (or host:port)   example.com, localhost:3000 -> HTTPS (HTTP for localhost and IP addresses)
 *   anything else             github, Google AI research  -> a DuckDuckGo search in the full browsing area
 *
 * The result always goes through `checkBrowserUrl`, so non-web schemes and cloud-metadata hosts stay refused. Search results are
 * the normal DuckDuckGo page opened as a top-level page: no iframe, no undocumented endpoint, no scraping.
 */
import { checkBrowserUrl } from "./controller.js";

export type OmniboxKind = "url" | "domain" | "search";
export interface OmniboxResult {
  kind: OmniboxKind;
  /** The address to open (already checked). */
  url: string;
  /** For a search, the text that was searched. */
  query?: string;
}

const SEARCH_BASE = "https://duckduckgo.com/";
/** `scheme:` that is not `host:port`. */
const SCHEME = /^[a-z][a-z0-9+.-]*:(?!\d)/i;
const IPV4 = /^\d{1,3}(?:\.\d{1,3}){3}$/;
/** A name that ends like a file ("notes.txt", "main.py") is far more likely a file than a website. */
const FILE_LIKE = new Set(["txt", "md", "json", "js", "ts", "tsx", "jsx", "py", "rb", "go", "rs", "java", "c", "h", "cpp", "css", "html", "htm", "xml", "yml", "yaml", "toml", "lock", "log", "csv", "sql", "exe", "dll", "zip", "tar", "gz", "png", "jpg", "jpeg", "gif", "svg", "pdf", "doc", "docx", "sh", "bat", "ps1", "env", "ini", "cfg", "conf"]);

export function searchUrl(query: string): string {
  const url = new URL(SEARCH_BASE);
  url.searchParams.set("q", query);
  return url.toString();
}

function hostParts(text: string): { host: string; rest: string } | null {
  // [ipv6]:port/path, host:port/path, host/path
  const match = /^(\[[0-9a-f:.]+\]|[^\s/?#:]+)(?::(\d{1,5}))?([/?#].*)?$/i.exec(text);
  if (match === null) return null;
  return { host: match[1] ?? "", rest: text.slice((match[1] ?? "").length) };
}

function looksLikeDomain(host: string): boolean {
  if (host === "localhost" || host.startsWith("[") || IPV4.test(host)) return true;
  const labels = host.toLowerCase().split(".");
  if (labels.length < 2) return false;
  if (!labels.every((label) => /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(label))) return false;
  const tld = labels[labels.length - 1] ?? "";
  return /^[a-z]{2,24}$/.test(tld) && !FILE_LIKE.has(tld);
}

export function resolveOmnibox(raw: string): OmniboxResult {
  const text = raw.trim();
  if (text === "") throw new Error("Type a web address or something to search for");
  if (SCHEME.test(text)) return { kind: "url", url: checkBrowserUrl(text) }; // refuses non-web schemes
  if (!/\s/.test(text)) {
    const parts = hostParts(text);
    if (parts !== null && looksLikeDomain(parts.host)) {
      const local = parts.host === "localhost" || parts.host.startsWith("[") || IPV4.test(parts.host);
      return { kind: "domain", url: checkBrowserUrl((local ? "http://" : "https://") + text) };
    }
  }
  return { kind: "search", url: checkBrowserUrl(searchUrl(text)), query: text };
}
