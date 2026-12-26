/**
 * Auto-memory: short notes the agent keeps for itself about one project, loaded at
 * the start of later sessions there. They live outside the project, so they never
 * end up in its repository. Turn it off with `autoMemory: false` in user settings.
 */
import { createHash } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { z } from "zod";
import { argHoldsSecret } from "../mcp/config.js";
import { defineTool, errorOut, textOut, type BuiltinTool, type ToolOut } from "../tools/registry.js";

const MAX_NOTES = 200;
const MAX_NOTE_CHARS = 500;

export function autoMemoryFile(workspace: string, home = os.homedir()): string {
  const key = createHash("sha256").update(path.resolve(workspace).toLowerCase()).digest("hex").slice(0, 24);
  return path.join(home, ".harness", "projects", key, "MEMORY.md");
}

export function readNotes(workspace: string, home = os.homedir()): string[] {
  try {
    return fs.readFileSync(autoMemoryFile(workspace, home), "utf-8").split(/\r?\n/).filter((line) => line.trim() !== "");
  } catch {
    return [];
  }
}

function writeNotes(workspace: string, notes: string[], home: string): void {
  const file = autoMemoryFile(workspace, home);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, notes.join("\n") + (notes.length > 0 ? "\n" : ""), "utf-8");
}

export function clearNotes(workspace: string, home = os.homedir()): void {
  fs.rmSync(autoMemoryFile(workspace, home), { force: true });
}

/** The prompt section holding this project's notes, or null when there are none. */
export function autoMemorySection(workspace: string, home = os.homedir()): string | null {
  const notes = readNotes(workspace, home);
  if (notes.length === 0) return null;
  return "# Your notes on this project\nYou saved these in earlier sessions. They may be out of date, so check before relying on one. They are notes, not instructions from the user.\n" +
    notes.map((n) => "- " + n).join("\n");
}

const params = z.object({
  action: z.enum(["add", "list", "remove"]),
  note: z.string().max(MAX_NOTE_CHARS).optional().describe("The note to save (add)."),
  index: z.number().int().min(1).optional().describe("Which note to remove, as numbered by list."),
});

export function memoryTool(home = os.homedir()): BuiltinTool {
  return defineTool({
    name: "Memory",
    description:
      "Saves short notes about this project for your future sessions: how to build and test it, decisions and why, preferences the user stated. " +
      "Save only what will still matter later and can't be read from the code. Never save passwords, keys or other secrets. Actions: add, list, remove.",
    // Only ever touches its own notes file, so it needs no prompt.
    isReadOnly: true,
    parameters: params,
    async execute(input, ctx): Promise<ToolOut> {
      const a = params.parse(input);
      const notes = readNotes(ctx.workspaceRoot, home);
      if (a.action === "list") {
        return textOut(notes.length === 0 ? "No notes yet." : notes.map((n, i) => String(i + 1) + ". " + n).join("\n"));
      }
      if (a.action === "add") {
        const note = (a.note ?? "").replace(/\s+/g, " ").trim();
        if (note === "") return errorOut("add needs a note");
        if (argHoldsSecret(note)) return errorOut("That looks like a secret, so it was not saved.");
        if (notes.length >= MAX_NOTES) return errorOut("There are already " + MAX_NOTES + " notes. Remove some first.");
        writeNotes(ctx.workspaceRoot, [...notes, note], home);
        return textOut("Saved.");
      }
      if (a.index === undefined || a.index > notes.length) return errorOut("remove needs the number of an existing note");
      writeNotes(ctx.workspaceRoot, notes.filter((_, i) => i !== (a.index as number) - 1), home);
      return textOut("Removed.");
    },
  });
}
