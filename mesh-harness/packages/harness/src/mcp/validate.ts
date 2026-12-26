/**
 * Lite draft-07 schema validation (spec 8): a structural subset sufficient
 * for MCP server-provided input Schemas — no new dependencies (decision
 * recorded: full AJV can come later via the sdk/validation provider).
 */
export interface SchemaError {
  path: string;
  message: string;
}

const PRIMITIVE_TYPES = new Set(["string", "number", "integer", "boolean", "object", "array", "null"]);

function isObjectOfType(value: unknown, t: string): boolean {
  switch (t) {
    case "string": return typeof value === "string";
    case "boolean": return typeof value === "boolean";
    case "null": return value === null;
    case "integer": return typeof value === "number" && Number.isInteger(value);
    case "number": return typeof value === "number" && !Number.isNaN(value);
    case "array": return Array.isArray(value);
    case "object": return typeof value === "object" && value !== null && !Array.isArray(value);
    default: return false; // unknown type keyword → permissive
  }
}

function typeOfSchema(schema: Record<string, unknown>): string[] {
  if (!("type" in schema)) return []; // no type constraint → permissive
  const t = schema["type"];
  if (typeof t === "string") return [t];
  if (Array.isArray(t)) {
    return t.filter((x): x is string => typeof x === "string" && PRIMITIVE_TYPES.has(x));
  }
  return [];
}

function validateProperty(value: unknown, key: string, schema: Record<string, unknown>, errors: SchemaError[], depth: number): void {
  const path = key.length > 0 ? key : "";
  const types = typeOfSchema(schema);
  if (value === null && types.length === 0 && schema["nullable"] === true) return; // rare extension; tolerate
  if (types.length > 0 && !types.some((t) => t === "null" || value === null ? true : isObjectOfType(value, t))) {
    if (!types.some((t) => isObjectOfType(value, t)) && !(types.includes("null") && value === null)) {
      errors.push({ path, message: "expected type " + types.join(" | ") });
      return;
    }
  }
  if ("enum" in schema && Array.isArray(schema["enum"])) {
    const allowed = schema["enum"] as unknown[];
    if (!allowed.some((v) => JSON.stringify(v) === JSON.stringify(value))) {
      errors.push({ path, message: "must be one of " + JSON.stringify(allowed.slice(0, 5)) });
      return;
    }
  }
  if (types[0] === "array" && Array.isArray(value)) {
    const minItems = schema["minItems"];
    const maxItems = schema["maxItems"];
    if (typeof minItems === "number" && value.length < minItems) {
      errors.push({ path, message: "array needs at least " + minItems + " item(s)" });
      return;
    }
    if (typeof maxItems === "number" && value.length > maxItems) {
      errors.push({ path, message: "array allows at most " + maxItems + " item(s)" });
      return;
    }
    if (depth < 8) {
      const items = schema["items"];
      if (items !== undefined && items !== null && typeof items === "object" && !Array.isArray(items)) {
        value.forEach((item, i) => {
          validateProperty(item, path === "" ? String(i) : path + "[" + i + "]", items as Record<string, unknown>, errors, depth + 1);
        });
      }
    }
    return;
  }
  if (types[0] === "object" && typeof value === "object" && value !== null && depth < 8) {
    const props = schema["properties"];
    const required = Array.isArray(schema["required"]) ? (schema["required"] as string[]) : [];
    for (const req of required) {
      if (!(req in value)) errors.push({ path: path === "" ? req : path + "." + req, message: "missing required property" });
    }
    if (props !== undefined && typeof props === "object" && props !== null) {
      for (const [pk, ps] of Object.entries(props as Record<string, unknown>)) {
        if (pk in value && ps !== undefined && ps !== null && typeof ps === "object" && !Array.isArray(ps)) {
          validateProperty((value as Record<string, unknown>)[pk], path === "" ? pk : path + "." + pk, ps as Record<string, unknown>, errors, depth + 1);
        }
      }
    }
  }
}

/** Validates `value` against a draft-07 schema subset. */
export function validateDraft07(value: unknown, schema: unknown): { ok: true } | { ok: false; message: string } {
  if (schema === undefined || schema === null || typeof schema !== "object" || Array.isArray(schema)) {
    return { ok: true }; // no usable schema → permissive (server-driven trust)
  }
  const errors: SchemaError[] = [];
  validateProperty(value, "", schema as Record<string, unknown>, errors, 0);
  if (errors.length === 0) return { ok: true };
  return { ok: false, message: errors.slice(0, 6).map((e) => (e.path === "" ? e.message : e.path + ": " + e.message)).join("; ") };
}
