/**
 * Tool registry (master §7.2 / spec 1): built-in tools expose a naive zod
 * schema for a dual purpose — LLM-facing draft-07 JSON Schema via
 * zodToDraft07(), and argument validation right before execution.
 * Phase 3 ships Read/Write/Edit/Glob/Grep/Bash; permission/hook stages are
 * Phase 4 injected around execute().
 */
import { z } from "zod";
import { zodToDraft07 } from "@harness-studio/providers";
import type { ToolSchema } from "@harness-studio/providers";
import type { ProcessRegistry } from "../loop/cancellation.js";

/** Media map for Read tool image results (canonical ImageBlock shape). */
export interface ToolImage {
  mediaType: "image/png" | "image/jpeg" | "image/webp";
  data64: string;
}

export interface ToolOut {
  /** Textual tool_result content. */
  text: string;
  isError: boolean;
  /** Single optional image block (Read tool on binary image files). */
  image?: ToolImage;
  meta?: Record<string, unknown>;
}

export function textOut(text: string, isError = false): ToolOut {
  return { text, isError };
}

export function errorOut(text: string): ToolOut {
  return { text, isError: true };
}

export interface ToolContext {
  workspaceRoot: string;
  /** abs path -> mtimeMs at read time; Write/Edit guarding (spec 1). */
  readFiles: Map<string, { mtimeMs: number }>;
  signal: AbortSignal;
  processes?: ProcessRegistry;
  /** Phase 4 stages hang extra collaborators here (permission/hook/session). */
  extra?: Record<string, unknown>;
}

export type BuiltinToolParams = z.ZodType;

export interface BuiltinTool {
  name: string;
  description: string;
  isReadOnly: boolean;
  parameters: BuiltinToolParams;
  /**
   * The tool's own JSON Schema (MCP tools), sent to the model as is. Without it the model gets the
   * zod shape of `parameters`, which for MCP tools is an empty object: the model never saw a tool's
   * required fields, and 14 of 16 Playwright calls failed "missing required property" (2026-11-01).
   */
  inputSchema?: unknown;
  /** Offered to the model by name only until it asks to load it (lazy MCP tool loading). */
  deferred?: boolean;
  parse(input: unknown): { ok: true; args: unknown } | { ok: false; message: string };
  execute(input: unknown, ctx: ToolContext): Promise<ToolOut>;
}

export class ToolRegistry {
  private tools = new Map<string, BuiltinTool>();

  register(tool: BuiltinTool): void {
    if (this.tools.has(tool.name)) throw new Error("duplicate tool name " + tool.name);
    this.tools.set(tool.name, tool);
  }

  get(name: string): BuiltinTool | undefined {
    return this.tools.get(name);
  }

  list(): BuiltinTool[] {
    return [...this.tools.values()];
  }

  has(name: string): boolean {
    return this.tools.has(name);
  }
}

function zParse(schema: BuiltinToolParams, input: unknown) {
  const result = schema.safeParse(input ?? {});
  if (result.success) return { ok: true as const, args: result.data };
  const issues = result.error.issues
    .slice(0, 6)
    .map((i) => (i.path.length ? i.path.join(".") + ": " + i.message : i.message));
  return { ok: false as const, message: "Invalid tool input. " + issues.join("; ") };
}

/**
 * Wraps naive {name, description, isReadOnly, parameters, execute} objects into
 * BuiltinTool with zod validation; keeps call sites terse in tool files.
 */
export function defineTool(
  module: Omit<BuiltinTool, "parse"> & { parameters: BuiltinToolParams },
): BuiltinTool {
  return { ...module, parse: (input) => zParse(module.parameters, input) };
}

/** LLM-facing schemas (draft-07) via the providers layer. */
export function toToolSchemas(tools: BuiltinTool[]): ToolSchema[] {
  return tools.map((t) => ({
    name: t.name,
    description: t.description,
    parameters: zodToDraft07(t.parameters),
  }));
}

export const CommonPathSchema = z.string().min(1);
