/**
 * Line diffing for tool cards and permission banners (spec 16 §Tool card UX).
 *
 * `Edit` only carries the replaced fragment, and `Write` carries the new file,
 * so diffs are computed from the tool input rather than from patch text. The
 * renderer consumes `DiffRow[]` — a union of hunk headers and +/-/context rows
 * with old/new line numbers — so the same component serves both cases.
 */

export type DiffRowType = "add" | "del" | "ctx" | "hunk";

export interface DiffRow {
  type: DiffRowType;
  text: string;
  oldNo: number | null;
  newNo: number | null;
}

export interface DiffResult {
  rows: DiffRow[];
  added: number;
  removed: number;
}

const MAX_LCS_CELLS = 1_000_000;

export function splitLines(text: string): string[] {
  const normalized = text.replace(/\r\n/g, "\n").replace(/\r/g, "\n");
  if (normalized === "") return [];
  const lines = normalized.split("\n");
  if (lines.length > 0 && lines[lines.length - 1] === "") lines.pop();
  return lines;
}

export function diffText(before: string, after: string): DiffResult {
  const a = splitLines(before);
  const b = splitLines(after);

  let start = 0;
  while (start < a.length && start < b.length && a[start] === b[start]) start += 1;
  let endA = a.length;
  let endB = b.length;
  while (endA > start && endB > start && a[endA - 1] === b[endB - 1]) {
    endA -= 1;
    endB -= 1;
  }

  const rows: DiffRow[] = [];
  let added = 0;
  let removed = 0;

  for (let k = 0; k < start; k += 1) {
    rows.push({ type: "ctx", text: a[k] ?? "", oldNo: k + 1, newNo: k + 1 });
  }

  const midA = a.slice(start, endA);
  const midB = b.slice(start, endB);
  const middle = diffMiddle(midA, midB);
  let oldNo = start + 1;
  let newNo = start + 1;
  for (const entry of middle) {
    if (entry.type === "del") {
      rows.push({ type: "del", text: entry.text, oldNo, newNo: null });
      oldNo += 1;
      removed += 1;
    } else if (entry.type === "add") {
      rows.push({ type: "add", text: entry.text, oldNo: null, newNo });
      newNo += 1;
      added += 1;
    } else {
      rows.push({ type: "ctx", text: entry.text, oldNo, newNo });
      oldNo += 1;
      newNo += 1;
    }
  }

  const suffix = a.length - endA;
  for (let k = 0; k < suffix; k += 1) {
    rows.push({
      type: "ctx",
      text: a[endA + k] ?? "",
      oldNo: endA + k + 1,
      newNo: endB + k + 1,
    });
  }

  if (added === 0 && removed === 0) return { rows: [], added: 0, removed: 0 };

  const hunk: DiffRow = {
    type: "hunk",
    text: "@@ -" + (a.length === 0 ? "0,0" : "1," + a.length) + " +" + (b.length === 0 ? "0,0" : "1," + b.length) + " @@",
    oldNo: null,
    newNo: null,
  };
  return { rows: [hunk, ...rows], added, removed };
}

interface MiddleEntry {
  type: "ctx" | "add" | "del";
  text: string;
}

function diffMiddle(a: string[], b: string[]): MiddleEntry[] {
  if (a.length === 0 && b.length === 0) return [];
  if (a.length === 0) return b.map((text): MiddleEntry => ({ type: "add", text }));
  if (b.length === 0) return a.map((text): MiddleEntry => ({ type: "del", text }));

  if (a.length * b.length > MAX_LCS_CELLS) {
    // Pathological input (minified bundle): show a whole-block replacement.
    return [
      ...a.map((text): MiddleEntry => ({ type: "del", text })),
      ...b.map((text): MiddleEntry => ({ type: "add", text })),
    ];
  }

  const width = b.length + 1;
  const table = new Uint32Array((a.length + 1) * width);
  for (let i = a.length - 1; i >= 0; i -= 1) {
    for (let j = b.length - 1; j >= 0; j -= 1) {
      table[i * width + j] = a[i] === b[j]
        ? (table[(i + 1) * width + (j + 1)] ?? 0) + 1
        : Math.max(table[(i + 1) * width + j] ?? 0, table[i * width + (j + 1)] ?? 0);
    }
  }

  const out: MiddleEntry[] = [];
  let i = 0;
  let j = 0;
  while (i < a.length && j < b.length) {
    if (a[i] === b[j]) {
      out.push({ type: "ctx", text: a[i] ?? "" });
      i += 1;
      j += 1;
    } else if ((table[(i + 1) * width + j] ?? 0) >= (table[i * width + (j + 1)] ?? 0)) {
      out.push({ type: "del", text: a[i] ?? "" });
      i += 1;
    } else {
      out.push({ type: "add", text: b[j] ?? "" });
      j += 1;
    }
  }
  while (i < a.length) {
    out.push({ type: "del", text: a[i] ?? "" });
    i += 1;
  }
  while (j < b.length) {
    out.push({ type: "add", text: b[j] ?? "" });
    j += 1;
  }
  return out;
}

function str(value: unknown): string {
  return typeof value === "string" ? value : "";
}

/** Diff preview for `Edit` / `Write` inputs; null for other tools. */
export function diffFromToolInput(toolName: string, input: unknown): DiffResult | null {
  if (input === null || typeof input !== "object") return null;
  const record = input as Record<string, unknown>;
  if (toolName === "Edit") {
    return diffText(str(record.old_string), str(record.new_string));
  }
  if (toolName === "Write") {
    return diffText("", str(record.content));
  }
  if (toolName === "MultiEdit" && Array.isArray(record.edits)) {
    let before = "";
    let after = "";
    for (const edit of record.edits) {
      if (edit === null || typeof edit !== "object") continue;
      const e = edit as Record<string, unknown>;
      before += str(e.old_string) + "\n";
      after += str(e.new_string) + "\n";
    }
    return diffText(before, after);
  }
  return null;
}

export function isDiffTool(toolName: string): boolean {
  return toolName === "Edit" || toolName === "Write" || toolName === "MultiEdit";
}
