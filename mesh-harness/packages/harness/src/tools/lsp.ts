/**
 * Lsp tool: ask the language server for diagnostics, hover, definitions,
 * references and workspace symbols. The model gets text, not protocol objects.
 *
 * Positions are 1-based on both axes (`line:character`), because that is how
 * a human reads a file. LSP itself counts from zero; the manager converts.
 */
import path from "node:path";
import { z } from "zod";
import { defineTool, errorOut, textOut, type ToolOut } from "./registry.js";
import { safeResolveInside } from "./paths.js";
import { uriToPath, type Diagnostic } from "../lsp/client.js";
import type { LspManager } from "../lsp/manager.js";

const params = z.object({
  action: z.enum(["diagnostics", "hover", "definition", "references", "symbols"]),
  file: z.string().min(1).optional(),
  line: z.number().int().min(1).optional(),
  character: z.number().int().min(1).optional(),
  query: z.string().optional(),
  timeout_ms: z.number().int().min(1_000).max(120_000).default(15_000),
});

const SEVERITY: Record<number, string> = { 1: "error", 2: "warning", 3: "information", 4: "hint" };

const SYMBOL_KIND: Record<number, string> = {
  1: "file", 2: "module", 3: "namespace", 4: "package", 5: "class", 6: "method",
  7: "property", 8: "field", 9: "constructor", 10: "enum", 11: "interface",
  12: "function", 13: "variable", 14: "constant", 15: "string", 16: "number",
  17: "boolean", 18: "array", 19: "object", 20: "key", 21: "null", 22: "enum member",
  23: "struct", 24: "event", 25: "operator", 26: "type parameter",
};

interface Location {
  uri?: unknown;
  range?: { start?: { line?: unknown; character?: unknown } };
  targetUri?: unknown;
  targetSelectionRange?: { start?: { line?: unknown; character?: unknown } };
}

function relPath(workspaceRoot: string, uri: string): string {
  const file = uriToPath(uri);
  const rel = path.relative(workspaceRoot, file);
  return (rel === "" ? file : rel).replace(/\\/g, "/");
}

function at(workspaceRoot: string, location: Location): string | null {
  const uri = typeof location.uri === "string" ? location.uri : typeof location.targetUri === "string" ? location.targetUri : null;
  if (uri === null) return null;
  const range = location.range ?? location.targetSelectionRange;
  const line = typeof range?.start?.line === "number" ? range.start.line + 1 : null;
  const character = typeof range?.start?.character === "number" ? range.start.character + 1 : null;
  return relPath(workspaceRoot, uri) + (line !== null ? ":" + line + (character !== null ? ":" + character : "") : "");
}

function markupText(contents: unknown): string {
  if (typeof contents === "string") return contents;
  if (Array.isArray(contents)) return contents.map(markupText).filter((t) => t !== "").join("\n\n");
  if (typeof contents === "object" && contents !== null) {
    const record = contents as { value?: unknown; language?: unknown };
    if (typeof record.value === "string") {
      return record.language !== undefined ? "```" + String(record.language) + "\n" + record.value + "\n```" : record.value;
    }
  }
  return "";
}

export function formatDiagnostics(workspaceRoot: string, file: string, diagnostics: Diagnostic[] | null, server: string, command: string): string {
  if (diagnostics === null) {
    return "The " + server + " language server (" + command + ") did not publish diagnostics for " + file + " in time. " +
      "It may still be indexing: call diagnostics again, or check that the file belongs to a project it can load.";
  }
  if (diagnostics.length === 0) return "No diagnostics for " + file + " (" + server + ").";
  const lines = diagnostics.map((diagnostic) => {
    const line = (diagnostic.range.start.line ?? 0) + 1;
    const character = (diagnostic.range.start.character ?? 0) + 1;
    const severity = SEVERITY[diagnostic.severity ?? 1] ?? "error";
    const source = diagnostic.source !== undefined ? " [" + diagnostic.source + "]" : "";
    const code = diagnostic.code !== undefined ? " " + String(diagnostic.code) : "";
    return "  " + line + ":" + character + " " + severity + code + source + " " + diagnostic.message.replace(/\s+/g, " ").trim();
  });
  return file + ": " + diagnostics.length + " diagnostic" + (diagnostics.length === 1 ? "" : "s") + " (" + server + ")\n" + lines.join("\n");
}

function formatLocations(workspaceRoot: string, result: unknown, verb: string): string {
  const locations = Array.isArray(result) ? result : result === null || result === undefined ? [] : [result];
  const rendered = locations
    .filter((entry): entry is Location => typeof entry === "object" && entry !== null)
    .map((entry) => at(workspaceRoot, entry))
    .filter((entry): entry is string => entry !== null);
  if (rendered.length === 0) return "No " + verb + " found at that position.";
  const shown = rendered.slice(0, 200);
  return shown.join("\n") + (rendered.length > shown.length ? "\n(" + (rendered.length - shown.length) + " more not shown)" : "");
}

interface RawSymbol {
  name?: unknown;
  kind?: unknown;
  location?: Location;
  children?: unknown;
  range?: unknown;
  selectionRange?: unknown;
}

function flattenSymbols(workspaceRoot: string, symbols: unknown, depth = 0, out: string[] = []): string[] {
  if (!Array.isArray(symbols) || depth > 6 || out.length >= 200) return out;
  for (const raw of symbols) {
    if (typeof raw !== "object" || raw === null) continue;
    const symbol = raw as RawSymbol;
    if (typeof symbol.name !== "string") continue;
    const kind = typeof symbol.kind === "number" ? SYMBOL_KIND[symbol.kind] ?? "symbol" : "symbol";
    const where = symbol.location !== undefined && symbol.location !== null
      ? at(workspaceRoot, symbol.location)
      : null;
    out.push("  ".repeat(depth) + kind + " " + symbol.name + (where !== null ? "  " + where : ""));
    if (symbol.children !== undefined) flattenSymbols(workspaceRoot, symbol.children, depth + 1, out);
  }
  return out;
}

export function lspTool(manager: LspManager) {
  return defineTool({
    name: "Lsp",
    description:
      "Ask a language server about a file. action=diagnostics: type errors and warnings (give file). " +
      "action=hover: what a symbol is (file, line, character). action=definition: where it is defined. " +
      "action=references: every use of it. action=symbols: search symbols across the workspace (query). " +
      "line and character are 1-based, as in an editor's status bar.",
    isReadOnly: true,
    parameters: params,
    async execute(input, ctx): Promise<ToolOut> {
      const args = params.parse(input ?? {});
      const root = ctx.workspaceRoot;
      const resolveFile = (): string | { error: ToolOut } => {
        if (args.file === undefined) return { error: errorOut("Give a file for action=" + args.action + ".") };
        try {
          return safeResolveInside(root, args.file);
        } catch (error) {
          return { error: errorOut((error as Error).message) };
        }
      };
      const needPosition = (): ToolOut | null =>
        args.line !== undefined && args.character !== undefined
          ? null
          : errorOut("action=" + args.action + " needs line and character (1-based).");

      try {
        switch (args.action) {
          case "diagnostics": {
            const file = resolveFile();
            if (typeof file !== "string") return file.error;
            const { spec, absPath, diagnostics } = await manager.diagnostics(file, args.timeout_ms);
            return textOut(formatDiagnostics(root, path.relative(root, absPath).replace(/\\/g, "/"), diagnostics, spec.id, spec.command));
          }
          case "hover": {
            const missing = needPosition();
            if (missing !== null) return missing;
            const file = resolveFile();
            if (typeof file !== "string") return file.error;
            const { spec, result } = await manager.hover(file, args.line ?? 1, args.character ?? 1);
            const text = markupText((result as { contents?: unknown } | null)?.contents);
            return textOut(text === "" ? "No hover information (" + spec.id + ")." : text + "\n\n(" + spec.id + ")");
          }
          case "definition": {
            const missing = needPosition();
            if (missing !== null) return missing;
            const file = resolveFile();
            if (typeof file !== "string") return file.error;
            const { spec, result } = await manager.definition(file, args.line ?? 1, args.character ?? 1);
            return textOut(formatLocations(root, result, "definition") + "\n(" + spec.id + ")");
          }
          case "references": {
            const missing = needPosition();
            if (missing !== null) return missing;
            const file = resolveFile();
            if (typeof file !== "string") return file.error;
            const { spec, result } = await manager.references(file, args.line ?? 1, args.character ?? 1);
            return textOut(formatLocations(root, result, "references") + "\n(" + spec.id + ")");
          }
          case "symbols": {
            const { results } = await manager.symbols(args.query ?? "");
            const lines: string[] = [];
            for (const entry of results) {
              const body = entry.result as { error?: unknown } | null;
              if (typeof body?.error === "string") {
                lines.push(entry.spec.id + ": " + body.error);
                continue;
              }
              const symbols = flattenSymbols(root, entry.result);
              if (symbols.length > 0) lines.push(entry.spec.id + ":", ...symbols);
            }
            return textOut(lines.length === 0 ? "No matching symbols." : lines.join("\n"));
          }
        }
      } catch (error) {
        return errorOut((error as Error).message);
      }
    },
  });
}
