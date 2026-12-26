/**
 * NotebookEdit: replaces, inserts or deletes one cell of a Jupyter notebook, with
 * the same read-first and stale-file checks as Write.
 */
import crypto from "node:crypto";
import { promises as fsp } from "node:fs";
import { z } from "zod";
import { defineTool, errorOut, textOut } from "./registry.js";
import type { ToolOut } from "./registry.js";
import { normalizeKey, safeResolveInside } from "./paths.js";

const params = z.object({
  file_path: z.string().min(1),
  cell_id: z.string().optional().describe("Cell id, or a zero-based index such as \"3\". For insert, the new cell goes after it; omit to insert first."),
  new_source: z.string().optional(),
  cell_type: z.enum(["code", "markdown"]).optional(),
  edit_mode: z.enum(["replace", "insert", "delete"]).optional(),
});

interface NotebookCell {
  id?: string;
  cell_type?: string;
  source?: string | string[];
  outputs?: unknown[];
  execution_count?: number | null;
  metadata?: Record<string, unknown>;
}

const MTIME_TOLERANCE_MS = 20;

function findCell(cells: NotebookCell[], ref: string): number {
  const byId = cells.findIndex((cell) => cell.id === ref);
  if (byId >= 0) return byId;
  return /^\d+$/.test(ref) && Number(ref) < cells.length ? Number(ref) : -1;
}

export const notebookEditTool = defineTool({
  name: "NotebookEdit",
  description: "Replaces, inserts or deletes a cell in a Jupyter notebook (.ipynb). Read the notebook first.",
  isReadOnly: false,
  parameters: params,
  async execute(input, ctx): Promise<ToolOut> {
    const a = params.parse(input);
    let abs: string;
    try {
      abs = safeResolveInside(ctx.workspaceRoot, a.file_path);
    } catch (e) {
      return errorOut((e as Error).message);
    }
    if (!abs.toLowerCase().endsWith(".ipynb")) return errorOut("Not a notebook: " + a.file_path);

    const seen = ctx.readFiles.get(normalizeKey(abs));
    if (seen === undefined) return errorOut("Read " + a.file_path + " with the Read tool before editing it.");
    let doc: { cells?: NotebookCell[] };
    try {
      const stat = await fsp.stat(abs);
      if (Math.abs(stat.mtimeMs - seen.mtimeMs) > MTIME_TOLERANCE_MS) {
        return errorOut(a.file_path + " changed since it was read. Read it again.");
      }
      doc = JSON.parse(await fsp.readFile(abs, "utf-8")) as { cells?: NotebookCell[] };
    } catch (e) {
      return errorOut("Could not read notebook: " + (e as Error).message);
    }
    if (!Array.isArray(doc.cells)) return errorOut("Not a valid notebook: no cells array.");

    const mode = a.edit_mode ?? "replace";
    const index = a.cell_id !== undefined ? findCell(doc.cells, a.cell_id) : -1;
    if (a.cell_id !== undefined && index < 0) return errorOut("No cell matches " + a.cell_id);
    if (mode !== "insert" && index < 0) return errorOut(mode + " needs cell_id");
    if (mode !== "delete" && a.new_source === undefined) return errorOut(mode + " needs new_source");

    if (mode === "delete") {
      doc.cells.splice(index, 1);
    } else if (mode === "insert") {
      const type = a.cell_type ?? "code";
      doc.cells.splice(index + 1, 0, {
        id: crypto.randomUUID().replace(/-/g, "").slice(0, 8),
        cell_type: type,
        metadata: {},
        source: a.new_source,
        ...(type === "code" ? { execution_count: null, outputs: [] } : {}),
      });
    } else {
      const cell = doc.cells[index] as NotebookCell;
      cell.source = a.new_source;
      if (a.cell_type !== undefined) cell.cell_type = a.cell_type;
      // Old results no longer describe the new source.
      if (cell.cell_type === "code") {
        cell.outputs = [];
        cell.execution_count = null;
      }
    }

    await fsp.writeFile(abs, JSON.stringify(doc, null, 1) + "\n", "utf-8");
    const stat = await fsp.stat(abs);
    ctx.readFiles.set(normalizeKey(abs), { mtimeMs: stat.mtimeMs });
    return textOut(mode + " done in " + a.file_path + " (" + doc.cells.length + " cells)");
  },
});
