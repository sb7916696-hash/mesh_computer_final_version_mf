/**
 * System-prompt assembly (master §7.1 step 1 / spec 10 / spec 6 / spec 12):
 *   identity (DEFAULT_SYSTEM_PROMPT) + active mode instructions + memory
 *   (AGENTS.md) + environment metadata + skill catalog headers. Tool schemas
 *   are filtered by the loop (mode tool filter applies during assembly).
 */
import { execFileSync } from "node:child_process";
import path from "node:path";
import fs from "node:fs";
import os from "node:os";
import { resolveShell } from "../shell.js";
import { analyzeProjectStack, describeStack } from "../context/project-stack.js";
import { DEFAULT_SYSTEM_PROMPT } from "./system-prompt.js";
import { outputStyleSection } from "./output-styles.js";
import { autoMemorySection } from "../context/auto-memory.js";
import { loadMemoryFile } from "../context/memory-files.js";
import { skillCatalogFromBodies, type SkillBody } from "../skills/skills.js";

export type PromptMode = "default" | "acceptEdits" | "plan" | "explore" | "bypass" | string;

/** Mode instructions (§7.1 read-only plan mode per spec 12). */
export const MODE_INSTRUCTIONS: Record<string, string> = {
  default: [
    "# Mode: Build",
    "You may read, edit, and run commands freely within the workspace bounds and this session's permission rules.",
    "Every mutation is checkpointed before it runs; stay local and keep the change small.",
  ].join("\n"),
  acceptEdits: [
    "# Mode: Build (accept edits)",
    "File edits are auto-approved in this mode; commands still follow permission rules.",
    "Prefer Edit/Write over shell rewrites so the checkpoints and diffs stay reviewable.",
  ].join("\n"),
  plan: [
    "# Mode: Plan (research only)",
    "You are in plan mode. Investigate freely (Read, Glob, Grep, read-only commands), but do NOT change the workspace: edits and commands that change things will fail.",
    "Work out what to build, then reply with an implementation plan: the goal, the approach, the files to create or change, the steps in order, risks, and how to check it works.",
    "End your reply with exactly this line: Switch me to Build mode and I'll start building this.",
  ].join("\n"),
  explore: [
    "# Mode: Explore (read only)",
    "You are in explore mode: answer questions, read code, and explain findings. Do not mutate the workspace.",
    "Do not call mutating tools; they will fail. Report findings with concrete file paths and line references.",
  ].join("\n"),
  bypass: [
    "# Mode: Bypass",
    "Permission prompts are disabled for this session. Apply extra care: every mutation is still checkpointed and revertible.",
  ].join("\n"),
};

function head(text: string, limit: number): string {
  return text.length > limit ? text.slice(0, limit) : text;
}

/** Git branch/status snapshot (best-effort; missing git → undefined fields). */
function gitSnapshot(workspaceRoot: string): { branch?: string; status?: string } {
  const opts = { cwd: workspaceRoot, timeout: 5_000, windowsHide: true } as const;
  try {
    const branch = execFileSync("git", ["branch", "--show-current"], { ...opts, encoding: "utf-8", stdio: ["ignore", "pipe", "ignore"] }).trim();
    const status = head(
      execFileSync("git", ["status", "--porcelain"], { ...opts, encoding: "utf-8", stdio: ["ignore", "pipe", "ignore"], maxBuffer: 200 * 1024 }),
      4_000,
    ).trim();
    return { branch: branch !== "" ? branch : undefined, status: status !== "" ? status : undefined };
  } catch {
    return {};
  }
}

export interface EnvMeta {
  workspaceRoot: string;
  os: string;
  shell: string;
  date: string;
  gitBranch?: string;
  gitStatus?: string;
}

/** Environment metadata block (§7.1: OS, shell, root, git, date). */
export function collectEnvMeta(workspaceRoot: string): EnvMeta {
  const git = gitSnapshot(workspaceRoot);
  const platform = process.platform;
  return {
    workspaceRoot: path.resolve(workspaceRoot),
    os: platform === "win32" ? "Windows" : platform === "darwin" ? "macOS" : platform === "linux" ? "Linux" : platform,
    shell: resolveShell().label,
    date: new Date().toISOString().slice(0, 10),
    gitBranch: git.branch,
    gitStatus: git.status,
  };
}

export interface AssemblyOptions {
  workspaceRoot: string;
  mode?: string;
  /** skill catalog bodies (headers advertised per spec 6) */
  skillBodies?: Map<string, SkillBody>;
  /** final user message appended after skills (used by special modes) */
  extraSections?: string[];
  /** skip the default identity block (tests / custom personas) */
  omitIdentity?: boolean;
  /** where user settings live; the real home by default */
  userHome?: string;
}

export interface AssembledPrompt {
  systemPrompt: string;
  memoryPath?: string;
  memoryWarnings: string[];
}

/** Builds the full system prompt for a session/start-of-run. */
export function assembleSystemPrompt(opts: AssemblyOptions): AssembledPrompt {
  const sections: string[] = [];
  if (!opts.omitIdentity) sections.push(DEFAULT_SYSTEM_PROMPT.trimEnd());

  const mode = opts.mode ?? "default";
  const modeBlock = MODE_INSTRUCTIONS[mode] ?? MODE_INSTRUCTIONS["default"] ?? "";
  if (modeBlock !== "") sections.push(modeBlock);

  const memory = loadMemoryFile(opts.workspaceRoot);
  if (memory.expanded !== "") {
    sections.push("# Project memory (AGENTS.md)\n" + memory.expanded);
  }

  const home = opts.userHome ?? os.homedir();
  let userDoc: { outputStyle?: unknown; autoMemory?: unknown } = {};
  try {
    userDoc = JSON.parse(fs.readFileSync(path.join(home, ".harness", "settings.json"), "utf-8")) as typeof userDoc;
  } catch {
    // No user settings yet, or unreadable ones, mean the defaults.
  }
  const notes = userDoc.autoMemory === false ? null : autoMemorySection(opts.workspaceRoot, home);
  if (notes !== null) sections.push(notes);
  const style = outputStyleSection(userDoc.outputStyle, home);
  if (style !== null) sections.push(style);

  const env = collectEnvMeta(opts.workspaceRoot);
  const stackLine = describeStack(analyzeProjectStack(opts.workspaceRoot));
  const envLines = [
    "# Environment",
    "- workspace: " + env.workspaceRoot + " (your working folder; relative paths and every Bash call start here)",
    "- os: " + env.os + " ; shell for the Bash tool: " + env.shell + ". " + resolveShell().guidance,
    "- date: " + env.date,
    ...(stackLine !== null ? ["- project stack: " + stackLine] : []),
    ...(env.gitBranch !== undefined ? ["- git branch: " + env.gitBranch] : []),
    ...(env.gitStatus !== undefined ? ["- git status (porcelain): " + env.gitStatus] : []),
  ];
  sections.push(envLines.join("\n"));

  const skills = opts.skillBodies !== undefined ? skillCatalogFromBodies(opts.skillBodies.values()) : null;
  if (skills !== null) {
    sections.push(
      "# Available skills (use the Skill tool with the exact id to load full instructions)\n" + skills,
    );
  }

  if (opts.extraSections !== undefined) sections.push(...opts.extraSections);

  return { systemPrompt: sections.join("\n\n"), memoryPath: memory.path ?? undefined, memoryWarnings: memory.warnings };
}

/** `/init` starter AGENTS.md template (our own original text). */
export function starterAgentsMd(workspaceRoot: string): string {
  return [
    "# AGENTS.md — " + (path.basename(path.resolve(workspaceRoot)) || "workspace"),
    "",
    "This file is project memory for THE-VEL agents. Keep it short (aim < 200 lines):",
    "the whole text is loaded into every session in this workspace.",
    "",
    "## Commands",
    "- build/test/lint commands agents should prefer (e.g. `npm test`, `npm run build`).",
    "",
    "## Conventions",
    "- language/library-specific style rules that static tools cannot fully capture.",
    "",
    "## Notes",
    "- Import other shared files with a line like `@docs/notes.md` (≤ 20 imports, 100kB each).",
  ].join("\n");
}

/** Writes the starter AGENTS.md unless one already exists. */
export function initAgentsMd(workspaceRoot: string): { created: boolean; file: string } {
  const file = path.join(path.resolve(workspaceRoot), "AGENTS.md");
  if (fs.existsSync(file)) return { created: false, file };
  fs.writeFileSync(file, starterAgentsMd(workspaceRoot), "utf-8");
  return { created: true, file };
}
