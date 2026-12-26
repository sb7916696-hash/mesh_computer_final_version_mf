/**
 * SSRF guard (spec 15 §S8 / master §7.2 WebFetch).
 *
 * A URL is only fetchable when it is plain HTTP(S) and EVERY address the host
 * resolves to is public unicast. The check runs on the literal host first
 * (rejecting dotted IPv4, IPv6, decimal/octal IPv4 spellings and IPv4-mapped
 * IPv6), then on the DNS answer, so a record pointing at `127.0.0.1` or
 * `169.254.169.254` is refused just like the literal would be.
 *
 * Redirects are re-validated one hop at a time by the caller, so an open
 * redirect cannot smuggle a private address in after the first check.
 */
import dns from "node:dns";
import net from "node:net";

export class SsrfError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "SsrfError";
  }
}

/** IPv4 ranges that must never be reachable from a tool call. */
const BLOCKED_V4: Array<{ cidr: string; bits: number; label: string }> = [
  { cidr: "0.0.0.0", bits: 8, label: "this network" },
  { cidr: "10.0.0.0", bits: 8, label: "private (RFC1918)" },
  { cidr: "100.64.0.0", bits: 10, label: "carrier-grade NAT" },
  { cidr: "127.0.0.0", bits: 8, label: "loopback" },
  { cidr: "169.254.0.0", bits: 16, label: "link-local" },
  { cidr: "172.16.0.0", bits: 12, label: "private (RFC1918)" },
  { cidr: "192.0.0.0", bits: 24, label: "IETF protocol assignments" },
  { cidr: "192.0.2.0", bits: 24, label: "documentation" },
  { cidr: "192.168.0.0", bits: 16, label: "private (RFC1918)" },
  { cidr: "198.18.0.0", bits: 15, label: "benchmarking" },
  { cidr: "198.51.100.0", bits: 24, label: "documentation" },
  { cidr: "203.0.113.0", bits: 24, label: "documentation" },
  { cidr: "224.0.0.0", bits: 4, label: "multicast" },
  { cidr: "240.0.0.0", bits: 4, label: "reserved" },
];

function v4ToInt(ip: string): number {
  const parts = ip.split(".").map((p) => Number.parseInt(p, 10));
  return ((parts[0] ?? 0) << 24 | (parts[1] ?? 0) << 16 | (parts[2] ?? 0) << 8 | (parts[3] ?? 0)) >>> 0;
}

function inCidr(ip: string, cidr: string, bits: number): boolean {
  const mask = bits === 0 ? 0 : (0xffffffff << (32 - bits)) >>> 0;
  return (v4ToInt(ip) & mask) === (v4ToInt(cidr) & mask);
}

/** Expands an IPv6 literal into its 8 16-bit groups (no zone id). */
function expandV6(ip: string): number[] | null {
  let text = ip.replace(/^\[|\]$/g, "").toLowerCase();
  const zone = text.indexOf("%");
  if (zone >= 0) text = text.slice(0, zone);
  if (!net.isIPv6(text)) return null;
  const halves = text.split("::");
  const head = halves[0] === "" ? [] : halves[0]!.split(":");
  const tail = halves.length > 1 && halves[1] !== "" ? halves[1]!.split(":") : [];
  const missing = 8 - head.length - tail.length;
  const groups = [...head, ...Array<string>(halves.length > 1 ? missing : 0).fill("0"), ...tail];
  return groups.map((g) => Number.parseInt(g === "" ? "0" : g, 16));
}

/** True when the address is not publicly routable unicast. */
export function isBlockedAddress(address: string): boolean {
  const bare = address.replace(/^\[|\]$/g, "");
  if (net.isIPv4(bare)) {
    return BLOCKED_V4.some((r) => inCidr(bare, r.cidr, r.bits));
  }
  const v6 = expandV6(bare);
  if (v6 === null) return true; // unparseable → refuse
  // IPv4-mapped (::ffff:a.b.c.d) and IPv4-compatible (::a.b.c.d) forms.
  const firstFiveZero = v6.slice(0, 5).every((g) => g === 0);
  if (firstFiveZero && (v6[5] === 0xffff || v6[5] === 0)) {
    const v4 = [v6[6]! >> 8, v6[6]! & 0xff, v6[7]! >> 8, v6[7]! & 0xff].join(".");
    if (net.isIPv4(v4)) return isBlockedAddress(v4);
  }
  if (v6.every((g) => g === 0)) return true; // ::
  if (v6.slice(0, 7).every((g) => g === 0) && v6[7] === 1) return true; // ::1
  if ((v6[0]! & 0xfe00) === 0xfc00) return true; // fc00::/7 unique-local
  if ((v6[0]! & 0xffc0) === 0xfe80) return true; // fe80::/10 link-local
  if ((v6[0]! & 0xff00) === 0xff00) return true; // ff00::/8 multicast
  if (v6[0] === 0x2001 && v6[1] === 0x0db8) return true; // 2001:db8::/32 documentation
  return false;
}

/** Hostnames that never need DNS (and must be refused outright). */
const BLOCKED_HOSTNAMES = new Set([
  "localhost",
  "localhost.localdomain",
  "ip6-localhost",
  "ip6-loopback",
  "metadata",
  "metadata.google.internal",
]);

export type Lookup = (hostname: string) => Promise<string[]>;

const defaultLookup: Lookup = async (hostname) => {
  const records = await dns.promises.lookup(hostname, { all: true, verbatim: true });
  return records.map((r) => r.address);
};

export interface UrlCheck {
  url: URL;
  addresses: string[];
}

export interface UrlGuardOptions {
  /** DNS resolver override (tests). */
  lookup?: Lookup;
  /** Extra hostnames the user explicitly allowlisted (still IPv4/6-checked). */
  allowHosts?: string[];
}

/**
 * Validates a URL for outbound fetching. Throws `SsrfError` with a message that
 * is safe to show the model (it never includes resolved private addresses).
 */
export async function assertPublicUrl(raw: string, opts: UrlGuardOptions = {}): Promise<UrlCheck> {
  let url: URL;
  try {
    url = new URL(raw);
  } catch {
    throw new SsrfError("Invalid URL: " + raw);
  }
  if (url.protocol !== "http:" && url.protocol !== "https:") {
    throw new SsrfError("Only http and https URLs can be fetched (got " + url.protocol + ")");
  }
  if (url.username !== "" || url.password !== "") {
    throw new SsrfError("URLs with embedded credentials are refused");
  }
  const host = url.hostname.toLowerCase().replace(/^\[|\]$/g, "").replace(/\.$/, "");
  if (host === "") throw new SsrfError("URL has no hostname");
  const allowHosts = new Set((opts.allowHosts ?? []).map((h) => h.toLowerCase()));
  if (!allowHosts.has(host)) {
    if (BLOCKED_HOSTNAMES.has(host) || host.endsWith(".localhost") || host.endsWith(".internal")) {
      throw new SsrfError("Refusing to fetch a local/loopback hostname: " + host);
    }
  }

  // Literal IP: no DNS involved.
  if (net.isIP(host) !== 0) {
    if (isBlockedAddress(host)) {
      throw new SsrfError("Refusing to fetch a private, loopback or link-local address: " + host);
    }
    return { url, addresses: [host] };
  }

  const lookup = opts.lookup ?? defaultLookup;
  let addresses: string[];
  try {
    addresses = await lookup(host);
  } catch {
    throw new SsrfError("DNS lookup failed for " + host);
  }
  if (addresses.length === 0) throw new SsrfError("DNS returned no addresses for " + host);
  for (const address of addresses) {
    if (isBlockedAddress(address)) {
      throw new SsrfError("Refusing to fetch " + host + ": it resolves to a private, loopback or link-local address");
    }
  }
  return { url, addresses };
}

/** Human-readable label for a blocked range (diagnostics only). */
export function blockedRangeLabel(address: string): string | null {
  const bare = address.replace(/^\[|\]$/g, "");
  if (!net.isIPv4(bare)) return isBlockedAddress(bare) ? "non-public" : null;
  const match = BLOCKED_V4.find((r) => inCidr(bare, r.cidr, r.bits));
  return match?.label ?? null;
}
