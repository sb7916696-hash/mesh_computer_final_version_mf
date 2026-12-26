/**
 * Workspace path guard (spec 3): every file-path argument is resolved with
 * fs.realpath (symlink/junction collapse) and checked against the established
 * workspace roots. Crossing outside requires an interactive, session-scoped
 * approval for that absolute path. `../..` traversal that RESOLVES inside is
 * allowed — the resolution is what counts. UNC and other-drive escapes behave
 * identically.
 */
import fs from "node:fs";
import path from "node:path";

export interface PathGuardResult {
  /** resolved inside an established root (or no path arg at all) */
  inside: boolean;
  /** workspace-relative or absolute path (informational) */
  resolved?: string;
  root?: string;
}

export class PathGuard {
  readonly roots: string[];

  constructor(workspaceRoot: string, extraRoots: string[] = []) {
    this.roots = [...new Set([path.resolve(workspaceRoot), ...extraRoots.map((r) => path.resolve(r))])];
  }

  addRoot(root: string): void {
    const abs = path.resolve(root);
    if (!this.roots.includes(abs)) this.roots.push(abs);
  }

  /** Resolve then test; missing files resolve against the parent chain. */
  check(absPath: string | undefined): PathGuardResult {
    if (absPath === undefined || absPath.length === 0) return { inside: true };
    const resolved = this.resolveExisting(absPath);
    for (const root of this.roots) {
      const r = norm(root);
      const p = norm(resolved);
      if (p === r || p.startsWith(r + "/")) {
        return { inside: true, resolved, root };
      }
    }
    return { inside: false, resolved };
  }

  /** realpath collapse; non-existent targets walk up to the first existing parent. */
  resolveExisting(absOrRel: string): string {
    const base = this.roots[0] ?? process.cwd();
    let cur = path.isAbsolute(absOrRel) ? absOrRel : path.resolve(base, absOrRel);
    for (;;) {
      try {
        return path.normalize(fs.realpathSync(cur));
      } catch {
        const parent = path.dirname(cur);
        if (path.resolve(parent) === path.resolve(cur)) return path.normalize(path.resolve(cur));
        cur = parent;
      }
    }
  }
}

function norm(p: string): string {
  return p.toLowerCase().split("\\").join("/");
}
