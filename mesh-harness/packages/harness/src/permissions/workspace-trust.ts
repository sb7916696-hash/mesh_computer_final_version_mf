/**
 * Workspace trust. A folder's `.harness/settings(.local).json` usually arrives
 * with a clone, and it can run commands (hooks, MCP servers), redirect API keys
 * (custom providers) and loosen approvals (permission mode, allow rules). None of
 * that applies until the user approves the folder.
 *
 * Approval covers the exact settings shown: it records a fingerprint, so a later
 * `git pull` or agent edit that changes them asks again. Skills, commands, agents
 * and memory files are text the model reads, so they stay available, and every
 * tool they lead to still goes through the permission prompts.
 */
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { normalizeHookSettings } from "../hooks/events.js";
import { parseLspServerMap } from "../lsp/servers.js";
import { argHoldsSecret } from "../mcp/config.js";

const GATED_KEYS = ["hooks", "mcpServers", "customProviders", "permissionMode", "permissions", "lspServers"] as const;
const SETTINGS_FILES = ["settings.json", "settings.local.json"];
/** Language-server config at the folder root; it starts processes too. */
const PROJECT_LSP_FILES = [".lsp.json", "lsp.json"];

export type WorkspaceTrustState = "not_needed" | "trusted" | "untrusted" | "changed";

export interface WorkspaceConfigSummary {
  /** null when the folder has none of the gated settings */
  fingerprint: string | null;
  hooks: Array<{ event: string; matcher: string | null; command: string }>;
  mcpServers: Array<{ name: string; type: string; target: string; envNames: string[] }>;
  customProviders: Array<{ id: string; displayName: string; baseUrl: string }>;
  lspServers: Array<{ name: string; command: string; extensions: string[] }>;
  permissionMode: string | null;
  allowRules: string[];
  denyRules: string[];
}

export interface WorkspaceTrustStatus extends WorkspaceConfigSummary {
  path: string;
  state: WorkspaceTrustState;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function readDoc(file: string): Record<string, unknown> {
  try {
    const parsed: unknown = JSON.parse(fs.readFileSync(file, "utf-8"));
    return isRecord(parsed) ? parsed : {};
  } catch {
    return {};
  }
}

/** Key order must not change the fingerprint. */
function canonical(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(canonical);
  if (isRecord(value)) {
    return Object.fromEntries(Object.keys(value).sort().map((key) => [key, canonical(value[key])]));
  }
  return value;
}

function stringList(value: unknown): string[] {
  return Array.isArray(value) ? value.filter((v): v is string => typeof v === "string") : [];
}

export function summarizeWorkspaceConfig(root: string): WorkspaceConfigSummary {
  const dir = path.join(root, ".harness");
  const docs = SETTINGS_FILES.map((name) => readDoc(path.join(dir, name)));
  const summary: WorkspaceConfigSummary = {
    fingerprint: null,
    hooks: [],
    mcpServers: [],
    customProviders: [],
    lspServers: [],
    permissionMode: null,
    allowRules: [],
    denyRules: [],
  };

  const gated = [
    ...docs.map((doc) => Object.fromEntries(GATED_KEYS.flatMap((key) => (doc[key] !== undefined ? [[key, doc[key]]] : [])))),
    // `.lsp.json` sits outside `.harness/`, so it joins the fingerprint itself.
    ...PROJECT_LSP_FILES
      .map((name) => readDoc(path.join(root, name)))
      .filter((doc) => Object.keys(doc).length > 0)
      .map((doc) => ({ lspFile: doc })),
  ];
  const hasAny = gated.some((section) => Object.keys(section).length > 0);
  if (hasAny) {
    summary.fingerprint = crypto.createHash("sha256").update(JSON.stringify(canonical(gated))).digest("hex");
  }

  for (const doc of docs) {
    for (const hook of normalizeHookSettings(doc.hooks).hooks) {
      summary.hooks.push({
        event: hook.event,
        matcher: hook.matcher ?? null,
        command: hook.url !== undefined ? "POST " + hook.url : [hook.command, ...(hook.args ?? [])].join(" "),
      });
    }
    if (isRecord(doc.mcpServers)) {
      for (const [name, raw] of Object.entries(doc.mcpServers)) {
        if (!isRecord(raw)) continue;
        const args = stringList(raw.args).map((arg) => (argHoldsSecret(arg) ? "[hidden]" : arg));
        const target = typeof raw.url === "string"
          ? raw.url
          : [typeof raw.command === "string" ? raw.command : "", ...args].join(" ").trim();
        summary.mcpServers.push({
          name,
          type: typeof raw.type === "string" ? raw.type : "stdio",
          target,
          envNames: isRecord(raw.env) ? Object.keys(raw.env) : [],
        });
      }
    }
    if (isRecord(doc.customProviders)) {
      for (const [id, raw] of Object.entries(doc.customProviders)) {
        if (!isRecord(raw) || typeof raw.baseUrl !== "string") continue;
        summary.customProviders.push({
          id,
          displayName: typeof raw.displayName === "string" ? raw.displayName : id,
          baseUrl: raw.baseUrl,
        });
      }
    }
    if (typeof doc.permissionMode === "string") summary.permissionMode = doc.permissionMode;
    if (isRecord(doc.permissions)) {
      summary.allowRules.push(...stringList(doc.permissions.allow));
      summary.denyRules.push(...stringList(doc.permissions.deny));
    }
  }

  // Language servers can start any process, so they are shown before trust too.
  const lspSources: Array<{ doc: unknown; where: string }> = docs.flatMap((doc, index) =>
    doc.lspServers !== undefined ? [{ doc: doc.lspServers, where: SETTINGS_FILES[index] + " lspServers" }] : [],
  );
  for (const name of PROJECT_LSP_FILES) {
    const doc = readDoc(path.join(root, name));
    if (Object.keys(doc).length > 0) lspSources.push({ doc, where: name });
  }
  for (const source of lspSources) {
    for (const spec of parseLspServerMap(source.doc, "project", source.where).servers) {
      summary.lspServers.push({
        name: spec.id,
        command: spec.command,
        extensions: Object.keys(spec.extensionToLanguage).sort(),
      });
    }
  }
  return summary;
}

function normalizedPath(dir: string): string {
  let resolved = path.resolve(dir);
  try {
    resolved = fs.realpathSync.native(resolved);
  } catch {
    /* a missing folder keeps its literal path */
  }
  return process.platform === "win32" ? resolved.toLowerCase() : resolved;
}

interface TrustDoc {
  version: 1;
  workspaces: Record<string, { fingerprint: string; trustedAt: number }>;
}

export class WorkspaceTrustStore {
  private readonly file: string;
  private readonly home: string;

  constructor(home = os.homedir()) {
    this.home = home;
    this.file = path.join(home, ".harness", "trusted-workspaces.json");
  }

  private read(): TrustDoc {
    const doc = readDoc(this.file);
    return { version: 1, workspaces: isRecord(doc.workspaces) ? (doc.workspaces as TrustDoc["workspaces"]) : {} };
  }

  private write(doc: TrustDoc): void {
    fs.mkdirSync(path.dirname(this.file), { recursive: true });
    fs.writeFileSync(this.file, JSON.stringify(doc, null, 2) + "\n", { encoding: "utf-8", mode: 0o600 });
  }

  status(root: string): WorkspaceTrustStatus {
    const summary = summarizeWorkspaceConfig(root);
    const base = { ...summary, path: path.resolve(root) };
    // In the home folder these files are the user's own settings.
    if (summary.fingerprint === null || normalizedPath(root) === normalizedPath(this.home)) {
      return { ...base, state: "not_needed" };
    }
    const saved = this.read().workspaces[normalizedPath(root)];
    if (saved === undefined) return { ...base, state: "untrusted" };
    return { ...base, state: saved.fingerprint === summary.fingerprint ? "trusted" : "changed" };
  }

  /** May this folder's gated settings be applied right now? */
  isAllowed(root: string): boolean {
    const { state } = this.status(root);
    return state === "not_needed" || state === "trusted";
  }

  /**
   * Trusts exactly the settings the user was shown. Returns false when the files
   * changed after they were displayed, so approval never covers unseen content.
   */
  grant(root: string, expectedFingerprint: string): boolean {
    const { fingerprint } = summarizeWorkspaceConfig(root);
    if (fingerprint === null || fingerprint !== expectedFingerprint) return false;
    const doc = this.read();
    doc.workspaces[normalizedPath(root)] = { fingerprint, trustedAt: Date.now() };
    this.write(doc);
    return true;
  }

  revoke(root: string): boolean {
    const doc = this.read();
    const key = normalizedPath(root);
    if (doc.workspaces[key] === undefined) return false;
    delete doc.workspaces[key];
    this.write(doc);
    return true;
  }

  /**
   * Runs a settings write the user asked for through the app, keeping trust
   * across it. Only applies if the folder was allowed beforehand, so someone
   * else's earlier edit can never be approved as a side effect.
   */
  editByUser<T>(root: string, write: () => T): T {
    const allowedBefore = this.isAllowed(root);
    const result = write();
    if (allowedBefore) {
      const { fingerprint } = summarizeWorkspaceConfig(root);
      if (fingerprint !== null && normalizedPath(root) !== normalizedPath(this.home)) this.grant(root, fingerprint);
    }
    return result;
  }
}

/** Where permission rules come from: always the user's, the folder's only if allowed. */
export function permissionRuleSources(
  root: string,
  home: string,
  allowed: boolean,
): Array<{ base: string; file: string; source: "user" | "project" | "local" }> {
  return [
    { base: home, file: path.join(".harness", "settings.json"), source: "user" },
    ...(allowed
      ? [
          { base: root, file: path.join(".harness", "settings.json"), source: "project" as const },
          { base: root, file: path.join(".harness", "settings.local.json"), source: "local" as const },
        ]
      : []),
  ];
}
