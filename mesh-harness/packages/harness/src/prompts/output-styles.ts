/**
 * Output styles change how the agent talks, not what it can do. The user picks one
 * in their own settings (`outputStyle`). Custom styles are Markdown files in
 * `~/.harness/output-styles/` or `~/.claude/output-styles/`, with the same
 * frontmatter as skills.
 */
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

export interface OutputStyle {
  id: string;
  name: string;
  description: string;
  /** Empty for the default style, which adds nothing to the prompt. */
  instructions: string;
}

const BUILTIN_STYLES: OutputStyle[] = [
  { id: "default", name: "Default", description: "Clear and to the point", instructions: "" },
  {
    id: "concise",
    name: "Concise",
    description: "As few words as possible",
    instructions: "Keep every reply as short as it can be while staying correct. Lead with the answer. Skip summaries of what you just did unless asked.",
  },
  {
    id: "explanatory",
    name: "Explanatory",
    description: "Explains why it made each choice",
    instructions: "As you work, explain the reasoning behind your implementation choices and how they fit this codebase, in a sentence or two each. Teach the patterns you find, but still finish the task.",
  },
  {
    id: "learning",
    name: "Learning",
    description: "Leaves small parts for you to write",
    instructions: "Help the user learn by doing. Do the bulk of the work, but where a small, meaningful decision comes up, leave it for the user: mark the spot with a TODO, explain what is needed, and let them write those few lines.",
  },
];

function parseStyleFile(id: string, text: string): OutputStyle {
  const match = /^---\r?\n([\s\S]*?)\r?\n---\r?\n?([\s\S]*)$/.exec(text);
  const front = match?.[1] ?? "";
  const body = (match?.[2] ?? text).trim();
  const field = (name: string): string | undefined =>
    new RegExp("^" + name + ":\\s*(.+)$", "m").exec(front)?.[1]?.trim().replace(/^["']|["']$/g, "");
  return { id, name: field("name") ?? id, description: field("description") ?? "", instructions: body };
}

/** Built-in styles, then the user's own; a custom style can replace a built-in of the same id. */
export function listOutputStyles(home = os.homedir()): OutputStyle[] {
  const styles = new Map(BUILTIN_STYLES.map((s) => [s.id, s]));
  for (const dir of [path.join(home, ".claude", "output-styles"), path.join(home, ".harness", "output-styles")]) {
    let files: string[];
    try {
      files = fs.readdirSync(dir);
    } catch {
      continue;
    }
    for (const file of files) {
      if (!file.toLowerCase().endsWith(".md")) continue;
      const id = file.slice(0, -3);
      try {
        styles.set(id, parseStyleFile(id, fs.readFileSync(path.join(dir, file), "utf-8")));
      } catch {
        // An unreadable style file never blocks a session.
      }
    }
  }
  return [...styles.values()];
}

/** The prompt section for the chosen style, or null for none. */
export function outputStyleSection(styleId: unknown, home = os.homedir()): string | null {
  if (typeof styleId !== "string") return null;
  const style = listOutputStyles(home).find((s) => s.id === styleId);
  return style === undefined || style.instructions === "" ? null : "# Output style: " + style.name + "\n" + style.instructions;
}
