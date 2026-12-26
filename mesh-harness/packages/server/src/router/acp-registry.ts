/**
 * How to start any listed coding agent in ACP mode, from the official ACP registry
 * (https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json, 45 agents on 2026-11-09),
 * not from code written per agent.
 *
 * Each registry entry gives its launch as an npm package (`npx <package> <args>`), a uv package
 * (`uvx <package> <args>`), or a platform binary (`./goose acp`). THE-VEL uses an entry only when
 * that agent is already installed here: its binary on PATH, or its npm package installed globally
 * (the package's own `bin` names it). It never downloads an agent or adapter by itself: that would
 * install software without the user's say-so.
 *
 * A snapshot ships with THE-VEL (acp-registry.json) and is refreshed from the registry at most
 * once a day into ~/.harness/acp-registry.json, so new agents and changed flags arrive by themselves.
 */
import { execFile } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

const run = promisify(execFile);
const REGISTRY_URL = "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";
const REFRESH_MS = 24 * 60 * 60_000;

export interface RegistryAgent {
  id: string;
  name: string;
  npx?: { package: string; args: string[] };
  uvx?: { package: string; args: string[] };
  binary?: { cmd: string; args: string[] };
}

/** An installed agent and the command that starts it in ACP mode. */
export interface LocalAcpAgent {
  registryId: string;
  name: string;
  /** The program's name as found (for matching with known agents). */
  command: string;
  file: string;
  args: string[];
  via: "binary" | "npm" | "uvx";
}

function cachePath(): string {
  return path.join(os.homedir(), ".harness", "acp-registry.json");
}

function bundled(): RegistryAgent[] {
  const here = path.dirname(fileURLToPath(import.meta.url));
  for (const p of [path.join(here, "..", "acp-registry.json"), path.join(here, "..", "..", "src", "acp-registry.json")]) {
    try {
      return (JSON.parse(fs.readFileSync(p, "utf8")) as { agents: RegistryAgent[] }).agents;
    } catch { /* next */ }
  }
  return [];
}

/** The registry's entries reduced to what THE-VEL needs, for this platform. */
export function simplify(raw: { agents?: Array<Record<string, unknown>> }, platform = process.platform): RegistryAgent[] {
  const plat = platform === "win32" ? "windows-x86_64" : platform === "darwin" ? "darwin-aarch64" : "linux-x86_64";
  return (raw.agents ?? []).flatMap((a) => {
    const d = (a.distribution ?? {}) as { npx?: { package: string; args?: string[] }; uvx?: { package: string; args?: string[] }; binary?: Record<string, { cmd: string; args?: string[] }> };
    if (typeof a.id !== "string") return [];
    const e: RegistryAgent = { id: a.id, name: typeof a.name === "string" ? a.name : a.id };
    if (d.npx !== undefined) e.npx = { package: d.npx.package.replace(/@[^@/]+$/, ""), args: d.npx.args ?? [] };
    if (d.uvx !== undefined) e.uvx = { package: d.uvx.package.replace(/[=@].*$/, ""), args: d.uvx.args ?? [] };
    if (d.binary !== undefined) {
      const b = d.binary[plat] ?? Object.values(d.binary)[0];
      if (b !== undefined) e.binary = { cmd: b.cmd, args: b.args ?? [] };
    }
    return [e];
  });
}

/** The registry: the cached copy when fresh, else the bundled snapshot (a refresh runs behind). */
export function loadRegistry(): RegistryAgent[] {
  try {
    const cached = JSON.parse(fs.readFileSync(cachePath(), "utf8")) as { at: number; agents: RegistryAgent[] };
    if (Date.now() - cached.at > REFRESH_MS) void refreshRegistry();
    if (cached.agents.length > 0) return cached.agents;
  } catch {
    void refreshRegistry();
  }
  return bundled();
}

let refreshing: Promise<void> | null = null;
export function refreshRegistry(): Promise<void> {
  if (process.env.VITEST !== undefined) return Promise.resolve();
  refreshing ??= (async () => {
    try {
      const res = await fetch(REGISTRY_URL, { signal: AbortSignal.timeout(20_000) });
      if (!res.ok) return;
      const agents = simplify((await res.json()) as { agents?: Array<Record<string, unknown>> });
      if (agents.length === 0) return;
      fs.mkdirSync(path.dirname(cachePath()), { recursive: true });
      fs.writeFileSync(cachePath(), JSON.stringify({ at: Date.now(), source: REGISTRY_URL, agents }, null, 1));
    } catch { /* offline: the snapshot stays */ }
  })().finally(() => {
    refreshing = null;
  });
  return refreshing;
}

/** The program name in a registry command: "./goose-package\goose.exe" → "goose". */
export function commandName(cmd: string): string {
  return path.basename(cmd.replace(/\\/g, "/")).replace(/\.(exe|cmd|bat|par)$/i, "");
}

/** The bin names an npm package installs, from its own package.json in the global folder. */
function npmBins(globalRoot: string, pkg: string): string[] {
  try {
    const j = JSON.parse(fs.readFileSync(path.join(globalRoot, ...pkg.split("/"), "package.json"), "utf8")) as { name?: string; bin?: string | Record<string, string> };
    if (typeof j.bin === "string") return [(j.name ?? pkg).split("/").pop()!];
    return Object.keys(j.bin ?? {});
  } catch {
    return [];
  }
}

let globalRootCache: Promise<string | null> | null = null;
function npmGlobalRoot(): Promise<string | null> {
  globalRootCache ??= run(process.platform === "win32" ? "npm.cmd" : "npm", ["root", "-g"], { encoding: "utf-8", windowsHide: true, timeout: 20_000, shell: process.platform === "win32" })
    .then(({ stdout }) => String(stdout).trim() || null)
    .catch(() => null);
  return globalRootCache;
}

/**
 * Every registry agent that is installed here, with its ACP command. `which` finds a program on
 * PATH (the same lookup THE-VEL uses for every agent).
 */
export async function localAcpAgents(which: (command: string) => Promise<string | null>, registry: RegistryAgent[] = loadRegistry()): Promise<LocalAcpAgent[]> {
  const out: LocalAcpAgent[] = [];
  const root = await npmGlobalRoot();
  for (const a of registry) {
    let found: LocalAcpAgent | null = null;
    if (a.binary !== undefined) {
      const name = commandName(a.binary.cmd);
      const file = await which(name);
      if (file !== null) found = { registryId: a.id, name: a.name, command: name, file, args: a.binary.args, via: "binary" };
    }
    if (found === null && a.npx !== undefined && root !== null) {
      for (const bin of npmBins(root, a.npx.package)) {
        const file = await which(bin);
        if (file !== null) {
          found = { registryId: a.id, name: a.name, command: bin, file, args: a.npx.args, via: "npm" };
          break;
        }
      }
    }
    if (found === null && a.uvx !== undefined) {
      const file = await which(a.uvx.package);
      if (file !== null) found = { registryId: a.id, name: a.name, command: a.uvx.package, file, args: a.uvx.args, via: "uvx" };
    }
    if (found !== null) out.push(found);
  }
  return out;
}

/**
 * Registry entries that are ACP adapters for another agent (they wrap a CLI that has no ACP mode
 * of its own): adapter id → the agent it serves. From the registry's own descriptions
 * ("ACP wrapper for …"), kept as data.
 */
export const ADAPTER_FOR: Record<string, string> = { "claude-acp": "claude-code", "codex-acp": "codex", "amp-acp": "amp", "pi-acp": "pi" };
