/**
 * json-tool-fallback.ts (spec 13, master §8 "json-tool-fallback wrapper"):
 * wraps models LACKING native tool calling. Our own original extraction
 * protocol — the model receives strict instructions and answers with fenced
 * JSON blocks; we parse, validate against the advertised toolset, and emit
 * normalized tool-call events. Malformed output gets ONE structured repair
 * re-prompt before declining.
 */
import { randomUUID } from "node:crypto";
import type { ToolSchema } from "./types.js";
import { toDraft07Tools } from "./normalize-tools.js";

export interface FallbackToolCall {
  /** Synthetic deterministic-ish id: `fb_<8>` seed + counter. */
  id: string;
  name: string;
  input: unknown;
}

export interface FallbackParseResult {
  toolCalls: FallbackToolCall[];
  /** model text minus tool blocks (returned to the UI as assistant text) */
  remainingText: string;
  parseErrors: string[];
}

let fallbackSeed = 0;

function nextId(): string {
  fallbackSeed += 1;
  return `fb_${randomUUID().slice(0, 8)}_${fallbackSeed}`;
}

/**
 * System-prompt preamble instructing a tool-less model to emit machine-parsable
 * tool invocations. ORIGINAL text written for THE-VEL.
 */
export function buildToolExtractionSystemPrompt(tools: ToolSchema[], repairFeedback?: string): string {
  const advertised = toDraft07Tools(tools);
  const lines = [
    "You operate in an environment where calling tools is done by writing structured JSON.",
    "To call a tool, respond with one fenced code block per invocation, tagged json, in this exact shape:",
    "```json",
    `{"tool":"<tool-name-from-the-list>","arguments":{ ... }}`,
    "```",
    "Rules you must follow:",
    "1. Use ONLY the tools listed below; invent no names or fields.",
    "2. `arguments` must satisfy that tool's JSON schema exactly.",
    "3. If you need several tools across steps, emit each call in its own turn, one block per message.",
    "4. To answer without tools, reply in plain prose and emit NO json block.",
    "",
    "Available tools (name / description / parameters JSON schema):",
    ...advertised.map((t) => JSON.stringify({ tool: t.name, description: t.description, parameters: t.parameters })),
  ];
  if (repairFeedback) {
    lines.push(
      "",
      "Your previous reply was not parsable. Fix and re-emit valid tool blocks:",
      ...repairFeedback,
    );
  }
  return lines.join("\n");
}

/** Structured repair prompt after a failed parse (given to the model once). */
export function buildRepairPrompt(errors: string[]): string {
  return [
    "Your LAST message was not a valid tool invocation. System says:",
    ...errors.map((e) => `- ${e}`),
    "Re-emit correct ```json tool call block(s) now, or reply in plain prose if no tool is needed.",
  ].join("\n");
}

/**
 * Parses fenced json tool blocks out of model text. Unknown tool names are
 * rejected with a parse error (never executed). Multiple blocks are allowed.
 */
export function parseToolCalls(text: string, allowedNames: string[]): FallbackParseResult {
  const parseErrors: string[] = [];
  const toolCalls: FallbackToolCall[] = [];
  const allowed = new Set(allowedNames);

  const fenceRegex = /```json\s*([\s\S]*?)\s*```/g;
  let match: RegExpExecArray | null;

  while ((match = fenceRegex.exec(text)) !== null) {
    const raw = (match[1] ?? "").trim();
    if (raw.length === 0) {
      parseErrors.push(`block ${match.index + 1}: empty json block`);
      continue;
    }
    let parsed: unknown;
    try {
      parsed = JSON.parse(raw) as unknown;
    } catch (err) {
      parseErrors.push(`block ${match.index + 1}: invalid JSON (${String(err).slice(0, 120)})`);
      continue;
    }
    const entry =
      Array.isArray(parsed)
        ? parsed
        : parsed !== null && typeof parsed === "object" && Array.isArray((parsed as { calls?: unknown }).calls)
          ? (parsed as { calls: unknown[] }).calls
          : [parsed];

    for (const item of entry) {
      if (item === null || typeof item !== "object") {
        parseErrors.push("tool entry must be an object {tool, arguments}");
        continue;
      }
      const rec = item as { tool?: unknown; arguments?: unknown };
      if (typeof rec.tool !== "string" || !allowed.has(rec.tool)) {
        parseErrors.push(`unknown or missing tool name: ${JSON.stringify(rec.tool ?? null)}`);
        continue;
      }
      if (
        rec.arguments === null ||
        rec.arguments === undefined ||
        typeof rec.arguments !== "object" ||
        Array.isArray(rec.arguments)
      ) {
        parseErrors.push(`tool ${rec.tool}: arguments must be a JSON object`);
        continue;
      }
      toolCalls.push({ id: nextId(), name: rec.tool, input: rec.arguments });
    }
  }

  // remaining prose = everything before first call block joins kept segments
  const remainingText = text
    .split(/```json[\s\S]*?```/g)
    .join("")
    .trim();

  return { toolCalls, remainingText, parseErrors };
}
