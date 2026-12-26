/**
 * Permission modes (spec 3 / master §7.3). Each mode supplies the DEFAULT
 * effect for a tool category when no rule matches; explicit rules always win.
 */
import type { Effect } from "./rules.js";

/**
 * auto: decides by itself. Reading, editing in the workspace, web and MCP tools run; so do
 * ordinary commands. A command that looks destructive still asks, as does anything outside
 * the workspace or touching a protected file.
 */
export type PermissionMode = "default" | "auto" | "acceptEdits" | "plan" | "bypass";

const DESTRUCTIVE_COMMAND = /\brm\s+-[a-z]*r[a-z]*f?|\brm\s+-[a-z]*f[a-z]*r|\brmdir\s+\/s|\bdel\s+\/[sq]|\bRemove-Item\b.*-Recurse|\bgit\s+(?:push\s+(?:-f|--force)|reset\s+--hard|clean\s+-[a-z]*f)|\bDROP\s+(?:TABLE|DATABASE|SCHEMA)\b|\bTRUNCATE\s+TABLE\b|\bmkfs\b|\bformat\s+[a-z]:|\bdd\s+if=|\bchmod\s+-R\s+777|\bcurl\b[^|]*\|\s*(?:ba)?sh\b|\bshutdown\b|\breg\s+delete\b/i;

/** Commands worth a second look before they run: deleting trees, force pushes, dropping tables. */
export function isDestructiveCommand(command: string): boolean {
  return DESTRUCTIVE_COMMAND.test(command);
}

export type ToolCategory = "read" | "edit" | "bash" | "web" | "mcp" | "session" | "desktop";

/** Plan mode's tight allowlist for otherwise-mutating Bash (read-only commands). */
export const PLAN_BASH_ALLOWLIST = [
  "git status", "git diff", "git log", "git show", "ls", "cat",
  "node --version", "npm test", "npm run test",
];

/** Tool → category mapping (kept coarse; registry flags drive read-only truth). */
export function categoryOf(toolName: string, isReadOnly: boolean): ToolCategory {
  if (toolName.startsWith("mcp__")) return "mcp";
  if (toolName === "Bash") return "bash";
  if (toolName === "WebFetch" || toolName === "WebSearch" || toolName === "Browser") return "web";
  if (toolName === "Computer") return "desktop";
  const sessionTools = new Set(["TodoWrite", "Task", "Skill", "AskUser", "ExitPlanMode", "BashOutput", "KillShell"]);
  if (sessionTools.has(toolName)) return "session";
  if (isReadOnly) return "read";
  return "edit";
}

/**
 * Mode defaults (spec 3 table). Values: the DEFAULT effect applied when no
 * rule matched. `plan` treats all mutating tools + non-allowlisted Bash as
 * deny regardless of category table.
 */
export function modeDefaultEffect(mode: PermissionMode, category: ToolCategory): Effect {
  // Operating the desktop reaches beyond the workspace, so no mode waives the
  // prompt. Only an explicit rule from the user does.
  if (category === "desktop") return mode === "plan" ? "deny" : "ask";
  switch (mode) {
    case "bypass":
      return "allow";
    case "auto":
      // Commands are checked one by one in the engine; this is everything else.
      return "allow";
    case "plan": {
      // read + session stay allow; everything mutating is deny (bash allowlist
      // is enforced in path-guard/engine by checking PLAN_BASH_ALLOWLIST)
      return category === "read" || category === "session" ? "allow" : "deny";
    }
    case "acceptEdits":
      return category === "read" || category === "session" || category === "edit" ? "allow" : "ask";
    case "default":
    default:
      return category === "read" || category === "session" ? "allow" : "ask";
  }
}

/** Plan-mode Bash commands that are read-only enough to run without rules. */
export function isPlanSafeBash(command: string): boolean {
  const c = command.trim();
  return PLAN_BASH_ALLOWLIST.some((p) => c === p || c.startsWith(p + " "));
}

/** The mode every session starts in (spec 15 §S9: bypass is never implicit). */
export const DEFAULT_PERMISSION_MODE: PermissionMode = "default";

export type ModeOrigin = "user" | "cli" | "project-settings" | "user-settings" | "session";

export interface ModeDecision {
  mode: PermissionMode;
  /** true when a requested bypass was refused */
  downgraded: boolean;
  reason?: string;
}

/**
 * Resolves a requested permission mode against its origin (spec 15 §S9).
 *
 * `bypass` disables every prompt, so it may only come from an explicit user
 * action: the UI toggle (with its confirmation banner), the API PATCH, or the
 * CLI `--permission-mode` flag. Configuration files - especially a project's
 * `.harness/settings.json`, which a cloned repository controls - are never
 * allowed to switch it on; they are silently downgraded to the safe default and
 * the caller can surface `reason`.
 */
export function resolveRequestedMode(
  requested: PermissionMode | undefined | null,
  origin: ModeOrigin,
): ModeDecision {
  const mode = requested ?? DEFAULT_PERMISSION_MODE;
  if (mode !== "bypass") return { mode, downgraded: false };
  const trusted: ModeOrigin[] = ["user", "cli", "session"];
  if (trusted.includes(origin)) return { mode, downgraded: false };
  return {
    mode: DEFAULT_PERMISSION_MODE,
    downgraded: true,
    reason:
      "Bypass mode cannot be enabled from " + origin + "; ask the user to confirm it " +
      "in the UI or with --permission-mode bypass.",
  };
}
