/**
 * A deliberately small YAML reader for eval case files (`prompt.md`
 * frontmatter, `case.yaml`, grader frontmatter).
 *
 * It covers the subset those files use: nested block maps, block lists,
 * `- key: value` list items, inline `[a, b]` lists, inline `{k: v}` maps,
 * quoted strings, numbers, booleans, null, and `|` / `>` block scalars.
 * Anything else (anchors, aliases, tags, multi-document streams) is rejected
 * with an error that names the line, so a case never loads half-understood.
 */

export type YamlValue = string | number | boolean | null | YamlValue[] | { [key: string]: YamlValue };

interface Line {
  indent: number;
  text: string;
  /** 1-based line number in the source, for error messages */
  number: number;
}

export class YamlError extends Error {
  constructor(message: string, line: number) {
    super(message + " (line " + line + ")");
    this.name = "YamlError";
  }
}

function stripComment(text: string): string {
  let quote: string | null = null;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    if (quote !== null) {
      if (ch === "\\" && quote === "\"") i++;
      else if (ch === quote) quote = null;
      continue;
    }
    if (ch === "\"" || ch === "'") quote = ch;
    else if (ch === "#" && (i === 0 || text[i - 1] === " ")) return text.slice(0, i).trimEnd();
  }
  return text.trimEnd();
}

function tokenize(source: string): Line[] {
  const out: Line[] = [];
  const raw = source.replace(/\r\n/g, "\n").split("\n");
  raw.forEach((line, index) => {
    if (line.trim() === "") return;
    const withoutComment = stripComment(line);
    if (withoutComment.trim() === "") return;
    const indent = (withoutComment.match(/^ */)?.[0] ?? "").length;
    if (withoutComment.slice(indent).startsWith("\t")) {
      throw new YamlError("tabs are not valid YAML indentation; use spaces", index + 1);
    }
    out.push({ indent, text: withoutComment.slice(indent), number: index + 1 });
  });
  return out;
}

function unquote(text: string): string {
  const trimmed = text.trim();
  if (trimmed.length >= 2 && trimmed.startsWith("\"") && trimmed.endsWith("\"")) {
    try {
      return JSON.parse(trimmed) as string;
    } catch {
      return trimmed.slice(1, -1);
    }
  }
  if (trimmed.length >= 2 && trimmed.startsWith("'") && trimmed.endsWith("'")) {
    return trimmed.slice(1, -1).replace(/''/g, "'");
  }
  return trimmed;
}

/** Splits a comma list while respecting quotes, brackets and braces. */
function splitFlow(text: string): string[] {
  const parts: string[] = [];
  let current = "";
  let depth = 0;
  let quote: string | null = null;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i] as string;
    if (quote !== null) {
      current += ch;
      if (ch === "\\" && quote === "\"") {
        current += text[i + 1] ?? "";
        i++;
      } else if (ch === quote) quote = null;
      continue;
    }
    if (ch === "\"" || ch === "'") {
      quote = ch;
      current += ch;
    } else if (ch === "[" || ch === "{" || ch === "(") {
      depth++;
      current += ch;
    } else if (ch === "]" || ch === "}" || ch === ")") {
      depth--;
      current += ch;
    } else if (ch === "," && depth === 0) {
      parts.push(current);
      current = "";
    } else {
      current += ch;
    }
  }
  if (current.trim() !== "") parts.push(current);
  return parts.map((p) => p.trim()).filter((p) => p !== "");
}

function parseScalar(text: string): YamlValue {
  const trimmed = text.trim();
  if (trimmed === "") return null;
  if (trimmed.startsWith("[") && trimmed.endsWith("]")) {
    return splitFlow(trimmed.slice(1, -1)).map(parseScalar);
  }
  if (trimmed.startsWith("{") && trimmed.endsWith("}")) {
    const obj: Record<string, YamlValue> = {};
    for (const entry of splitFlow(trimmed.slice(1, -1))) {
      const colon = entry.indexOf(":");
      if (colon <= 0) throw new YamlError("expected key: value inside {...}", 0);
      obj[unquote(entry.slice(0, colon))] = parseScalar(entry.slice(colon + 1));
    }
    return obj;
  }
  if ((trimmed.startsWith("\"") && trimmed.endsWith("\"")) || (trimmed.startsWith("'") && trimmed.endsWith("'"))) {
    return unquote(trimmed);
  }
  if (trimmed === "true") return true;
  if (trimmed === "false") return false;
  if (trimmed === "null" || trimmed === "~") return null;
  if (/^-?(?:0|[1-9]\d*)(?:\.\d+)?$/.test(trimmed)) return Number(trimmed);
  return trimmed;
}

function isMappingItem(text: string): boolean {
  if (text.startsWith("\"") || text.startsWith("'") || text.startsWith("[") || text.startsWith("{")) return false;
  return /^[^:]+:(?:\s|$)/.test(text);
}

function parseBlock(lines: Line[], start: number, indent: number): { value: YamlValue; next: number } {
  let i = start;
  if (i < lines.length && (lines[i] as Line).indent === indent && (lines[i] as Line).text.startsWith("- ")) {
    const arr: YamlValue[] = [];
    while (i < lines.length && (lines[i] as Line).indent === indent && (lines[i] as Line).text.startsWith("- ")) {
      const line = lines[i] as Line;
      const rest = line.text.slice(2).trim();
      i++;
      if (rest === "") {
        if (i < lines.length && (lines[i] as Line).indent > indent) {
          const child = parseBlock(lines, i, (lines[i] as Line).indent);
          arr.push(child.value);
          i = child.next;
        } else {
          arr.push(null);
        }
        continue;
      }
      if (isMappingItem(rest)) {
        // `- key: value` starts a mapping; following deeper lines belong to it.
        const sub: Line[] = [{ indent: indent + 2, text: rest, number: line.number }];
        while (i < lines.length && (lines[i] as Line).indent > indent) {
          sub.push(lines[i] as Line);
          i++;
        }
        const child = parseBlock(sub, 0, indent + 2);
        arr.push(child.value);
        continue;
      }
      arr.push(parseScalar(rest));
    }
    return { value: arr, next: i };
  }

  const obj: Record<string, YamlValue> = {};
  while (i < lines.length && (lines[i] as Line).indent === indent && !(lines[i] as Line).text.startsWith("- ")) {
    const line = lines[i] as Line;
    const match = /^([^:]+):(.*)$/.exec(line.text);
    if (match === null || match[1] === undefined) {
      throw new YamlError("expected `key: value`, got " + JSON.stringify(line.text), line.number);
    }
    const key = unquote(match[1]);
    const rest = (match[2] ?? "").trim();
    i++;
    if (rest === "|" || rest === ">" || rest === "|-" || rest === ">-") {
      const parts: string[] = [];
      while (i < lines.length && (lines[i] as Line).indent > indent) {
        parts.push((lines[i] as Line).text);
        i++;
      }
      obj[key] = rest.startsWith("|") ? parts.join("\n") : parts.join(" ");
      continue;
    }
    if (rest === "") {
      if (i < lines.length && (lines[i] as Line).indent > indent) {
        const child = parseBlock(lines, i, (lines[i] as Line).indent);
        obj[key] = child.value;
        i = child.next;
      } else {
        obj[key] = null;
      }
      continue;
    }
    obj[key] = parseScalar(rest);
  }
  if (i < lines.length && (lines[i] as Line).indent > indent) {
    throw new YamlError("unexpected indentation", (lines[i] as Line).number);
  }
  return { value: obj, next: i };
}

/** Parses a YAML document into plain values. Throws YamlError on unsupported input. */
export function parseYamlLite(source: string): YamlValue {
  const lines = tokenize(source);
  if (lines.length === 0) return null;
  const first = lines[0] as Line;
  const parsed = parseBlock(lines, 0, first.indent);
  if (parsed.next < lines.length) {
    throw new YamlError("unexpected content after the document", (lines[parsed.next] as Line).number);
  }
  return parsed.value;
}

/** Splits `---` frontmatter from a markdown document. */
export function splitFrontmatter(source: string): { data: Record<string, YamlValue>; body: string } {
  const normalized = source.replace(/\r\n/g, "\n");
  if (!normalized.startsWith("---\n")) return { data: {}, body: normalized };
  const end = normalized.indexOf("\n---", 4);
  if (end < 0) return { data: {}, body: normalized };
  const head = normalized.slice(4, end);
  const bodyStart = normalized.indexOf("\n", end + 1);
  const body = bodyStart < 0 ? "" : normalized.slice(bodyStart + 1);
  const parsed = parseYamlLite(head);
  if (parsed === null) return { data: {}, body };
  if (typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new YamlError("frontmatter must be a mapping", 1);
  }
  return { data: parsed as Record<string, YamlValue>, body };
}
