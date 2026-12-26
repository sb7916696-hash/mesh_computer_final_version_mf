/**
 * A CLI agent reached as an MCP SERVER (transport "MCP-SERVER"): some agents expose themselves as an
 * MCP tool (`codex mcp-server`, `claude mcp serve`, `opensquilla mcp-server run`). THE-VEL starts
 * that server with its own MCP client, finds the tool that takes a prompt from the tool's schema,
 * and calls it as THE-VEL's brain.
 *
 * Nothing here is per agent. From the schema:
 *  - the prompt goes in the first required string field named like prompt / message / task / query
 *    / input / instruction (else the first required string field);
 *  - read-only is asked for wherever the schema offers it: an enum with "read-only" (sandbox), with
 *    "plan" (mode, permission mode), and an approval enum with "never" only together with read-only.
 */
import crypto from "node:crypto";
import { McpManager, type McpServerConfig } from "@harness-studio/harness";
import type { HarnessModelRequest, ProviderEvent } from "@harness-studio/providers";
import { parseReply, parseStructured, textModePrompt } from "./cli-text.js";

interface JsonSchema {
  type?: string | string[];
  properties?: Record<string, JsonSchema & { enum?: unknown[] }>;
  required?: string[];
  enum?: unknown[];
}

const PROMPT_NAMES = /^(?:prompt|message|task|query|input|instruction|instructions|question|text|content)$/i;
const PREFERRED_TOOLS = /^(?:codex|claude|prompt|run|chat|ask|agent|task|query|execute|code)$/i;

/** The tool to call and how to fill it, read from the tools' own schemas. Null: none takes a prompt. */
export function pickPromptTool(tools: Array<{ name: string; inputSchema?: unknown }>): { tool: string; promptField: string; fixed: Record<string, unknown> } | null {
  const candidates = tools.flatMap((t) => {
    const schema = (t.inputSchema ?? {}) as JsonSchema;
    const props = schema.properties ?? {};
    const strings = Object.entries(props).filter(([, p]) => p.type === "string" || (Array.isArray(p.type) && p.type.includes("string")));
    const required = new Set(schema.required ?? []);
    const field = strings.find(([k]) => PROMPT_NAMES.test(k))?.[0] ?? strings.find(([k]) => required.has(k))?.[0];
    if (field === undefined) return [];
    // Other required fields must be fillable, or the tool can't be called.
    const fixed: Record<string, unknown> = {};
    let readOnly = false;
    for (const [k, p] of Object.entries(props)) {
      const options = (p.enum ?? []).map(String);
      if (options.includes("read-only")) {
        fixed[k] = "read-only";
        readOnly = true;
      } else if (options.includes("plan")) {
        fixed[k] = "plan";
        readOnly = true;
      }
    }
    for (const [k, p] of Object.entries(props)) {
      const options = (p.enum ?? []).map(String);
      if (readOnly && /approv/i.test(k) && options.includes("never")) fixed[k] = "never";
    }
    const unfillable = [...required].some((k) => k !== field && fixed[k] === undefined);
    if (unfillable) return [];
    const score = (PREFERRED_TOOLS.test(t.name.replace(/^mcp__[^_]+__/, "")) ? 10 : 0) + (readOnly ? 5 : 0) + (PROMPT_NAMES.test(field) ? 3 : 0);
    return [{ tool: t.name, promptField: field, fixed, score }];
  });
  candidates.sort((a, b) => b.score - a.score);
  const best = candidates[0];
  return best === undefined ? null : { tool: best.tool, promptField: best.promptField, fixed: best.fixed };
}

/** Running MCP-server agents, one per agent and folder, kept while THE-VEL runs. */
const servers = new Map<string, Promise<McpManager>>();

async function serverFor(agentId: string, command: { file: string; args: string[] }, cwd: string, env: NodeJS.ProcessEnv): Promise<McpManager> {
  const key = agentId + "|" + cwd;
  let s = servers.get(key);
  if (s === undefined) {
    const cfg = { type: "stdio", command: command.file, args: command.args, cwd, env: Object.fromEntries(Object.entries(env).filter((e): e is [string, string] => typeof e[1] === "string")) } as unknown as McpServerConfig;
    const manager = new McpManager({ [agentId]: cfg });
    s = manager.connectAll().then(() => manager);
    servers.set(key, s);
  }
  return s;
}

export async function closeAllMcpAgents(): Promise<void> {
  const all = await Promise.all([...servers.values()].map((p) => p.catch(() => null)));
  servers.clear();
  await Promise.all(all.map((m) => m?.shutdown().catch(() => undefined)));
}

/** One step of an agent reached over its MCP server, as provider events THE-VEL's loop understands. */
export async function* mcpAgentStream(agentId: string, command: { file: string; args: string[] }, env: NodeJS.ProcessEnv, req: HarnessModelRequest, cwd: string, signal: AbortSignal): AsyncGenerator<ProviderEvent> {
  let manager: McpManager;
  try {
    manager = await serverFor(agentId, command, cwd, env);
  } catch (e) {
    yield { type: "error", error: { kind: "network", detail: "Could not start " + agentId + "'s MCP server: " + (e as Error).message } };
    return;
  }
  const tools = manager.bridgedTools();
  const pick = pickPromptTool(tools.map((t) => ({ name: t.name, inputSchema: t.inputSchema })));
  if (pick === null) {
    const health = manager.health()[0];
    yield { type: "error", error: { kind: "invalid_request", detail: health?.status !== "connected" ? agentId + "'s MCP server didn't connect: " + (health?.reason ?? health?.status ?? "unknown") : "None of its MCP tools (" + tools.map((t) => t.name).join(", ") + ") takes a prompt" } };
    return;
  }
  const tool = tools.find((t) => t.name === pick.tool)!;
  yield { type: "answered-by", appId: agentId, modelId: null, transport: "MCP-SERVER", modelSource: "requested" };
  if (Object.keys(pick.fixed).length > 0) yield { type: "thinking-delta", text: "Asked " + agentId + " for " + Object.entries(pick.fixed).map(([k, v]) => k + "=" + String(v)).join(", ") + " (its own changes off; THE-VEL runs every command)\n" };
  const out = await tool.execute({ ...pick.fixed, [pick.promptField]: textModePrompt(req) }, { workspaceRoot: cwd, readFiles: new Map(), signal } as never);
  if (signal.aborted) return;
  if (out.isError) {
    yield { type: "error", error: { kind: "invalid_request", detail: out.text.slice(0, 300) } };
    return;
  }
  const { text, calls } = parseStructured(out.text) ?? parseReply(out.text);
  if (text === "" && calls.length === 0) {
    yield { type: "error", error: { kind: "network", detail: "empty answer from " + agentId + "'s MCP tool" } };
    return;
  }
  if (text !== "") yield { type: "text-delta", text };
  for (const call of calls) yield { type: "tool-call", id: "mcpa_" + crypto.randomUUID().slice(0, 12), name: call.name, argsDelta: JSON.stringify(call.args) };
  yield { type: "finish", reason: calls.length > 0 ? "tool_use" : "stop" };
}

/** Ends one agent's MCP server (a connection probe's, once it has answered). */
export async function closeMcpAgent(agentId: string, cwd: string): Promise<void> {
  const key = agentId + "|" + cwd;
  const s = servers.get(key);
  servers.delete(key);
  const m = await s?.catch(() => null);
  await m?.shutdown().catch(() => undefined);
}
