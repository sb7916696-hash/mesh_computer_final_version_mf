/**
 * A sign-in-only CLI agent (agy, Codex, Claude Code) used as a plain model: THE-VEL stays the
 * head and runs every tool; the agent only thinks and answers.
 *
 * Each step, the agent gets THE-VEL's tool list and the conversation so far (with the results
 * of the tools THE-VEL ran), in its read-only / plan mode so it can't change anything itself,
 * and is told to reply either with an answer or with commands in this form:
 *
 *   <tool_call>{"name": "Write", "arguments": {"file_path": "a.js", "content": "..."}}</tool_call>
 *
 * The commands become ordinary tool calls in THE-VEL's loop, which runs them with its own
 * permissions and checkpoints and sends the results back on the next step.
 */
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import type { CanonicalMessage } from "@harness-studio/shared";
import type { HarnessModelRequest, ProviderEvent } from "@harness-studio/providers";
import { runHeadless, type Runner } from "./transports.js";

const RESULT_MAX = 4_000;
// The whole prompt has to fit a Windows command line (about 28k characters) to go inline:
// THE-VEL's system prompt gets about half, the conversation the rest.
const SYSTEM_MAX = 13_000;
const TRANSCRIPT_MAX = 11_000;

/**
 * THE-VEL's system prompt for a CLI model. If it is too long, the middle goes: the start (who THE-VEL
 * is, how it works, the mode) and the end (the part written for this prompt) are what matter most.
 */
export function systemPart(system: string): string {
  if (system.length <= SYSTEM_MAX) return system;
  const tail = 3_000;
  return system.slice(0, SYSTEM_MAX - tail) + "\n[…]\n" + system.slice(-tail);
}

function toolList(req: HarnessModelRequest): string {
  return (req.tools ?? [])
    .map((t) => {
      const params = (t.parameters as unknown as { properties?: Record<string, { type?: string; description?: string }>; required?: string[] } | undefined) ?? {};
      const fields = Object.entries(params.properties ?? {}).map(([k, v]) => k + ((params.required ?? []).includes(k) ? "" : "?") + (v.type !== undefined ? ": " + v.type : ""));
      return "- " + t.name + "(" + fields.join(", ") + "): " + (t.description ?? "").split("\n")[0]!.slice(0, 160);
    })
    .join("\n");
}

function transcript(messages: CanonicalMessage[]): string {
  const lines: string[] = [];
  for (const m of messages) {
    for (const b of m.blocks) {
      if (b.kind === "text" && b.text.trim() !== "") lines.push((m.role === "user" ? "USER: " : "YOU: ") + b.text.trim());
      else if (b.kind === "tool_use") lines.push("YOU: <tool_call>" + JSON.stringify({ name: b.toolName, arguments: b.input }) + "</tool_call>");
      else if (b.kind === "tool_result") {
        const text = b.content.map((c) => (c.kind === "text" ? c.text : "[" + c.kind + "]")).join("\n");
        lines.push("RESULT (" + (b.isError ? "error" : "ok") + "): " + (text.length > RESULT_MAX ? text.slice(0, RESULT_MAX) + "\n[cut]" : text));
      }
    }
  }
  let out = lines.join("\n\n");
  // The newest steps matter most: older ones are cut first.
  if (out.length > TRANSCRIPT_MAX) out = "[earlier steps cut]\n" + out.slice(-TRANSCRIPT_MAX);
  return out;
}

/** The whole prompt for one step. */
export function textModePrompt(req: HarnessModelRequest, structured = false, mayAct = false): string {
  const how = structured
    ? [
        "To have THE-VEL do something, put the commands in your reply's tool_calls list, e.g.",
        '{"name": "Write", "arguments": {"file_path": "hello.js", "content": "console.log(1)"}}',
        "THE-VEL runs them and shows you the results. When the task is done, give a short answer in text and an empty tool_calls list.",
      ]
    : [
        "To have THE-VEL do something, reply with one or more commands, each on its own line, exactly like:",
        '<tool_call>{"name": "Write", "arguments": {"file_path": "hello.js", "content": "console.log(1)"}}</tool_call>',
        "THE-VEL runs them and shows you the results. When the task is done, reply with a short answer for the user and no commands.",
      ];
  return [
    "You are the brain inside THE-VEL, a coding harness; THE-VEL is the harness that uses you. It holds the tools, the conversation and the rules below, and runs the tools you ask for.",
    // Strict unless the user let this agent edit files itself: a model told it may act tries to,
    // has its tools denied in plan / read-only mode, and returns an empty answer (agy, 2026-11-08).
    mayAct
      ? "Ask THE-VEL to act through commands. If you do change something yourself, say exactly what you changed so THE-VEL can keep track."
      : "Do NOT use any tool of your own and do not change any file yourself: your own tools are switched off. Only think, and reply with commands for THE-VEL.",
    "",
    ...how,
    "",
    "THE-VEL's tools:",
    toolList(req),
    "",
    req.system !== undefined && req.system !== "" ? "THE-VEL's system prompt:\n" + systemPart(req.system) + "\n" : "",
    "The conversation so far:",
    transcript(req.messages),
    "",
    "Your reply (commands, or the final answer):",
  ].join("\n");
}

const CALL = /<tool_call>\s*([\s\S]*?)\s*<\/tool_call>/g;

/** Splits a reply into the text and the commands in it. */
export function parseReply(reply: string): { text: string; calls: Array<{ name: string; args: unknown }> } {
  const calls: Array<{ name: string; args: unknown }> = [];
  const text = reply.replace(CALL, (_all, body: string) => {
    try {
      const parsed = JSON.parse(body) as { name?: unknown; arguments?: unknown; input?: unknown };
      if (typeof parsed.name === "string") calls.push({ name: parsed.name, args: parsed.arguments ?? parsed.input ?? {} });
    } catch {
      // Another form some models use: Name<param_key>k</param_key><param_value>v</param_value>…
      const named = /^([A-Za-z_][\w.-]*)\s*(?=<param_key>)/.exec(body);
      if (named === null) return _all; // not a command after all: left in the text
      const args: Record<string, string> = {};
      for (const m of body.matchAll(/<param_key>([\s\S]*?)<\/param_key>\s*<param_value>([\s\S]*?)<\/param_value>/g)) args[m[1]!.trim()] = m[2]!;
      calls.push({ name: named[1]!, args });
    }
    return "";
  });
  return { text: text.trim(), calls };
}

/**
 * The reply's shape, for agents whose help offers a way to hold them to one (`--json-schema`,
 * `--output-schema`…). connect.ts finds out whether an agent has one; nothing here is per agent.
 */
export const REPLY_SCHEMA = {
  type: "object",
  properties: {
    text: { type: "string", description: "Your words to the user (the final answer when there are no tool calls)." },
    tool_calls: { type: "array", items: { type: "object", properties: { name: { type: "string" }, arguments: { type: "object" } }, required: ["name", "arguments"] } },
  },
  required: ["text", "tool_calls"],
};

let schemaFile: string | null = null;
export function replySchemaFile(): string {
  if (schemaFile === null) {
    schemaFile = path.join(os.tmpdir(), "thevel-reply-schema.json");
    fs.writeFileSync(schemaFile, JSON.stringify(REPLY_SCHEMA));
  }
  return schemaFile;
}

type Parsed = { text: string; calls: Array<{ name: string; args: unknown }> };

function fromShape(out: { text?: unknown; tool_calls?: unknown }): Parsed {
  const calls = Array.isArray(out.tool_calls)
    ? out.tool_calls.flatMap((c: { name?: unknown; arguments?: unknown }) => (typeof c?.name === "string" ? [{ name: c.name, args: c.arguments ?? {} }] : []))
    : [];
  return { text: typeof out.text === "string" ? out.text.trim() : "", calls };
}

/** Every JSON object in a printout: the whole of it, or one per line (stream / log output). */
function jsonObjects(raw: string): unknown[] {
  const found: unknown[] = [];
  const tryParse = (s: string) => {
    try {
      found.push(JSON.parse(s));
      return true;
    } catch {
      return false;
    }
  };
  const start = raw.indexOf("{");
  if (start >= 0 && tryParse(raw.slice(start, raw.lastIndexOf("}") + 1))) return found;
  for (const line of raw.split(/\r?\n/)) if (line.trim().startsWith("{")) tryParse(line.trim());
  return found;
}

/**
 * A reply in a forced shape, as the agents print it: the shape itself (`{text, tool_calls}`), or
 * a JSON result carrying it in `structured_output`, or a JSON result whose text (`response`,
 * `result`, `text`) holds `<tool_call>` commands. Null when none of these is there.
 */
export function parseStructured(raw: string): Parsed | null {
  const objects = jsonObjects(raw).filter((o): o is Record<string, unknown> => typeof o === "object" && o !== null);
  for (const o of [...objects].reverse()) {
    if (Array.isArray(o.tool_calls)) return fromShape(o);
    const inner = o.structured_output;
    if (typeof inner === "object" && inner !== null) return fromShape(inner as Record<string, unknown>);
  }
  for (const o of [...objects].reverse()) {
    for (const key of ["response", "result", "text"]) {
      const v = o[key];
      if (typeof v !== "string" || v.trim() === "") continue;
      const nested = jsonObjects(v).find((x): x is Record<string, unknown> => typeof x === "object" && x !== null && Array.isArray((x as Record<string, unknown>).tool_calls));
      return nested !== undefined ? fromShape(nested) : parseReply(v);
    }
  }
  return null;
}

/** How THE-VEL reaches one agent as a model, as connect.ts worked it out. */
export interface Way {
  /** The whole command line; `{prompt}` and `{schema}` are filled in for each run. */
  args: string[];
  /** The task itself goes on the command line rather than in a file the agent must read. */
  inline: boolean;
  /** The agent is held to REPLY_SCHEMA. */
  structured: boolean;
  /** The user let this agent edit files itself: it is told it may (otherwise: own tools off). */
  mayAct?: boolean;
  /** How it is reached, for honest labels: CLI-HEADLESS (one-shot), LOCAL-HTTP (its own server), CLI-ACP. */
  transport?: "CLI-HEADLESS" | "LOCAL-HTTP" | "CLI-ACP" | "MCP-SERVER" | "PTY";
  /** The program for MCP-SERVER and PTY ways (args are the way's own). */
  file?: string;
}

/**
 * Token counts from the `usage` field of an agent's JSON result (agy: `usage.input_tokens`,
 * `usage.output_tokens`, with `conversation_id`), keyed by the agent's own id for that call so it
 * is stored once. Null when the result has no such field: then the count is unknown, not guessed.
 */
export function structuredUsage(raw: string): { input: number; output: number; id: string } | null {
  const start = raw.indexOf("{");
  if (start < 0) return null;
  try {
    const o = JSON.parse(raw.slice(start, raw.lastIndexOf("}") + 1)) as { usage?: { input_tokens?: unknown; output_tokens?: unknown }; conversation_id?: unknown; session_id?: unknown };
    const u = o.usage;
    if (u === undefined || typeof u.input_tokens !== "number" || typeof u.output_tokens !== "number") return null;
    const id = typeof o.conversation_id === "string" ? o.conversation_id : typeof o.session_id === "string" ? o.session_id : crypto.randomUUID();
    return { input: u.input_tokens, output: u.output_tokens, id };
  } catch {
    return null;
  }
}

/** The agent's own report that the call failed, or null when it answered. */
export function reportedFailure(raw: string, exitCode: number): string | null {
  const start = raw.indexOf("{");
  if (start >= 0) {
    try {
      const o = JSON.parse(raw.slice(start, raw.lastIndexOf("}") + 1)) as { is_error?: unknown; status?: unknown; result?: unknown; response?: unknown; error?: unknown; structured_output?: unknown; denied_actions?: unknown };
      // Only an agent's result object (not a command printed as text, which is JSON too).
      if (!["status", "is_error", "response", "result"].some((k) => k in o)) return null;
      const failed = o.is_error === true || (typeof o.status === "string" && !/^(?:success|ok|completed)$/i.test(o.status));
      if (failed) return String(o.result ?? o.error ?? o.response ?? o.status).replace(/\s+/g, " ").trim().slice(0, 300);
      // "SUCCESS" with nothing in it is no answer: the agent tried a tool of its own, had it denied
      // in plan mode, and stopped (agy, 2026-11-08 — its raw JSON was then shown as the reply).
      const said = [o.response, o.result].some((v) => typeof v === "string" && v.trim() !== "") || (o.structured_output !== undefined && o.structured_output !== null);
      if (!said) {
        const denied = Array.isArray(o.denied_actions) ? o.denied_actions.map((a: { display_name?: unknown; action?: unknown }) => String(a.display_name ?? a.action)).join(", ") : "";
        return "empty answer" + (denied !== "" ? ": it tried its own " + denied + ", which was denied (its tools are off)" : "");
      }
      return null;
    } catch { /* not one JSON result: plain text */ }
  }
  if (exitCode !== 0 && parseReply(raw).calls.length === 0) return ("exit " + exitCode + ": " + raw.replace(/\s+/g, " ").trim()).slice(-300);
  return null;
}

/** One step of a CLI agent as a model, as provider events THE-VEL's loop understands. */
export async function* cliTextStream(agentId: string, model: string | null, req: HarnessModelRequest, cwd: string, signal: AbortSignal, run: Runner = runHeadless, way?: Way): AsyncGenerator<ProviderEvent> {
  let reply = "";
  let exit: { code: number | null; stderr: string } | null = null;
  const structured = way?.structured === true;
  // Read-only: it may look at files to understand them, but THE-VEL does every change.
  const request = { agentId, model, task: textModePrompt(req, structured, way?.mayAct === true), cwd, access: "read" as const, signal, ...(way !== undefined ? { way: { args: way.args, inline: way.inline }, schema: { file: replySchemaFile(), json: JSON.stringify(REPLY_SCHEMA) } } : {}) };
  for await (const chunk of run(request)) {
    if (chunk.type === "text") reply += chunk.text;
    else if (chunk.type === "exit") exit = { code: chunk.code, stderr: chunk.stderr };
  }
  if (signal.aborted) return;
  // The agent doesn't say which model answered (agy's JSON has no model field): the one asked for.
  yield { type: "answered-by", appId: agentId, modelId: model, transport: way?.transport ?? "CLI-HEADLESS", modelSource: "requested" };
  // Tokens only from a structured field of its JSON result, never parsed out of free text.
  const usage = structuredUsage(reply);
  if (usage !== null) yield { type: "usage", inputTokens: usage.input, outputTokens: usage.output, callId: agentId + "-" + usage.id, source: "agent-report", includesAgentOverhead: true };
  if (reply.trim() === "") {
    yield { type: "error", error: { kind: "network", detail: (exit?.stderr ?? "").replace(/\s+/g, " ").trim().slice(-300) || "no answer" } };
    return;
  }
  // The agent said it failed: its JSON result is marked as an error (Claude Code: `is_error: true`,
  // agy: a `status` other than SUCCESS), or it exited with an error code. What it printed is then
  // its error report, read as an error, not as an answer.
  const failedReport = reportedFailure(reply, exit?.code ?? 0);
  if (failedReport !== null) {
    yield { type: "error", error: { kind: "invalid_request", detail: failedReport } };
    return;
  }
  const { text, calls } = parseStructured(reply) ?? parseReply(reply);
  if (text === "" && calls.length === 0) {
    // e.g. the agent used a tool of its own, had it denied, and gave back an empty answer.
    yield { type: "error", error: { kind: "network", detail: "empty answer. " + (exit?.stderr ?? "").replace(/\s+/g, " ").trim().slice(-240) } };
    return;
  }
  if (text !== "") yield { type: "text-delta", text };
  for (const call of calls) yield { type: "tool-call", id: "cli_" + crypto.randomUUID().slice(0, 12), name: call.name, argsDelta: JSON.stringify(call.args) };
  yield { type: "finish", reason: calls.length > 0 ? "tool_use" : "stop" };
}
