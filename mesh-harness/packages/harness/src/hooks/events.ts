/**
 * Hook event shapes + settings merge (spec 4). Hook configs merge user →
 * project → local scopes from `%USERPROFILE%\.harness\settings.json` and
 * `<workspace>\.harness\settings(.local)?.json`.
 *
 * Two settings shapes are accepted: this project's flat array, and the nested
 * `{ PreToolUse: [{ matcher, hooks: [{ type: "command", command }] }] }` form
 * documented for Claude Code, so existing hook configs work unchanged.
 */
import fs from "node:fs";
import path from "node:path";
import { z } from "zod";

export const HOOK_EVENTS = [
  "SessionStart", "Setup", "InstructionsLoaded", "ConfigChange", "WorktreeCreate", "WorktreeRemove",
  "UserPromptSubmit", "PreToolUse", "PostToolUse", "PostToolUseFailure",
  "Notification", "Elicitation", "ElicitationResult",
  "PreCompact", "PostCompact", "Stop", "TaskCompleted", "TeammateIdle", "SubagentStart", "SubagentStop",
  "SessionEnd", "PermissionRequest", "PermissionDenied",
] as const;

export const HookEvent = z.enum(HOOK_EVENTS);
export type HookEventName = z.infer<typeof HookEvent>;

export const HookConfig = z.object({
  event: HookEvent,
  /** tool-name pattern for tool events; "*" (default) matches all */
  matcher: z.string().optional(),
  command: z.string().default(""),
  /** http hooks: POST the event as JSON to this address instead of running a command */
  url: z.string().url().optional(),
  /** prompt and agent hooks: the model decides, answering {"ok": true} or {"ok": false, "reason": "..."} */
  prompt: z.string().optional(),
  /** agent hooks may read files before answering */
  agent: z.boolean().optional(),
  /** model id for prompt and agent hooks; the session's model by default */
  model: z.string().optional(),
  /** extra environment, e.g. a plugin's chosen options */
  env: z.record(z.string(), z.string()).optional(),
  args: z.array(z.string()).optional(),
  /** seconds; default 15 (master §7.4) */
  timeout: z.number().positive().max(600).default(15),
  /** run `command` as a shell line (imported hooks are written that way) */
  shell: z.boolean().optional(),
  /** plugin install dir; exposed to the hook as CLAUDE_PLUGIN_ROOT */
  pluginRoot: z.string().optional(),
}).refine((hook) => hook.command !== "" || hook.url !== undefined || hook.prompt !== undefined, { message: "A hook needs a command, a url or a prompt" });
export type HookConfig = z.infer<typeof HookConfig>;

export interface HookPayload {
  event: HookEventName;
  sessionId: string;
  cwd: string;
  timestamp: string;
  toolName?: string;
  toolCallId?: string;
  tool_input?: unknown;
  output?: { text?: string; isError?: boolean; durationMs?: number };
  prompt?: string;
  /** Notification text */
  message?: string;
  /** Stop: this run already continued once because of a Stop hook */
  stop_hook_active?: boolean;
  /** Setup: "init" or "maintenance"; ConfigChange: where the change came from */
  trigger?: string;
  /** InstructionsLoaded: instruction files that went into the prompt */
  files?: string[];
  /** WorktreeCreate / WorktreeRemove */
  worktree?: string;
  /** TaskCompleted / TeammateIdle: the subagent that finished */
  task?: string;
  teammate?: string;
  /** Why something finished, failed or was removed */
  reason?: string;
  /** ConfigChange: "user" | "project" | "local" | "plugin" | "mcp" */
  source?: string;
}

export interface HookOutput {
  decision?: "allow" | "block";
  reason?: string;
  updatedInput?: unknown;
  additionalContext?: string;
  /** PermissionRequest: answers the prompt so the user isn't asked */
  permission?: "allow" | "deny";
}

export type HookRunResult =
  | { status: "ok"; output: HookOutput | null; durationMs: number }
  | { status: "block"; reason: string; durationMs: number }
  | { status: "timeout"; durationMs: number }
  | { status: "error"; message: string };

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** Strict JSON of the whole stdout; non-JSON stdout → plain-text additionalContext. */
export function parseHookStdout(raw: string): HookOutput {
  const text = raw.trim();
  if (text.length === 0) return {};
  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch {
    return { additionalContext: text.slice(0, 4096) };
  }
  if (!isRecord(parsed)) return { additionalContext: text.slice(0, 4096) };

  const out: HookOutput = { additionalContext: undefined, ...(parsed as HookOutput) };
  // The documented nested form: hookSpecificOutput.{permissionDecision, updatedInput, additionalContext}
  const specific = isRecord(parsed.hookSpecificOutput) ? parsed.hookSpecificOutput : {};
  if (specific.permissionDecision === "deny") {
    out.decision = "block";
    if (typeof specific.permissionDecisionReason === "string") out.reason = specific.permissionDecisionReason;
  }
  const behavior = isRecord(specific.decision) ? specific.decision.behavior : undefined;
  if (behavior === "allow" || behavior === "deny") out.permission = behavior;
  if (specific.updatedInput !== undefined) out.updatedInput = specific.updatedInput;
  if (typeof specific.additionalContext === "string") out.additionalContext = specific.additionalContext;
  if (parsed.continue === false) {
    out.decision = "block";
    if (typeof parsed.stopReason === "string") out.reason = parsed.stopReason;
  }
  return out;
}

export interface NormalizedHooks {
  hooks: HookConfig[];
  /** human-readable notes on entries this harness cannot run */
  skipped: string[];
}

/** Accepts either settings shape. `pluginRoot` fills in `${CLAUDE_PLUGIN_ROOT}`. */
export function normalizeHookSettings(raw: unknown, pluginRoot?: string): NormalizedHooks {
  const hooks: HookConfig[] = [];
  const skipped: string[] = [];
  const known = new Set<string>(HOOK_EVENTS);
  const fill = (command: string): string =>
    pluginRoot === undefined ? command : command.split("${CLAUDE_PLUGIN_ROOT}").join(pluginRoot);

  if (Array.isArray(raw)) {
    for (const entry of raw) {
      const parsed = HookConfig.safeParse(entry);
      if (parsed.success) hooks.push(parsed.data);
      else skipped.push("invalid hook entry: " + (parsed.error.issues[0]?.message ?? "unknown"));
    }
    return { hooks, skipped };
  }
  if (!isRecord(raw)) return { hooks, skipped };

  for (const [event, groups] of Object.entries(raw)) {
    if (!known.has(event)) {
      skipped.push("event \"" + event + "\" is not supported yet");
      continue;
    }
    if (!Array.isArray(groups)) continue;
    for (const group of groups) {
      if (!isRecord(group) || !Array.isArray(group.hooks)) continue;
      const matcher = typeof group.matcher === "string" && group.matcher !== "" ? group.matcher : undefined;
      for (const hook of group.hooks) {
        if (!isRecord(hook)) continue;
        const timeout = typeof hook.timeout === "number" && hook.timeout > 0 ? Math.min(hook.timeout, 600) : 60;
        if (hook.type === "http" && typeof hook.url === "string") {
          const parsed = HookConfig.safeParse({ event, ...(matcher !== undefined ? { matcher } : {}), url: hook.url, timeout });
          if (parsed.success) hooks.push(parsed.data);
          else skipped.push("http hook on " + event + " has an invalid url");
          continue;
        }
        if ((hook.type === "prompt" || hook.type === "agent") && typeof hook.prompt === "string" && hook.prompt !== "") {
          hooks.push({
            event: event as HookEventName,
            ...(matcher !== undefined ? { matcher } : {}),
            command: "",
            prompt: hook.prompt,
            ...(hook.type === "agent" ? { agent: true } : {}),
            ...(typeof hook.model === "string" ? { model: hook.model } : {}),
            timeout,
          });
          continue;
        }
        if (hook.type !== "command" || typeof hook.command !== "string" || hook.command === "") {
          skipped.push("hook of type \"" + String(hook.type) + "\" on " + event + " is not supported yet");
          continue;
        }
        hooks.push({
          event: event as HookEventName,
          ...(matcher !== undefined ? { matcher } : {}),
          command: fill(hook.command),
          timeout,
          shell: true,
          ...(pluginRoot !== undefined ? { pluginRoot } : {}),
        });
      }
    }
  }
  return { hooks, skipped };
}

/** user settings → project settings → project local settings (later wins). */
export function loadHookConfigs(
  dirs: Array<{ base: string; file: string; source: "user" | "project" | "local" }>,
): HookConfig[] {
  const merged: HookConfig[] = [];
  for (const d of dirs) {
    const p = path.join(d.base, d.file);
    try {
      if (!fs.existsSync(p)) continue;
      const doc: unknown = JSON.parse(fs.readFileSync(p, "utf-8"));
      if (!isRecord(doc)) continue;
      merged.push(...normalizeHookSettings(doc.hooks).hooks);
    } catch {
      // an invalid hook file never blocks the session
    }
  }
  return merged;
}

/**
 * Tool-name matcher (spec 4): exact name, `*`, alternation (`Edit|Write`) and
 * regular expressions (`mcp__memory__.*`). A bare `*` or `?` keeps its glob meaning.
 */
export function hookMatcherMatches(matcher: string | undefined, toolName: string): boolean {
  if (matcher === undefined || matcher.length === 0) return true;
  const pattern = matcher.replace(/(?<![.\])\\])\*/g, ".*").replace(/(?<![.\])*+\\])\?/g, ".");
  try {
    return new RegExp("^(?:" + pattern + ")$", "s").test(toolName);
  } catch {
    return matcher === toolName;
  }
}
