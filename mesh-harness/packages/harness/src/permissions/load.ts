/**
 * Permission rule loading (spec 3 / master §7.3): `permissions.allow` /
 * `permissions.deny` arrays merge user → project → local settings files (the
 * same files the hook runner reads). Later sources win because they are
 * appended, and evaluation order keeps deny above allow regardless.
 */
import fs from "node:fs";
import path from "node:path";
import { z } from "zod";
import type { Rule } from "./rules.js";

export const PermissionSettingsDoc = z.object({
  permissions: z.object({
    allow: z.array(z.string().min(1)).optional(),
    deny: z.array(z.string().min(1)).optional(),
  }).optional(),
});

const SUFFIXES: Array<{ base: string; file: string; source: Rule["source"] }> = [
  { base: process.env.USERPROFILE ?? process.env.HOME ?? "", file: path.join(".harness", "settings.json"), source: "user" },
  { base: "", file: path.join(".harness", "settings.json"), source: "project" },
  { base: "", file: path.join(".harness", "settings.local.json"), source: "local" },
];

/** dirs: [{origin}, ...] where origin is the workspace root for project scopes. */
export function loadPermissionRules(workspaceRoot: string, dirs: Partial<typeof SUFFIXES> = []): Rule[] {
  const rules: Rule[] = [];
  const scan: Array<{ base: string; file: string; source: Rule["source"] }> = dirs.length > 0
    ? dirs as Array<{ base: string; file: string; source: Rule["source"] }>
    : SUFFIXES.map((s) => (s.base === "" ? { ...s, base: workspaceRoot } : s));
  for (const d of scan) {
    if (d.base === "") continue;
    const p = path.join(d.base, d.file);
    try {
      if (!fs.existsSync(p)) continue;
      const doc = PermissionSettingsDoc.parse(JSON.parse(fs.readFileSync(p, "utf-8")));
      for (const pattern of doc.permissions?.deny ?? []) rules.push({ toolPattern: pattern, effect: "deny", source: d.source });
      for (const pattern of doc.permissions?.allow ?? []) rules.push({ toolPattern: pattern, effect: "allow", source: d.source });
    } catch {
      continue; // malformed settings never block the session
    }
  }
  return rules;
}
