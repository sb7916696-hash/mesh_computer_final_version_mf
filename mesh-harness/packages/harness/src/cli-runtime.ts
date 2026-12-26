/**
 * What `thevel run` and the REPL share: finding a provider and model, reading
 * keys, the worktree helper and the terminal status line.
 */
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  OpenAICompatAdapter,
  createDefaultRegistry,
  type ModelInfo,
  type ProviderAdapter,
  type ProviderAuthContext,
  type ProviderId,
} from "@harness-studio/providers";
import type { HarnessRuntimeEvent } from "./loop/runtime-events.js";
import { WorkspaceTrustStore } from "./permissions/workspace-trust.js";

const KEY_ENV: Record<string, string> = {
  "provider:anthropic": "ANTHROPIC_API_KEY",
  "provider:openai": "OPENAI_API_KEY",
  "provider:gemini": "GEMINI_API_KEY",
  "provider:openrouter": "OPENROUTER_API_KEY",
  "provider:zai": "ZAI_API_KEY",
};

/** The key from its environment variable, else the one saved in the app's vault. */
export function cliAuthContext(): ProviderAuthContext {
  return {
    getSecret: async (keyId) => {
      const envName = KEY_ENV[keyId];
      const fromEnv = envName !== undefined ? process.env[envName] : undefined;
      if (fromEnv !== undefined && fromEnv !== "") return fromEnv;
      try {
        const { AsyncEntry } = await import("@napi-rs/keyring");
        return (await new AsyncEntry("HarnessStudio", keyId).getPassword()) ?? null;
      } catch {
        return null;
      }
    },
  };
}

/** The first provider with a key, in a fixed order; Anthropic, whose models are listed from the start, otherwise. */
export async function defaultProviderName(auth: ProviderAuthContext): Promise<string> {
  for (const id of ["anthropic", "openai", "gemini", "openrouter", "zai"]) {
    if ((await auth.getSecret("provider:" + id)) !== null) return id;
  }
  return "anthropic";
}

function readJson(file: string): Record<string, unknown> {
  try {
    const parsed: unknown = JSON.parse(fs.readFileSync(file, "utf-8"));
    return typeof parsed === "object" && parsed !== null && !Array.isArray(parsed) ? (parsed as Record<string, unknown>) : {};
  } catch {
    return {};
  }
}

/** A custom gateway from user settings, or from the folder's if it is trusted. */
function customAdapter(name: string, cwd: string): ProviderAdapter | null {
  const home = os.homedir();
  const docs = [readJson(path.join(home, ".harness", "settings.json"))];
  if (new WorkspaceTrustStore(home).isAllowed(cwd)) docs.push(readJson(path.join(cwd, ".harness", "settings.json")));
  type Profile = {
    baseUrl?: unknown;
    displayName?: unknown;
    contextWindow?: unknown;
    maxOutputTokens?: unknown;
    supportsTools?: unknown;
    supportsVision?: unknown;
    supportsThinking?: unknown;
    headers?: unknown;
    modelIds?: unknown;
    models?: unknown;
    extraBody?: unknown;
  };
  for (const doc of docs.reverse()) {
    const profiles = doc.customProviders as Record<string, Profile> | undefined;
    const profile = profiles?.[name];
    if (typeof profile?.baseUrl === "string") {
      const firstModel = Array.isArray(profile.models) && typeof profile.models[0] === "object" && profile.models[0] !== null
        ? (profile.models[0] as Record<string, unknown>)
        : {};
      const num = (v: unknown): number | undefined => (typeof v === "number" && Number.isFinite(v) ? v : undefined);
      const bool = (v: unknown): boolean | undefined => (typeof v === "boolean" ? v : undefined);
      const str = (v: unknown): string | undefined => (typeof v === "string" && v !== "" ? v : undefined);
      const headers = profile.headers;
      const contextWindow = num(firstModel.contextWindow) ?? num(profile.contextWindow);
      const maxOutputTokens = num(firstModel.maxOutputTokens) ?? num(profile.maxOutputTokens);
      const supportsTools = bool(firstModel.supportsTools) ?? bool(profile.supportsTools);
      const supportsVision = bool(firstModel.supportsVision) ?? bool(profile.supportsVision);
      const supportsThinking = bool(firstModel.supportsThinking) ?? bool(profile.supportsThinking);
      return new OpenAICompatAdapter({
        profile: {
          name,
          baseUrl: profile.baseUrl,
          apiKeyRef: "provider:" + name,
          ...(contextWindow !== undefined ? { contextWindow } : {}),
          ...(maxOutputTokens !== undefined ? { maxOutputTokens } : {}),
          ...(supportsTools !== undefined ? { supportsTools } : {}),
          ...(supportsVision !== undefined ? { supportsVision } : {}),
          ...(supportsThinking !== undefined ? { supportsThinking } : {}),
          ...(isStringRecord(headers) ? { extraHeaders: headers } : {}),
          ...(Array.isArray(profile.modelIds)
            ? { modelIds: profile.modelIds.filter((m): m is string => typeof m === "string") }
            : {}),
          ...(isRecord(profile.extraBody) ? { extraBody: profile.extraBody } : {}),
        },
      });
    }
  }
  return null;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isStringRecord(value: unknown): value is Record<string, string> {
  return isRecord(value) && Object.values(value).every((v) => typeof v === "string");
}

export function resolveCliProvider(name: string, cwd: string): ProviderAdapter {
  const adapter = createDefaultRegistry().get(name as ProviderId) ?? customAdapter(name, cwd);
  if (adapter === null) throw new Error("Unknown provider \"" + name + "\".");
  return adapter;
}

/** The requested model, or the provider's first (free first, so a new key just works). */
export async function resolveCliModel(provider: ProviderAdapter, auth: ProviderAuthContext, wanted?: string): Promise<ModelInfo> {
  const models = (await provider.listModels(auth)).filter((m) => !m.id.endsWith("/*"));
  if (wanted !== undefined) {
    return models.find((m) => m.id === wanted) ?? {
      provider: provider.id,
      id: wanted,
      contextWindow: 128_000,
      maxOutputTokens: 0,
      supportsVision: false,
      supportsTools: true,
      supportsThinking: false,
      source: "config",
    };
  }
  const usable = models.filter((m) => m.supportsTools);
  const model = usable.find((m) => /\(free\)\s*$/i.test(m.displayName ?? "")) ?? usable[0] ?? models[0];
  if (model === undefined) throw new Error("Provider " + provider.id + " returned no models. Pass --model.");
  return model;
}

/** Creates or reuses `.worktrees/<name>` on branch `thevel/<name>`; returns its path. */
export function ensureWorktree(cwd: string, name: string): string {
  if (!/^[\w.-]+$/.test(name)) throw new Error("Invalid worktree name: " + name);
  const target = path.join(path.resolve(cwd), ".worktrees", name);
  if (fs.existsSync(target)) return target;
  const git = (args: string[]): ReturnType<typeof spawnSync> =>
    spawnSync("git", ["-C", path.resolve(cwd), ...args], { encoding: "utf-8", windowsHide: true });
  let res = git(["worktree", "add", "-b", "thevel/" + name, target]);
  if (res.status !== 0) res = git(["worktree", "add", target, "thevel/" + name]);
  if (res.status !== 0) throw new Error("Could not create a worktree: " + String(res.stderr).trim().slice(0, 300));
  return target;
}

/** Names of the worktrees this tool created under `.worktrees/`. */
export function listWorktrees(cwd: string): string[] {
  const root = path.join(path.resolve(cwd), ".worktrees");
  if (!fs.existsSync(root)) return [];
  return fs.readdirSync(root, { withFileTypes: true }).filter((e) => e.isDirectory()).map((e) => e.name).sort();
}

/**
 * Removes `.worktrees/<name>` with `git worktree remove`, then deletes the
 * `thevel/<name>` branch. The branch delete is best-effort: the worktree is
 * the thing the caller asked to remove.
 */
export function removeWorktree(cwd: string, name: string, force = false): string {
  if (!/^[\w.-]+$/.test(name)) throw new Error("Invalid worktree name: " + name);
  const repo = path.resolve(cwd);
  const target = path.join(repo, ".worktrees", name);
  const git = (args: string[]): ReturnType<typeof spawnSync> =>
    spawnSync("git", ["-C", repo, ...args], { encoding: "utf-8", windowsHide: true });
  if (!fs.existsSync(target)) throw new Error("No worktree named " + name + " in " + repo);
  const res = git(["worktree", "remove", ...(force ? ["--force"] : []), target]);
  if (res.status !== 0) {
    throw new Error("Could not remove the worktree: " + String(res.stderr).trim().slice(0, 300) + " (use --force to discard uncommitted work)");
  }
  git(["branch", "-D", "thevel/" + name]);
  return target;
}

const RING_FRAMES = ["◐", "◓", "◑", "◒"];
const QUILL_FRAMES = ["✎ ", " ✎", "  ✎", " ✎"];
const WRITING_TOOLS = new Set(["Write", "Edit", "MultiEdit", "NotebookEdit"]);

/** One animated status line on an interactive terminal. */
export class TerminalSpinner {
  private timer: ReturnType<typeof setInterval> | null = null;
  private label = "";
  private frame = 0;

  /** Returns false on a non-interactive terminal, where callers log instead. */
  update(e: HarnessRuntimeEvent): boolean {
    if (process.stderr.isTTY !== true) return false;
    if (e.type === "turn.completed") {
      this.stop();
      return true;
    }
    if (e.type === "tool_call.started") this.label = e.toolName;
    else if (e.type === "message.delta") this.label = "Writing a reply";
    else if (e.type === "thinking.delta" || e.type === "turn.started") this.label = "Thinking";
    if (this.timer === null) {
      this.timer = setInterval(() => {
        this.frame += 1;
        const writing = WRITING_TOOLS.has(this.label) || this.label === "Writing a reply";
        const frames = writing ? QUILL_FRAMES : RING_FRAMES;
        process.stderr.write("\r\x1b[K" + (frames[this.frame % frames.length] ?? "") + " " + this.label + "…");
      }, 120);
      this.timer.unref();
    }
    return true;
  }

  stop(): void {
    if (this.timer !== null) clearInterval(this.timer);
    this.timer = null;
    if (process.stderr.isTTY === true) process.stderr.write("\r\x1b[K");
  }
}
