/**
 * normalize-tools.ts (spec 13 / master §8.1): takes zod tool schemas, converts
 * to draft-07 JSON Schema (zod 4 builtin), and munges into provider-strict
 * shapes so every provider receives an acceptable function/tool declaration.
 * Original munging rules — no vendor-specific code paths conceptualized from
 * undocumented behavior; all rules are from public provider API docs.
 */
import { z, type ZodType } from "zod";
import type { ToolParameters, ToolSchema } from "./types.js";

/** zod → draft-07 JSON Schema (input shape; the "arguments" object). */
export function zodToDraft07(schema: ZodType, title?: string): ToolParameters {
  const json = z.toJSONSchema(schema, { target: "draft-7", io: "input" }) as ToolParameters;
  return title && typeof json === "object" && !Array.isArray(json)
    ? { ...json, title }
    : json;
}

type JsonNode = unknown;

function deepStrip(node: JsonNode, keys: string[]): JsonNode {
  if (Array.isArray(node)) return node.map((v) => deepStrip(v, keys));
  if (node !== null && typeof node === "object") {
    const out: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(node as Record<string, unknown>)) {
      if (keys.includes(k)) continue;
      out[k] = deepStrip(v, keys);
    }
    return out;
  }
  return node;
}

function ensureObjectRoot(params: ToolParameters): ToolParameters {
  if (
    params &&
    typeof params === "object" &&
    !Array.isArray(params) &&
    (params as Record<string, unknown>).type === "object"
  ) {
    return params;
  }
  // wrap non-object bodies so providers never receive array/primitive roots
  return { type: "object", properties: { value: params ?? { type: "null" } }, required: [] };
}

/** OpenAI / OpenAI-compatible function tools. */
export function toOpenAITools(tools: ToolSchema[]): Array<{
  type: "function";
  function: { name: string; description: string; parameters: ToolParameters };
}> {
  return tools.map((t) => ({
    type: "function",
    function: {
      name: t.name,
      description: t.description,
      parameters: ensureObjectRoot(t.parameters),
    },
  }));
}

/** Anthropic content tools. */
export function toAnthropicTools(tools: ToolSchema[]): Array<{
  name: string;
  description: string;
  input_schema: ToolParameters;
}> {
  return tools.map((t) => ({
    name: t.name,
    description: t.description,
    input_schema: ensureObjectRoot(t.parameters),
  }));
}

/** The JSON-Schema subset Gemini's function declarations accept. */
const GEMINI_SCHEMA_KEYS = new Set([
  "type", "format", "description", "nullable", "enum", "items", "properties", "required",
  "minItems", "maxItems", "minimum", "maximum", "minLength", "maxLength", "pattern", "anyOf",
]);

/**
 * Keeps only supported keywords. Walks the schema structurally, so a tool
 * property that happens to be named `title` or `default` survives.
 */
function sanitizeGeminiSchema(node: JsonNode): JsonNode {
  if (node === null || typeof node !== "object" || Array.isArray(node)) return node;
  const source = node as Record<string, unknown>;
  const out: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(source)) {
    if (!GEMINI_SCHEMA_KEYS.has(key)) continue;
    if (key === "properties" && value !== null && typeof value === "object") {
      out.properties = Object.fromEntries(
        Object.entries(value as Record<string, unknown>).map(([k, v]) => [k, sanitizeGeminiSchema(v)]),
      );
    } else if (key === "items") {
      out.items = sanitizeGeminiSchema(value);
    } else if (key === "anyOf" && Array.isArray(value)) {
      out.anyOf = value.map(sanitizeGeminiSchema);
    } else if (key === "type" && Array.isArray(value)) {
      // draft-07 nullable unions: ["string", "null"] → type + nullable
      const types = value.filter((t) => t !== "null");
      out.type = types[0] ?? "string";
      if (types.length !== value.length) out.nullable = true;
    } else {
      out[key] = value;
    }
  }
  return out;
}

/** Gemini FunctionDeclarations — public docs: a restricted OpenAPI-style schema. */
export function toGeminiTools(tools: ToolSchema[]): Array<{
  functionDeclarations: Array<{ name: string; description: string; parameters?: ToolParameters }>;
}> {
  return [
    {
      functionDeclarations: tools.map((t) => {
        const parameters = sanitizeGeminiSchema(ensureObjectRoot(t.parameters)) as Record<string, unknown>;
        const hasProperties =
          parameters.properties !== undefined &&
          Object.keys(parameters.properties as Record<string, unknown>).length > 0;
        return {
          name: t.name,
          description: t.description,
          // the API rejects an OBJECT schema with no properties, so omit it
          ...(hasProperties ? { parameters: parameters as ToolParameters } : {}),
        };
      }),
    },
  ];
}

/** Generic draft-07 passthrough with `$schema` removed (json-tool-fallback, MCP). */
export function toDraft07Tools(tools: ToolSchema[]): ToolSchema[] {
  return tools.map((t) => ({
    name: t.name,
    description: t.description,
    parameters: deepStrip(ensureObjectRoot(t.parameters), ["$schema", "$id"]) as ToolParameters,
  }));
}
