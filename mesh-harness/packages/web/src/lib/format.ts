/** Compact number/date formatting shared by the rail, header and tool cards. */

export function formatTokens(n: number): string {
  if (!Number.isFinite(n) || n < 0) return "0";
  if (n < 1_000) return String(Math.round(n));
  if (n < 1_000_000) {
    const thousands = n / 1_000;
    return (thousands < 10 ? thousands.toFixed(1) : String(Math.round(thousands))) + "k";
  }
  return (n / 1_000_000).toFixed(1) + "M";
}

export function formatCost(usd: number | null | undefined): string {
  if (usd === null || usd === undefined || !Number.isFinite(usd)) return "—";
  if (usd === 0) return "$0";
  if (usd < 0.001) return "<$0.001";
  const digits = usd < 0.1 ? 3 : 2;
  return "$" + usd.toFixed(digits);
}

export function formatDuration(ms: number | undefined): string {
  if (ms === undefined || !Number.isFinite(ms) || ms < 0) return "";
  if (ms < 1_000) return Math.max(1, Math.round(ms)) + "ms";
  if (ms < 60_000) return (ms / 1_000).toFixed(1) + "s";
  const minutes = Math.floor(ms / 60_000);
  const seconds = Math.round((ms % 60_000) / 1_000);
  return minutes + "m " + String(seconds).padStart(2, "0") + "s";
}

export function formatClock(ts: number): string {
  return new Date(ts).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}

export function startOfDay(ts: number): number {
  const d = new Date(ts);
  d.setHours(0, 0, 0, 0);
  return d.getTime();
}

export function dayBucket(ts: number, now = Date.now()): "Today" | "Yesterday" | "Older" {
  const today = startOfDay(now);
  const day = startOfDay(ts);
  if (day >= today) return "Today";
  if (day >= today - 86_400_000) return "Yesterday";
  return "Older";
}

export function relativeTime(ts: number, now = Date.now()): string {
  const delta = Math.max(0, now - ts);
  if (delta < 45_000) return "just now";
  if (delta < 3_600_000) return Math.round(delta / 60_000) + "m ago";
  if (delta < 86_400_000) return Math.round(delta / 3_600_000) + "h ago";
  const days = Math.round(delta / 86_400_000);
  if (days < 7) return days + "d ago";
  return new Date(ts).toLocaleDateString([], { month: "short", day: "numeric" });
}

/** Strips the workspace prefix from an absolute path (spec 16 tool titles). */
export function displayPath(path: string, workspace: string | null | undefined): string {
  if (workspace !== null && workspace !== undefined && workspace.length > 0) {
    const normalizedRoot = workspace.replace(/\\/g, "/").replace(/\/+$/, "");
    const normalized = path.replace(/\\/g, "/");
    if (normalized.startsWith(normalizedRoot + "/")) return normalized.slice(normalizedRoot.length + 1);
    if (normalized === normalizedRoot) return ".";
  }
  return path.replace(/\\/g, "/");
}

export function basename(path: string): string {
  const normalized = path.replace(/\\/g, "/").replace(/\/+$/, "");
  const index = normalized.lastIndexOf("/");
  return index < 0 ? normalized : normalized.slice(index + 1);
}

export function percent(part: number, whole: number): number {
  if (whole <= 0) return 0;
  return Math.min(100, Math.round((part / whole) * 100));
}
