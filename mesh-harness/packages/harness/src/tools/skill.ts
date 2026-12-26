/**
 * Skill tool (spec 6 / master §7.2): loads the full SKILL.md body + baseDir +
 * ≤10 resource paths into the conversation when the model invokes it by id.
 * Supporting files are NOT auto-loaded. Exact, case-sensitive id.
 *
 * Bundles with many skills are collapsed in the catalog: `Skill { id:
 * "<pack>/*" }` lists that pack so the model can pick an exact id first.
 */
import { z } from "zod";
import { defineTool, errorOut, textOut, type BuiltinTool } from "./registry.js";
import type { SkillBody } from "../skills/skills.js";

const SkillInput = z.object({ id: z.string().min(1).max(256) });

const LIST_DESCRIPTION_CHARS = 140;

function describe(b: SkillBody): string {
  const desc = b.description.length > LIST_DESCRIPTION_CHARS
    ? b.description.slice(0, LIST_DESCRIPTION_CHARS).trimEnd() + "…"
    : b.description;
  return "- " + b.id + " (" + b.name + ")" + (desc.length > 0 ? ": " + desc : "");
}

/** Lists every skill under a pack (accepts `pack` or `pack/*`). */
function listPack(pack: string, bodies: SkillBody[]): string | null {
  const members = bodies.filter((b) => b.id === pack || b.id.startsWith(pack + "/"));
  if (members.length === 0) return null;
  return (
    'Skills in "' + pack + '" (' + members.length + "). Call Skill with an exact id to load one:\n" +
    members.map(describe).join("\n")
  );
}

export function skillTool(getBodies: () => Iterable<SkillBody>): BuiltinTool {
  return defineTool({
    name: "Skill",
    description:
      "Load a named skill's full instructions into context. Call with the exact id shown in the skill catalog, " +
      "or with \"<pack>/*\" to list the skills inside a catalogued pack first. " +
      "After loading, follow the instructions if they match the user's task. Supporting files listed at the end are NOT auto-loaded — Read them only if the instructions say to.",
    isReadOnly: true,
    parameters: SkillInput,
    execute(input) {
      const { id } = SkillInput.parse(input);
      const all = [...getBodies()];
      for (const body of all) {
        if (body.id !== id) continue; // exact, case-sensitive
        const hints = body.files.length > 0 ? "\n\nSupporting resources: " + body.files.join(", ") : "";
        return Promise.resolve(textOut(
          "Skill \"" + body.id + "\" (" + body.name + ") loaded from " + body.baseDir + ".\n\n" +
          "--- SKILL BODY ---\n" + body.markdown + hints,
        ));
      }
      // pack expansion: "pack/*" (or a bare pack name)
      const pack = id.endsWith("/*") ? id.slice(0, -2) : id;
      if (!all.some((b) => b.id === id)) {
        const listing = listPack(pack, all);
        if (listing !== null) return Promise.resolve(textOut(listing));
      }
      // unknown: listing nudges the model back on track
      const packs = [...new Set(all.map((b) => b.id.split("/")[0]).filter((p): p is string => p !== undefined && all.some((b) => b.id.startsWith(p + "/"))))];
      const loose = all.filter((b) => !b.id.includes("/")).map((b) => b.id);
      const available = [...packs.map((p) => p + "/*"), ...loose].join(", ");
      return Promise.resolve(errorOut(
        "Unknown skill id \"" + id + "\". " +
        (available.length > 0 ? "Available: " + available : "No skills are installed."),
      ));
    },
  });
}
