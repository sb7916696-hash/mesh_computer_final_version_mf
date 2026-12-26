/**
 * Lazy MCP tool loading: the biggest token cost in a session with MCP servers is their full tool
 * schemas, sent on every request whether or not a tool is used (one measured case: three servers,
 * ~143k tokens before any work). Here a deferred tool (every MCP tool) is offered by name and a
 * one-line description only, inside one small `LoadTools` tool. When the model wants some, it calls
 * `LoadTools`; from the next request on, those tools are sent with their full, real schemas.
 *
 * Built-in tools are not deferred: they are always sent in full.
 */
import { z } from "zod";
import type { BuiltinTool, ToolOut } from "../tools/registry.js";

export const LOAD_TOOLS = "LoadTools";
const LINE_MAX = 110;

function firstLine(text: string): string {
  const line = text.split("\n").find((l) => l.trim() !== "")?.trim() ?? "";
  return line.length > LINE_MAX ? line.slice(0, LINE_MAX - 1) + "…" : line;
}

/** The tools to send on this request: every non-deferred tool, the loaded ones, and the loader. */
export function offeredTools(all: BuiltinTool[], loaded: Set<string>): BuiltinTool[] {
  const pending = all.filter((t) => t.deferred === true && !loaded.has(t.name));
  const shown = all.filter((t) => t.deferred !== true || loaded.has(t.name));
  return pending.length === 0 ? shown : [...shown, loaderTool(pending, loaded)];
}

/** The loader for the tools still pending: their names and one-line descriptions, nothing more. */
export function loaderTool(pending: BuiltinTool[], loaded: Set<string>): BuiltinTool {
  const params = z.object({ names: z.array(z.string()).min(1).describe("Exact names of the tools to load, from the list in this tool's description.") });
  return {
    name: LOAD_TOOLS,
    description: [
      "Loads tools from the connected MCP servers so you can call them. Call this first with the names you need; they become callable with their full parameters right after.",
      "Available (name: what it does):",
      ...pending.map((t) => "- " + t.name + ": " + firstLine(t.description)),
    ].join("\n"),
    isReadOnly: true,
    parameters: params,
    parse(input: unknown) {
      const r = params.safeParse(input);
      return r.success ? { ok: true as const, args: r.data } : { ok: false as const, message: "LoadTools needs {\"names\": [\"<tool name>\", …]}." };
    },
    async execute(input: unknown): Promise<ToolOut> {
      const names = (input as { names: string[] }).names;
      const known = new Map(pending.map((t) => [t.name, t]));
      const found = names.filter((n) => known.has(n) || loaded.has(n));
      const missing = names.filter((n) => !known.has(n) && !loaded.has(n));
      for (const n of found) loaded.add(n);
      const text = [
        found.length > 0 ? "Loaded: " + found.join(", ") + ". Call them directly now; their full parameters are in your tool list." : "",
        missing.length > 0 ? "Not found: " + missing.join(", ") + ". Use exact names from the list." : "",
      ].filter((s) => s !== "").join("\n");
      return { text, isError: found.length === 0 };
    },
  };
}
