/**
 * Skill loader (spec 6 / master §7.4): directory-scoped instruction packages.
 * Discovery scans user + project roots (+ `.claude` read-compat) at session
 * start; the *catalog* (id + name + description only) rides in the system
 * prompt; the full SKILL.md body loads on demand via the Skill tool.
 * Priority: project > user for duplicate ids; user > compat.
 */
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

export interface SkillHeader {
  id: string;
  name: string;
  description: string;
  /** where it came from (info only) */
  source: "user" | "project" | "compat";
}

export interface SkillBody extends SkillHeader {
  baseDir: string;
  /** full body sans frontmatter */
  markdown: string;
  /** ≤ 10 supporting file paths (sample) so the model can Read them */
  files: string[];
  autoinvoke: boolean;
}

const MAX_BODY_CHARS = 50_000;
const MAX_RESOURCE_SAMPLES = 10;
/** frontmatter of interest keys (kebab + camel tolerated) */
const NAME_KEYS = ["name"];
const DESC_KEYS = ["description"];
const AUTOINVOKE_KEYS = ["autoinvoke", "harness/autoinvoke"];

function parseSimpleFrontmatter(text: string): { data: Record<string, string>; body: string } | null {
  const m = /^---\r?\n([\s\S]*?)\r?\n---\r?\n?/.exec(text);
  if (!m) return null;
  const head = m[1] ?? "";
  const data: Record<string, string> = {};
  for (const line of head.split(/\r?\n/)) {
    const kv = /^([\w./-]+):\s*(.*)$/.exec(line.trim());
    if (kv && kv[1] !== undefined && kv[2] !== undefined) {
      data[kv[1]] = kv[2].trim().replace(/^["']|["']$/g, "");
    }
  }
  return { data, body: text.slice((m[0] ?? "").length) };
}

function first(data: Record<string, string>, keys: string[]): string | undefined {
  for (const k of keys) if (data[k] !== undefined && data[k] !== "") return data[k];
  return undefined;
}

/** Reads one SKILL.md; returns null when unreadable (caller warns). */
export function parseSkillSource(id: string, file: string, source: SkillHeader["source"]): SkillBody | null {
  let raw: string;
  try {
    raw = fs.readFileSync(file, "utf-8");
  } catch {
    return null; // unreadable → skipped with warning by scanSkillCatalog
  }
  const fm = parseSimpleFrontmatter(raw);
  const data = fm?.data ?? {};
  const body = (fm?.body ?? raw).trimStart();
  const truncated =
    body.length > MAX_BODY_CHARS
      ? body.slice(0, MAX_BODY_CHARS) + "\n\n[skill body truncated at 50kB boundary]"
      : body;
  // ≤ 10 supporting files (depth ≤ 2 from the skill dir)
  const files: string[] = [];
  try {
    for (const d of fs.readdirSync(path.dirname(file), { withFileTypes: true })) {
      const rel = path.join(path.dirname(file), d.name);
      if (d.name === "SKILL.md") continue;
      if (d.isFile()) files.push(rel);
      else if (files.length + 1 <= MAX_RESOURCE_SAMPLES * 2) {
        // shallow single-level subdirs: sample their top files
        for (const sub of fs.readdirSync(rel, { withFileTypes: true })) {
          if (sub.isFile() && files.length < MAX_RESOURCE_SAMPLES * 2) files.push(path.join(rel, sub.name));
        }
      }
      if (files.length >= MAX_RESOURCE_SAMPLES * 2) break;
    }
  } catch { /* listing is best-effort */ }
  return {
    id,
    name: first(data, NAME_KEYS) ?? id,
    description: first(data, DESC_KEYS) ?? "",
    source,
    baseDir: path.dirname(file),
    markdown: truncated,
    files: files.slice(0, MAX_RESOURCE_SAMPLES),
    autoinvoke: (first(data, AUTOINVOKE_KEYS) ?? "true").toLowerCase() !== "false",
  };
}

export interface SkillRootSpec {
  dir: string;
  source: SkillHeader["source"];
  /** walk nested `SKILL.md` dirs (packs such as `<pack>/skills/<name>/`) */
  recursive?: boolean;
  /** namespaces ids, e.g. a plugin's `review` becomes `<plugin>/review` */
  idPrefix?: string;
}

/** Builds the standard root list (spec 6 discovery): lowest to highest
 *  priority — compat (.claude) < user < project — later roots override. */
export function skillRoots(workspaceRoot: string, userHome = os.homedir()): SkillRootSpec[] {
  return [
    { dir: path.join(userHome, ".claude", "skills"), source: "compat", recursive: true },
    { dir: path.join(workspaceRoot, ".claude", "skills"), source: "compat" },
    { dir: path.join(userHome, ".harness", "skills"), source: "user", recursive: true },
    // project root also walks nested packs (OpenCode/Claude skill bundles)
    { dir: path.join(workspaceRoot, ".harness", "skills"), source: "project", recursive: true },
  ];
}

const RECURSIVE_MAX_DEPTH = 7;
/** directories that only ever hold duplicated installs of a skill */
const SKIP_DIRS = new Set(["node_modules", "assets", "dist", "build", ".git"]);

/** Collects `<dir>/SKILL.md` packages below `base` (bounded depth). */
function collectNestedSkills(base: string): Array<{ id: string; file: string }> {
  const found: Array<{ id: string; file: string }> = [];
  const walk = (dir: string, depth: number): void => {
    if (depth > RECURSIVE_MAX_DEPTH) return;
    let entries: fs.Dirent[];
    try {
      entries = fs.readdirSync(dir, { withFileTypes: true });
    } catch {
      return;
    }
    for (const e of entries) {
      if (!e.isDirectory() || e.name.startsWith(".") || SKIP_DIRS.has(e.name)) continue;
      const child = path.join(dir, e.name);
      if (fs.existsSync(path.join(child, "SKILL.md"))) {
        const rel = path.relative(base, child).split(path.sep).join("/").replace(/\s+/g, "-");
        found.push({ id: rel, file: path.join(child, "SKILL.md") });
      }
      walk(child, depth + 1);
    }
  };
  walk(base, 0);
  return found;
}

/** Scans roots into the header + body cache. Missing dirs silently skipped. */
export function scanSkillCatalog(roots: SkillRootSpec[]): { headers: SkillHeader[]; bodies: Map<string, SkillBody>; warnings: string[] } {
  const bodies = new Map<string, SkillBody>();
  /** name → id, used to drop duplicate installs of the same skill within a root */
  const nameOwner = new Map<string, { id: string; source: SkillHeader["source"] }>();
  const warnings: string[] = [];
  // later roots override (compat < user < project, spec 6 priority)
  for (const root of roots) {
    let entries: fs.Dirent[];
    try {
      entries = fs.readdirSync(root.dir, { withFileTypes: true });
    } catch {
      continue;
    }
    const candidates: Array<{ id: string; file: string }> = [];
    for (const e of entries) {
      if (e.name.startsWith(".")) continue;
      const p = path.join(root.dir, e.name);
      if (e.isDirectory()) {
        const file = path.join(p, "SKILL.md");
        if (fs.existsSync(file)) candidates.push({ id: e.name, file });
      } else if (e.isFile() && e.name.toLowerCase().endsWith(".md")) {
        // flat single-file skill: skills/review.md → id review
        candidates.push({ id: e.name.slice(0, -3), file: p });
      }
    }
    if (root.recursive === true) {
      for (const nested of collectNestedSkills(root.dir)) candidates.push(nested);
    }
    for (const candidate of candidates) {
      if (root.idPrefix !== undefined) candidate.id = root.idPrefix + "/" + candidate.id;
      const body = parseSkillSource(candidate.id, candidate.file, root.source);
      if (body === null) {
        warnings.push("skill \"" + candidate.id + "\" unreadable; skipped");
        continue;
      }
      const owner = nameOwner.get(body.name);
      if (owner !== undefined && owner.source === root.source) {
        // duplicate install (e.g. cli/assets copy) — keep the shortest id
        if (owner.id.length <= candidate.id.length) continue;
        bodies.delete(owner.id);
      }
      nameOwner.set(body.name, { id: candidate.id, source: root.source });
      bodies.set(candidate.id, body); // later roots win (project > user > compat)
    }
  }
  const headers = [...bodies.values()].map((b) => ({ id: b.id, name: b.name, description: b.description, source: b.source }));
  return { headers, bodies, warnings };
}

/** Max characters of a skill description advertised in the system prompt. */
export const CATALOG_DESCRIPTION_CHARS = 200;
/** Skill ids below a nested pack are advertised as one line per pack. */
const PACK_NAME_SAMPLES = 12;

/** `aiee-skills/arch-ddd` → `aiee-skills`; loose ids (`review`) → null. */
export function skillPackOf(id: string): string | null {
  const slash = id.indexOf("/");
  return slash > 0 ? id.slice(0, slash) : null;
}

/**
 * Compact catalog for the system prompt (spec 6). Nested bundles (hundreds of
 * skills) are collapsed to one `<skill-pack>` row; `Skill` with `<pack>/*`
 * expands the listing on demand so the catalog stays small.
 */
export function skillCatalogFromBodies(bodies: Iterable<SkillBody>): string | null {
  const rows: string[] = [];
  const packs = new Map<string, SkillBody[]>();
  for (const b of bodies) {
    if (!b.autoinvoke) continue; // explicit reference still loads
    const pack = skillPackOf(b.id);
    if (pack !== null) {
      const list = packs.get(pack) ?? [];
      list.push(b);
      packs.set(pack, list);
      continue;
    }
    if (b.description.length === 0) continue; // missing description → not advertised
    const desc =
      b.description.length > CATALOG_DESCRIPTION_CHARS
        ? b.description.slice(0, CATALOG_DESCRIPTION_CHARS).trimEnd() + "…"
        : b.description;
    rows.push("<skill id=\"" + b.id + "\" name=\"" + b.name + "\">" + desc + "</skill>");
  }
  for (const [pack, list] of packs) {
    const names = list.slice(0, PACK_NAME_SAMPLES).map((b) => b.name);
    const more = list.length > names.length ? ", …" : "";
    rows.push(
      "<skill-pack id=\"" + pack + "\" count=\"" + list.length + "\">" +
        names.join(", ") + more +
        ". Call Skill with id=\"" + pack + "/*\" to list this pack.</skill-pack>",
    );
  }
  return rows.length === 0 ? null : rows.join("\n");
}
