/**
 * Spill store (spec 9): oversized tool outputs are written to
 * `<dataDir>/spill/<sessionId>/<toolUseId>.txt` BEFORE they enter history;
 * the tool_result keeps a head excerpt + a line-range hint pointing at the
 * spill file so the model can `Read` it in slices. Paths stay inside the
 * app-data spill dir only.
 */
import fs from "node:fs";
import path from "node:path";

export const SPILL_HEAD_CHARS = 15_000;
export const SPILL_TAIL_CHARS = 7_000;

export interface SpillInfo {
  file: string;
  lines: number;
  chars: number;
}

export interface SpillStore {
  root: string;
  /** Writes the full text synchronously; returns spill metadata. */
  write(toolUseId: string, toolName: string, text: string): SpillInfo;
  /** True when an absolute path resolves inside this spill root (Read jail). */
  isInsideSpill(p: string): boolean;
}

export function createSpillStore(root: string): SpillStore {
  const abs = path.resolve(root);
  fs.mkdirSync(abs, { recursive: true });
  const store: SpillStore = {
    root: abs,
    isInsideSpill(p: string): boolean {
      const r = path.resolve(p);
      return r === abs || r.startsWith(abs + path.sep) || r.startsWith(abs + "/");
    },
    write(toolUseId, toolName, text): SpillInfo {
      void toolName;
      const safe = toolUseId.replace(/[^\w.-]/g, "_");
      const file = path.join(abs, safe + ".txt");
      fs.writeFileSync(file, text, "utf-8");
      return { file: path.resolve(file), lines: text.split("\n").length, chars: text.length };
    },
  };
  return store;
}

/** Builds the excerpt tool_result body for a spilled output. */
export function spilledExcerpt(text: string, info: SpillInfo, toolName: string): string {
  const head = text.slice(0, SPILL_HEAD_CHARS);
  const tail = text.length > SPILL_HEAD_CHARS ? "\n" + text.slice(-SPILL_TAIL_CHARS) : "";
  return (
    head
    + tail
    + "\n\n[SPILLED: " + info.lines + " lines / " + info.chars + " chars from " + toolName
    + " — full output saved to " + info.file
    + "; Read this file with offset/limit to see the rest]"
  );
}
