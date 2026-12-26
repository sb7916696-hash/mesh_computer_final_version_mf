/**
 * Finds every AI app on this machine and says, for each one, how THE-VEL can reach it and
 * why not when it can't.
 *
 * Detection is generic: uninstall entries, App Paths, Start Menu shortcuts (resolved to
 * their targets), install folders, PATH, npm globals, config folders and running processes
 * are all read, then matched against `app-registry.json` by keywords. Anything AI-like that
 * no entry claims is still listed, as an unrecognized candidate, so an app the registry
 * doesn't know is never silently skipped.
 *
 * Finding an app doesn't make it connected. "Connected" needs proof from this session: a
 * CLI that streamed a reply to a test prompt, or a local server that answered.
 */
import { execFile, spawn } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { promisify } from "node:util";
import registryJson from "./app-registry.json" with { type: "json" };
import { killTree } from "@harness-studio/harness";
import { agentEnv, CLI_AGENTS, findCliAgents, type FoundCliAgent } from "./agents.js";

const run = promisify(execFile);

export type AppKind = "cli" | "gui" | "both" | "runtime";
export type ReasonCode =
  | "CONNECTED"
  | "READY_NOT_TESTED"
  | "NOT_INSTALLED_BUT_REFERENCED"
  | "INSTALLED_NOT_ON_PATH"
  | "NOT_LOGGED_IN"
  | "GUI_ONLY_NO_PROGRAMMATIC_INTERFACE"
  | "MCP_CONFIG_NOT_FOUND"
  | "HEADLESS_COMMAND_FAILED"
  | "QUOTA_REACHED"
  | "MODEL_NOT_AVAILABLE"
  | "PORT_UNREACHABLE"
  | "TIMEOUT"
  | "UNRECOGNIZED_CANDIDATE";

export type Transport = "CLI-ACP" | "LOCAL-HTTP" | "CLI-HEADLESS" | "MCP-WORKER" | "ASSISTED";

export interface RegistryApp {
  id: string;
  name: string;
  kind: AppKind;
  match: string[];
  exclude?: string[];
  /** The id of its command-line agent in CLI_AGENTS, when it has one. */
  cli?: string;
  /** The id of its MCP settings file in MCP_APPS, when it has one. */
  mcpApp?: string;
  localHttp?: { url: string; start: string };
  /** A daily allowance of time that starts on the first prompt, such as Freebuff's hour. */
  quotaWindow?: { minutes: number; resets: "daily"; startsOn: "first-prompt" };
  notes?: string;
  verified?: string;
}

export const APP_REGISTRY = registryJson.apps as RegistryApp[];
const KEYWORDS: string[] = registryJson.keywords;
/** Helper programs and leftovers (updaters, half-finished updates) that aren't apps of their own. */
const IGNORE: string[] = registryJson.ignore;

export interface Evidence {
  source: string;
  detail: string;
}

export interface WayResult {
  way: Transport;
  result: "ok" | "failed" | "not tried" | "not available";
  detail: string;
}

export interface DiscoveredApp {
  id: string;
  name: string;
  kind: AppKind;
  path: string | null;
  running: boolean;
  /** Where it was found, for the old UI line. */
  sources: string[];
  evidence: Evidence[];
  /** How THE-VEL reaches it, best working first. */
  transport: Transport | null;
  status: "connected" | "ready" | "needs attention" | "not connectable" | "candidate";
  reasonCode: ReasonCode;
  humanReason: string;
  fixHint: string;
  ways: WayResult[];
  /** Its command-line agent, when it has one. */
  cli?: { id: string; path: string; offPath: boolean };
  /** Proof from this session, when it was tested. */
  handshake?: Handshake;
}

export interface Handshake {
  ok: boolean;
  at: number;
  ms: number;
  pid: number | null;
  model: string | null;
  excerpt: string;
  error?: string;
}

export interface ScanProgress {
  step: string;
  done: number;
  total: number;
}

export interface ScanOptions {
  env?: NodeJS.ProcessEnv;
  home?: string;
  /** Leave out the registry, shortcut, npm and process probes (tests). */
  filesOnly?: boolean;
  /** Paths the user added by hand. */
  extraPaths?: string[];
  /** Results of connection tests from this session, by app id. */
  handshakes?: Map<string, Handshake>;
}

function listDir(dir: string): string[] {
  try {
    return fs.readdirSync(dir).map((name) => path.join(dir, name));
  } catch {
    return [];
  }
}

async function powershellJson<T>(script: string): Promise<T[]> {
  if (process.platform !== "win32") return [];
  try {
    const { stdout } = await run("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", script + " | ConvertTo-Json -Depth 3 -Compress"], { encoding: "utf-8", windowsHide: true, timeout: 30_000, maxBuffer: 16_000_000 });
    const text = stdout.trim();
    if (text === "") return [];
    const parsed = JSON.parse(text) as T | T[];
    return Array.isArray(parsed) ? parsed : [parsed];
  } catch {
    return [];
  }
}

interface Found {
  where: string;
  /** What is matched against keywords: a name, folder or path. */
  text: string;
  file: string | null;
  running?: boolean;
}

/** Uninstall entries (both registry views, machine and user) and App Paths. */
async function fromRegistry(): Promise<Found[]> {
  const rows = await powershellJson<{ DisplayName?: string | null; InstallLocation?: string | null; DisplayIcon?: string | null; Publisher?: string | null }>(
    "Get-ItemProperty 'HKLM:\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\*','HKLM:\\Software\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\*','HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\*' -ErrorAction SilentlyContinue | Where-Object { $_.DisplayName } | Select-Object DisplayName, InstallLocation, DisplayIcon, Publisher",
  );
  const apps = await powershellJson<{ PSChildName?: string | null; "(default)"?: string | null }>(
    "Get-ItemProperty 'HKLM:\\Software\\Microsoft\\Windows\\CurrentVersion\\App Paths\\*','HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\App Paths\\*' -ErrorAction SilentlyContinue | Select-Object PSChildName, '(default)'",
  );
  const exeOf = (icon?: string | null) => (typeof icon !== "string" ? null : icon.replace(/,\s*-?\d+$/, "").replace(/^"|"$/g, "")) || null;
  return [
    ...rows.map((r) => ({ where: "uninstall entry", text: [r.DisplayName, r.InstallLocation, r.DisplayIcon, r.Publisher].filter(Boolean).join(" | "), file: exeOf(r.DisplayIcon) ?? r.InstallLocation ?? null })),
    ...apps.map((a) => ({ where: "App Paths", text: [a.PSChildName, a["(default)"]].filter(Boolean).join(" | "), file: a["(default)"] ?? null })),
  ];
}

/** Start Menu shortcuts, resolved to what they open. */
async function fromShortcuts(env: NodeJS.ProcessEnv): Promise<Found[]> {
  const roaming = env.APPDATA ?? path.join(os.homedir(), "AppData", "Roaming");
  const roots = [path.join(roaming, "Microsoft", "Windows", "Start Menu", "Programs"), path.join(env.ProgramData ?? "C:\\ProgramData", "Microsoft", "Windows", "Start Menu", "Programs")];
  const rows = await powershellJson<{ Name: string | null; Target: string | null }>(
    "$s = New-Object -ComObject WScript.Shell; Get-ChildItem " + roots.map((r) => "'" + r.replace(/'/g, "''") + "'").join(",") + " -Recurse -Filter *.lnk -ErrorAction SilentlyContinue | ForEach-Object { [pscustomobject]@{ Name = $_.FullName; Target = $s.CreateShortcut($_.FullName).TargetPath } }",
  );
  return rows.filter((r) => typeof r.Name === "string").map((r) => ({ where: "Start Menu", text: r.Name + " | " + (r.Target ?? ""), file: r.Target || null }));
}

async function fromNpm(): Promise<Found[]> {
  try {
    const { stdout } = await run(process.platform === "win32" ? "npm.cmd" : "npm", ["ls", "-g", "--depth=0", "--json"], { encoding: "utf-8", windowsHide: true, timeout: 30_000, shell: process.platform === "win32" });
    const deps = (JSON.parse(stdout) as { dependencies?: Record<string, { version?: string }> }).dependencies ?? {};
    return Object.entries(deps).map(([name, info]) => ({ where: "npm global", text: name + "@" + (info.version ?? "?"), file: null }));
  } catch {
    return [];
  }
}

async function fromProcesses(): Promise<Found[]> {
  try {
    if (process.platform === "win32") {
      const { stdout } = await run("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", "Get-Process | Where-Object { $_.Path } | ForEach-Object { $_.Path } | Sort-Object -Unique"], { encoding: "utf-8", windowsHide: true, timeout: 15_000, maxBuffer: 8_000_000 });
      return stdout.split(/\r?\n/).map((p) => p.trim()).filter(Boolean).map((p) => ({ where: "running", text: p, file: p, running: true }));
    }
    const { stdout } = await run("ps", ["-eo", "comm="], { encoding: "utf-8", timeout: 10_000 });
    return stdout.split("\n").map((p) => p.trim()).filter(Boolean).map((p) => ({ where: "running", text: p, file: null, running: true }));
  } catch {
    return [];
  }
}

/** Install folders, config folders and PATH: plain file listings. */
function fromFolders(env: NodeJS.ProcessEnv, home: string, extraPaths: string[]): Found[] {
  const local = env.LOCALAPPDATA ?? path.join(home, "AppData", "Local");
  const roaming = env.APPDATA ?? path.join(home, "AppData", "Roaming");
  const out: Found[] = [];
  const add = (where: string, entries: string[]) => entries.forEach((e) => out.push({ where, text: e, file: e }));
  if (process.platform === "win32" || env.LOCALAPPDATA !== undefined) {
    add("install folder", [...listDir(local), ...listDir(path.join(local, "Programs"))]);
    add("Program Files", [...listDir(env.ProgramFiles ?? "C:\\Program Files"), ...listDir(env["ProgramFiles(x86)"] ?? "C:\\Program Files (x86)")]);
    add("app data", listDir(roaming));
    add("Store apps", listDir(path.join(local, "Microsoft", "WindowsApps")));
  }
  if (process.platform === "darwin") add("Applications", [...listDir("/Applications"), ...listDir(path.join(home, "Applications"))]);
  if (process.platform === "linux") add("applications", [...listDir("/usr/share/applications"), ...listDir(path.join(home, ".local", "share", "applications")), ...listDir("/opt")]);
  // Dot-folders in the home folder are where most agents keep settings; a few keep binaries there too.
  add("home config", listDir(home).filter((p) => path.basename(p).startsWith(".")));
  add("home config", ["bin"].flatMap((b) => listDir(path.join(home, ".gemini", b))));
  add("PATH", (env.PATH ?? env.Path ?? "").split(path.delimiter).filter(Boolean).flatMap((dir) => listDir(dir).filter((f) => process.platform !== "win32" || /\.(exe|cmd)$/i.test(f))));
  add("added by you", extraPaths);
  return out;
}

const lower = (s: string) => s.toLowerCase();

export function matchApp(text: string, apps: RegistryApp[] = APP_REGISTRY): RegistryApp | undefined {
  // A folder path ends in a separator for matching, so "\programs\antigravity\\" finds the folder itself.
  const t = lower(text) + "\\";
  return apps.find((app) => !(app.exclude ?? []).some((piece) => t.includes(piece)) && app.match.some((piece) => t.includes(piece)));
}

/** True for something that looks like an AI app though no registry entry claims it. */
export function looksLikeAi(text: string): string | null {
  const name = lower(path.basename(text.split(" | ")[0] ?? text));
  for (const word of KEYWORDS) {
    if (word.length <= 3 ? new RegExp("(^|[^a-z])" + word + "([^a-z]|$)").test(name) : name.includes(word)) return word;
  }
  return null;
}

/** Folders and files that only hold settings or caches, so they don't count as an install. */
const isConfigOnly = (f: Found) => f.where === "home config" || f.where === "app data";

/** The coding agents the last scan found, so callers don't look for them again. */
export let lastAgents: FoundCliAgent[] = [];

export async function scanDesktopApps(onProgress: (p: ScanProgress) => void = () => undefined, options: ScanOptions = {}): Promise<DiscoveredApp[]> {
  const env = options.env ?? process.env;
  const home = options.home ?? os.homedir();
  // The system probes are slow (PowerShell, npm), so they run side by side.
  const probes: Array<[string, () => Promise<Found[]> | Found[]]> = [
    ["install folders and PATH", () => fromFolders(env, home, options.extraPaths ?? [])],
    ...(options.filesOnly === true
      ? []
      : ([
          ["the uninstall registry", fromRegistry],
          ["Start Menu shortcuts", () => fromShortcuts(env)],
          ["npm global packages", fromNpm],
          ["running programs", fromProcesses],
        ] as Array<[string, () => Promise<Found[]>]>)),
  ];
  const total = probes.length + 2;
  let done = 0;
  const pending = new Set(probes.map(([name]) => name));
  const report = () => onProgress({ step: "Reading " + [...pending].join(", "), done, total });
  report();
  const agentsPromise = options.filesOnly === true ? Promise.resolve([] as FoundCliAgent[]) : findCliAgents();
  const lists = await Promise.all(probes.map(async ([name, probe]) => {
    const out = await probe();
    pending.delete(name);
    done++;
    if (pending.size > 0) report();
    return out;
  }));
  const found: Found[] = lists.flat();
  onProgress({ step: "Checking coding agents", done, total });
  const agents = await agentsPromise;
  lastAgents = agents;
  onProgress({ step: "Diagnosing", done: total - 1, total });

  const byId = new Map<string, { app: RegistryApp; hits: Found[] }>();
  const candidates = new Map<string, Found[]>();
  for (const f of found) {
    const app = matchApp(f.text);
    if (app !== undefined) {
      const entry = byId.get(app.id) ?? { app, hits: [] };
      entry.hits.push(f);
      byId.set(app.id, entry);
      continue;
    }
    if (isConfigOnly(f) || f.where === "npm global" && CLI_AGENTS.some((d) => d.commands.some((c) => f.text.includes(c)))) continue;
    const word = looksLikeAi(f.text);
    if (word !== null && f.where !== "running" && f.where !== "PATH" && !IGNORE.some((piece) => lower(f.text.split(" | ")[0] ?? "").includes(piece))) {
      const key = lower(path.basename(f.file ?? f.text.split(" | ")[0] ?? f.text)).replace(/\.(exe|lnk|cmd)$/, "");
      candidates.set(key, [...(candidates.get(key) ?? []), f]);
    }
  }

  const results: DiscoveredApp[] = [];
  for (const { app, hits } of byId.values()) results.push(diagnose(app, hits, agents, options.handshakes));
  // Every command-line agent is its own entry, next to any desktop app of the same vendor.
  for (const agent of agents) results.push(diagnoseCli(agent, options.handshakes?.get(agent.id)));
  for (const [key, hits] of candidates) {
    if (results.some((r) => lower(r.name).includes(key) || key.includes(r.id))) continue;
    const first = hits[0]!;
    results.push({
      id: "candidate:" + key,
      name: first.text.split(" | ")[0]!.split(/[\\/]/).pop()!.replace(/\.(lnk|exe)$/i, ""),
      kind: "gui",
      path: first.file,
      running: false,
      sources: [...new Set(hits.map((h) => h.where))],
      evidence: hits.slice(0, 4).map((h) => ({ source: h.where, detail: h.text })),
      transport: null,
      status: "candidate",
      reasonCode: "UNRECOGNIZED_CANDIDATE",
      humanReason: "This looks like an AI app (its name contains \"" + looksLikeAi(first.text) + "\"), but THE-VEL doesn't know how to talk to it.",
      fixHint: "If it is an AI coding agent, add it to app-registry.json (or use Add app by path) with its CLI or MCP details, then rescan.",
      ways: [],
    });
  }
  onProgress({ step: "Done", done: total, total });
  return results.sort((a, b) => statusRank(a) - statusRank(b) || a.name.localeCompare(b.name));
}

const statusRank = (a: DiscoveredApp) => ["connected", "ready", "needs attention", "not connectable", "candidate"].indexOf(a.status);

function evidenceOf(hits: Found[]): Evidence[] {
  const seen = new Set<string>();
  return hits.filter((h) => {
    const key = h.where + h.text;
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  }).slice(0, 8).map((h) => ({ source: h.where, detail: h.text }));
}

/** For an install folder, the program in it named most like the app. */
function programIn(dir: string, appName: string): string | null {
  let entries: string[];
  try {
    if (!fs.statSync(dir).isDirectory()) return dir;
    entries = fs.readdirSync(dir).filter((n) => /.exe$/i.test(n) && !/^uninstall|update|helper|crashpad/i.test(n));
  } catch {
    return dir;
  }
  const want = lower(appName).replace(/[^a-z0-9]/g, "");
  const named = entries.find((n) => lower(n).replace(/.exe$/, "").replace(/[^a-z0-9]/g, "") === want) ?? entries.find((n) => want.includes(lower(n).replace(/.exe$/, "").replace(/[^a-z0-9]/g, "")));
  return named !== undefined ? path.join(dir, named) : entries.length === 1 ? path.join(dir, entries[0]!) : dir;
}

function bestFile(hits: Found[]): string | null {
  const real = hits.filter((h) => !isConfigOnly(h) && h.file !== null);
  // The uninstall entry's icon is the app's main program; a helper in its folder is not.
  const exe = (h: Found) => /\.exe$/i.test(h.file!);
  return (real.find((h) => h.where === "uninstall entry" && exe(h)) ?? real.find((h) => h.where === "Start Menu" && exe(h)) ?? real.find(exe) ?? real[0])?.file ?? null;
}

function cliWays(agent: FoundCliAgent, shake: Handshake | undefined): WayResult[] {
  const tested = shake === undefined ? "not tried" : shake.ok ? "ok" : "failed";
  return [
    { way: "CLI-ACP", result: agent.acp ? (tested === "not tried" ? "not tried" : tested) : "not available", detail: agent.acp ? "Speaks ACP" : "Its help lists no ACP mode" },
    { way: "CLI-HEADLESS", result: agent.ready ? (agent.acp ? "not tried" : tested) : "not available", detail: agent.ready ? "One-shot prompt mode found in --help" : agent.problem ?? "No one-shot mode" },
  ];
}

function fromHandshake(shake: Handshake): Pick<DiscoveredApp, "status" | "reasonCode" | "humanReason" | "fixHint"> {
  if (shake.ok) return { status: "connected", reasonCode: "CONNECTED", humanReason: "Answered a test prompt " + Math.round(shake.ms / 1000) + "s after it was sent" + (shake.model !== null ? ", on " + shake.model : "") + ".", fixHint: "" };
  const e = shake.error ?? "";
  if (/not logged in|log ?in|sign ?in|authenticat|unauthori/i.test(e)) return { status: "needs attention", reasonCode: "NOT_LOGGED_IN", humanReason: "It isn't signed in: " + e.slice(0, 160), fixHint: "Open a terminal, run the agent once and sign in, then press Test connection again." };
  if (/quota|rate limit|usage limit|exceeded|429/i.test(e)) return { status: "needs attention", reasonCode: "QUOTA_REACHED", humanReason: "Its account has no quota left: " + e.slice(0, 160), fixHint: "Wait for the quota to reset, or use another model in that app." };
  if (/unrecognized_model|unknown model|model not found|invalid model|model .* (?:isn't|is not) (?:available|supported)/i.test(e)) {
    const model = /"model"\s*:\s*"([^"]+)"/.exec(e)?.[1];
    return { status: "needs attention", reasonCode: "MODEL_NOT_AVAILABLE", humanReason: "It is set to a model it won't run" + (model !== undefined ? ": " + model : "") + ".", fixHint: "Open the agent in a terminal and pick one of its own models (for Claude Code: /model), or remove the setting that changed its model, then press Test connection again." };
  }
  if (/timed out|timeout/i.test(e)) return { status: "needs attention", reasonCode: "TIMEOUT", humanReason: "It didn't answer in time.", fixHint: "Try again; if it keeps happening, run it once in a terminal to see what it is waiting for." };
  return { status: "needs attention", reasonCode: "HEADLESS_COMMAND_FAILED", humanReason: "The test prompt failed: " + e.slice(0, 200), fixHint: "Run the agent once in a terminal to see the full error." };
}

function diagnoseCli(agent: FoundCliAgent, shake: Handshake | undefined, base?: Partial<DiscoveredApp>): DiscoveredApp {
  const ways = cliWays(agent, shake);
  const transport: Transport = agent.acp ? "CLI-ACP" : "CLI-HEADLESS";
  const offPath = agent.offPath === true;
  let verdict: Pick<DiscoveredApp, "status" | "reasonCode" | "humanReason" | "fixHint">;
  if (shake !== undefined) verdict = fromHandshake(shake);
  else if (!agent.ready) verdict = { status: "needs attention", reasonCode: "HEADLESS_COMMAND_FAILED", humanReason: agent.problem ?? "Its help doesn't list the flags THE-VEL needs.", fixHint: "Update it to a newer version, then rescan." };
  else if (offPath) verdict = { status: "ready", reasonCode: "INSTALLED_NOT_ON_PATH", humanReason: "Found at " + agent.path + ", which isn't on PATH. THE-VEL runs it from there.", fixHint: "Optional: add " + path.dirname(agent.path) + " to PATH so terminals find it too. Press Test connection to prove it answers." };
  else verdict = { status: "ready", reasonCode: "READY_NOT_TESTED", humanReason: "Installed, and its help lists the " + (agent.acp ? "ACP" : "one-shot") + " mode. Not tested in this session yet.", fixHint: "Press Test connection: it sends a one-line prompt using the agent's own login." };
  return {
    id: agent.id,
    name: agent.name,
    kind: "cli",
    path: agent.path,
    running: false,
    sources: [offPath ? "install folder" : "PATH"],
    evidence: [{ source: offPath ? "install folder" : "PATH", detail: agent.path }],
    transport,
    ways,
    cli: { id: agent.id, path: agent.path, offPath },
    ...(shake !== undefined ? { handshake: shake } : {}),
    ...base,
    ...verdict,
  };
}

function diagnose(app: RegistryApp, hits: Found[], agents: FoundCliAgent[], handshakes?: Map<string, Handshake>): DiscoveredApp {
  const installed = hits.some((h) => !isConfigOnly(h));
  const file = bestFile(hits);
  const base = {

    id: app.id,
    name: app.name,
    kind: app.kind,
    path: file === null ? null : programIn(file, app.name),
    running: hits.some((h) => h.running === true),
    sources: [...new Set(hits.map((h) => h.where))],
    evidence: evidenceOf(hits),
  };
  const agent = app.cli === undefined ? undefined : agents.find((a) => a.id === app.cli);
  const cliNote = agent !== undefined ? " Its command-line agent, " + agent.name + ", is listed separately and can take prompts with the same login." : "";
  if (!installed) {
    return { ...base, transport: null, ways: [], status: "not connectable", reasonCode: "NOT_INSTALLED_BUT_REFERENCED", humanReason: "Its settings folder exists, but the app itself wasn't found.", fixHint: "Reinstall it, or use Add app by path if it lives somewhere unusual." };
  }
  if (app.localHttp !== undefined) {
    const shake = handshakes?.get(app.id);
    const ways: WayResult[] = [{ way: "LOCAL-HTTP", result: shake === undefined ? "not tried" : shake.ok ? "ok" : "failed", detail: app.localHttp.url }];
    if (shake?.ok === true) return { ...base, transport: "LOCAL-HTTP", ways, handshake: shake, status: "connected", reasonCode: "CONNECTED", humanReason: "Its local server answered at " + app.localHttp.url + ".", fixHint: "" };
    if (shake !== undefined) return { ...base, transport: "LOCAL-HTTP", ways, handshake: shake, status: "needs attention", reasonCode: "PORT_UNREACHABLE", humanReason: "Nothing answered at " + app.localHttp.url + ".", fixHint: app.localHttp.start };
    return { ...base, transport: "LOCAL-HTTP", ways, status: "ready", reasonCode: "READY_NOT_TESTED", humanReason: "Installed. Its local server is at " + app.localHttp.url + " when running.", fixHint: "Press Test connection to check it is running." };
  }
  const ways: WayResult[] = [
    { way: "CLI-HEADLESS", result: "not available", detail: "No command-line agent found for it" },
    { way: "MCP-WORKER", result: app.mcpApp !== undefined ? "not tried" : "not available", detail: app.mcpApp !== undefined ? "It can call THE-VEL over MCP and pull tasks" : "No MCP settings known for it" },
    { way: "ASSISTED", result: "not tried", detail: "Copy a task into it and paste the answer back" },
  ];
  if (app.mcpApp !== undefined) {
    return { ...base, transport: "MCP-WORKER", ways, status: "not connectable", reasonCode: "GUI_ONLY_NO_PROGRAMMATIC_INTERFACE", humanReason: "A desktop app with no prompt interface. It can work for THE-VEL by calling its MCP server, using the app's own model." + cliNote, fixHint: "Use Connect all (MCP) below, restart " + app.name + ", and tell it to pull tasks from THE-VEL." };
  }
  return { ...base, transport: "ASSISTED", ways, status: "not connectable", reasonCode: "GUI_ONLY_NO_PROGRAMMATIC_INTERFACE", humanReason: (agent !== undefined ? "The desktop app itself has no prompt interface." : "A desktop app with no command line, local server or MCP settings that THE-VEL could find" + (app.verified !== undefined ? " (checked: " + app.verified + ")" : "") + ".") + cliNote, fixHint: "Only assisted use works: copy a task into " + app.name + " and paste its answer back." };
}

/**
 * Proves a CLI agent answers: one short prompt through its own login, in an empty folder,
 * read-only. Uses the agent's model quota, so it only runs when the user asks.
 */
export async function testCliAgent(agentId: string, timeoutMs = 240_000): Promise<Handshake> {
  const def = CLI_AGENTS.find((d) => d.id === agentId);
  const started = Date.now();
  const fail = (error: string, pid: number | null = null): Handshake => ({ ok: false, at: Date.now(), ms: Date.now() - started, pid, model: null, excerpt: "", error });
  if (def === undefined || def.acpOnly === true) return fail("No one-shot mode to test with");
  const agent = (await findCliAgents()).find((a) => a.id === agentId);
  if (agent === undefined) return fail("Not installed");
  if (!agent.ready) return fail(agent.problem ?? "Not ready");
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "thevel-test-"));
  const args = def.args("Reply with exactly the word PONG and nothing else.", "read", "");
  const shim = /\.(cmd|bat)$/i.test(agent.path);
  return await new Promise<Handshake>((resolve) => {
    const child = shim
      ? spawn([agent.path, ...args].map((a) => (/[\s"]/.test(a) ? '"' + a.replace(/"/g, '\\"') + '"' : a)).join(" "), { cwd: dir, env: agentEnv(), windowsHide: true, shell: true, stdio: ["ignore", "pipe", "pipe"] })
      : spawn(agent.path, args, { cwd: dir, env: agentEnv(), windowsHide: true, stdio: ["ignore", "pipe", "pipe"] });
    // Agents read stdin when it isn't a terminal and would wait on it forever, so it is closed above.
    const cleanup = () => {
      try {
        fs.rmSync(dir, { recursive: true, force: true, maxRetries: 3, retryDelay: 300 });
      } catch { /* an agent still holding the folder: the OS temp cleaner gets it */ }
    };
    let out = "";
    const timer = setTimeout(() => {
      // The whole tree: on Windows a .cmd agent runs under a shell that kill() alone would leave.
      if (child.pid !== undefined) void Promise.resolve(killTree(child.pid)).finally(cleanup);
      else child.kill();
      resolve(fail("Timed out after " + Math.round(timeoutMs / 1000) + "s", child.pid ?? null));
    }, timeoutMs);
    child.stdout?.on("data", (d: Buffer) => (out += d.toString()));
    child.stderr?.on("data", (d: Buffer) => (out += d.toString()));
    child.on("error", (e) => {
      clearTimeout(timer);
      resolve(fail(e.message, child.pid ?? null));
    });
    child.on("close", (code) => {
      clearTimeout(timer);
      cleanup();
      const ok = /\bPONG\b/.test(out);
      const model = /"model"\s*:\s*"([^"]+)"/.exec(out)?.[1] ?? null;
      const excerpt = out.replace(/\s+/g, " ").trim().slice(-300);
      resolve(ok ? { ok, at: Date.now(), ms: Date.now() - started, pid: child.pid ?? null, model, excerpt } : { ...fail("Exit code " + code + ": " + excerpt, child.pid ?? null) });
    });
  });
}

/** Proves a local runtime's server is up. */
export async function testLocalHttp(appId: string): Promise<Handshake> {
  const app = APP_REGISTRY.find((a) => a.id === appId);
  const started = Date.now();
  if (app?.localHttp === undefined) return { ok: false, at: Date.now(), ms: 0, pid: null, model: null, excerpt: "", error: "No local server known" };
  try {
    const res = await fetch(app.localHttp.url, { signal: AbortSignal.timeout(5_000) });
    const body = (await res.text()).slice(0, 300);
    return { ok: res.ok, at: Date.now(), ms: Date.now() - started, pid: null, model: null, excerpt: body, ...(res.ok ? {} : { error: "HTTP " + res.status }) };
  } catch (e) {
    return { ok: false, at: Date.now(), ms: Date.now() - started, pid: null, model: null, excerpt: "", error: (e as Error).message };
  }
}

/**
 * Where a real bridge to a desktop app would plug in. A bridge registered here is listed as
 * connected; none is registered by default.
 */
export interface DesktopBridge {
  appId: string;
  send(prompt: string, context: string, signal: AbortSignal): Promise<string>;
  ready(): Promise<boolean>;
}

const bridges = new Map<string, DesktopBridge>();

export function registerDesktopBridge(bridge: DesktopBridge): void {
  bridges.set(bridge.appId, bridge);
}

export function desktopBridge(appId: string): DesktopBridge | undefined {
  return bridges.get(appId);
}
