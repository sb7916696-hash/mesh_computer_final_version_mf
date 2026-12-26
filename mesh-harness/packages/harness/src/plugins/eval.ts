/**
 * `thevel plugin eval`: run a plugin's eval suite and score it.
 *
 * The case format follows the one documented for Claude Code plugins: a case
 * directory holds `prompt.md` (frontmatter + prompt) and/or `case.yaml`
 * (`execution.*`, `context.*`, `graders`), plus one grader per file under
 * `graders/`. Graders are `regex`, `tool_used`, `tool_order`, `file_exists`
 * and `llm`; each run is a fresh `thevel -p` child in a temporary workspace.
 *
 * What this deliberately does not do (see `docs/claude-code-compat.md`):
 * `baseline` graders, MCP mocks, `scaffold_script` (unless `--scaffold`),
 * `history_file` cases, report publishing, and the HTML report's images.
 */
import { spawn } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { version } from "../meta.js";
import { splitFrontmatter, type YamlValue } from "./yaml-lite.js";

export const GRADER_TYPES = ["regex", "tool_used", "tool_order", "file_exists", "llm", "baseline"] as const;
export type GraderType = (typeof GRADER_TYPES)[number];

export type GraderTarget = "last_message" | "trace" | "files" | "mock_calls" | { source: "file"; path: string };

export interface ToolMatch {
  tool: string;
  inputMatch?: string;
}

export interface EvalGrader {
  name: string;
  type: GraderType;
  weight: number;
  arm?: "with-only" | "both";
  pattern?: string;
  flags?: string;
  match?: string;
  target?: GraderTarget;
  tool?: string;
  inputMatch?: string;
  min?: number;
  max?: number;
  before?: ToolMatch;
  after?: ToolMatch;
  filePath?: string;
  exists?: boolean;
  criteria?: string;
  focus?: GraderTarget;
  baselineFile?: string;
}

export interface EvalCase {
  name: string;
  description: string;
  dir: string;
  prompt: string;
  tags: string[];
  runs: number;
  model?: string;
  maxTurns: number;
  timeoutSeconds: number;
  allowedTools: string[];
  appendSystemPrompt?: string;
  env: Record<string, string>;
  graders: EvalGrader[];
  warnings: string[];
  scaffoldScript?: string;
}

export interface EvalCaseError {
  case: string;
  dir: string;
  error: string;
}

export interface ToolCall {
  tool: string;
  input: unknown;
}

export interface EvalRunRequest {
  prompt: string;
  cwd: string;
  env: Record<string, string>;
  pluginDir: string | null;
  provider?: string;
  model?: string;
  maxTurns?: number;
  appendSystemPrompt?: string;
  allowedTools: string[];
  timeoutMs: number;
}

export interface EvalRunResult {
  finalText: string;
  toolCalls: ToolCall[];
  events: Array<Record<string, unknown>>;
  error: string | null;
  authFailed: boolean;
  exitCode: number | null;
}

export type EvalRunner = (request: EvalRunRequest) => Promise<EvalRunResult>;

export interface GraderVerdict {
  name: string;
  type: GraderType;
  weight: number;
  scored: boolean;
  passed: boolean;
  explanation: string;
}

export interface EvalArmRun {
  index: number;
  score: number;
  error: string | null;
  finalText: string;
  toolCalls: ToolCall[];
  files: string[];
  graders: GraderVerdict[];
}

export interface EvalCaseResult {
  name: string;
  dir: string;
  tags: string[];
  prompt: string;
  graders: EvalGrader[];
  aggregates: { score: number; delta?: number };
  arms: { with: EvalArmRun[]; without?: EvalArmRun[] };
}

export interface EvalSuiteResult {
  schemaVersion: 1;
  harnessVersion: string;
  partial: boolean;
  partialReason: string | null;
  threshold: number;
  model: string | null;
  ablation: "none" | "with-without";
  evalDir: string;
  durationSeconds: number;
  costUsd: 0;
  aggregates: {
    overallScore: number;
    casesPassed: number;
    casesTotal: number;
    meanDelta?: number;
  };
  cases: EvalCaseResult[];
  loadErrors: EvalCaseError[];
}

export interface EvalCommandOptions {
  target: string;
  caseGlob?: string;
  tags: string[];
  runs?: number;
  provider?: string;
  model?: string;
  judgeModel?: string;
  threshold: number;
  ablation?: "none" | "with-without";
  evalDir?: string;
  outputDir?: string;
  json?: string | true;
  concurrency: number;
  allowedTools: string[];
  scaffold: boolean;
  keepTemp: boolean;
  quiet: boolean;
}

/* ------------------------------------------------------------------ */
/* YAML value helpers                                                  */
/* ------------------------------------------------------------------ */

function isRecord(value: YamlValue | unknown): value is Record<string, YamlValue> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function asString(value: YamlValue | undefined): string | undefined {
  return typeof value === "string" ? value : undefined;
}

function asNumber(value: YamlValue | undefined): number | undefined {
  return typeof value === "number" && Number.isFinite(value) ? value : undefined;
}

function asBoolean(value: YamlValue | undefined): boolean | undefined {
  return typeof value === "boolean" ? value : undefined;
}

function asStringList(value: YamlValue | undefined): string[] | undefined {
  if (!Array.isArray(value)) return undefined;
  return value.filter((v): v is string => typeof v === "string");
}

function asStringRecord(value: YamlValue | undefined): Record<string, string> | undefined {
  if (!isRecord(value)) return undefined;
  const out: Record<string, string> = {};
  for (const [k, v] of Object.entries(value)) if (typeof v === "string") out[k] = v;
  return out;
}

function checkKeys(data: Record<string, YamlValue>, allowed: readonly string[], where: string): void {
  const unknown = Object.keys(data).filter((k) => !allowed.includes(k));
  if (unknown.length > 0) throw new Error(where + ": unknown key" + (unknown.length > 1 ? "s" : "") + " " + unknown.join(", "));
}

/* ------------------------------------------------------------------ */
/* Case discovery                                                      */
/* ------------------------------------------------------------------ */

const MANIFESTS = ["plugin.json", ".claude-plugin/plugin.json", ".vel-plugin/plugin.json"];
const PROMPT_KEYS = [
  "schema_version", "name", "description", "tags", "plugins", "runs", "expected_outcome",
  "model", "max_turns", "timeout_seconds", "allowed_tools", "append_system_prompt", "env",
] as const;
const CASE_KEYS = ["schema_version", "name", "description", "tags", "plugins", "runs", "expected_outcome", "execution", "context", "graders"] as const;
const EXECUTION_KEYS = ["prompt", "model", "max_turns", "timeout_seconds", "allowed_tools", "append_system_prompt", "env"] as const;
const CONTEXT_KEYS = ["scaffold_script", "history_file", "add_dirs"] as const;
const GRADER_KEYS = [
  "type", "weight", "arm", "pattern", "flags", "match", "target", "tool", "input_match",
  "min", "max", "before", "after", "path", "exists", "criteria", "focus", "baseline_file", "name",
] as const;

function readManifest(root: string): Record<string, unknown> | null {
  for (const rel of MANIFESTS) {
    try {
      const parsed: unknown = JSON.parse(fs.readFileSync(path.join(root, rel), "utf-8"));
      if (typeof parsed === "object" && parsed !== null && !Array.isArray(parsed)) return parsed as Record<string, unknown>;
    } catch { /* try the next manifest location */ }
  }
  return null;
}

/** Nearest directory at or above `start` that holds a plugin manifest. */
export function findPluginRoot(start: string): string | null {
  let dir = path.resolve(start);
  for (let depth = 0; depth < 12; depth++) {
    if (readManifest(dir) !== null) return dir;
    const parent = path.dirname(dir);
    if (parent === dir) return null;
    dir = parent;
  }
  return null;
}

function manifestEvalDir(root: string): string | null {
  const manifest = readManifest(root);
  const experimental = manifest?.experimental;
  if (typeof experimental === "object" && experimental !== null && !Array.isArray(experimental)) {
    const value = (experimental as Record<string, unknown>).evals;
    if (typeof value === "string") return value;
  }
  return null;
}

function safeEvalDirName(name: string): string | null {
  if (path.isAbsolute(name)) return null;
  const parts = name.replace(/\\/g, "/").split("/");
  if (parts.some((p) => p === "" || p === "." || p === "..")) return null;
  return parts.join(path.sep);
}

export function resolveEvalDir(pluginRoot: string, override: string | undefined, warnings: string[]): string {
  const manifestValue = manifestEvalDir(pluginRoot);
  const chosen = override ?? manifestValue ?? "evals";
  const safe = safeEvalDirName(chosen);
  if (safe === null) {
    if (override !== undefined) throw new Error("--eval-dir must be a relative path without ..: " + override);
    warnings.push("manifest experimental.evals is not a usable relative path; using evals/");
    return path.join(pluginRoot, "evals");
  }
  return path.join(pluginRoot, safe);
}

function isCaseDir(dir: string): boolean {
  return fs.existsSync(path.join(dir, "prompt.md")) || fs.existsSync(path.join(dir, "case.yaml"));
}

/** Finds case directories under the eval directory, skipping results and mocks. */
export function findCaseDirs(evalDir: string): string[] {
  const out: string[] = [];
  const walk = (dir: string, depth: number): void => {
    if (depth > 8) return;
    let entries: fs.Dirent[];
    try {
      entries = fs.readdirSync(dir, { withFileTypes: true });
    } catch {
      return;
    }
    if (isCaseDir(dir) && path.resolve(dir) !== path.resolve(evalDir)) {
      out.push(dir);
      return;
    }
    for (const entry of entries) {
      if (!entry.isDirectory()) continue;
      if (["results", "mocks", "node_modules", ".git"].includes(entry.name)) continue;
      walk(path.join(dir, entry.name), depth + 1);
    }
  };
  walk(evalDir, 0);
  return out.sort();
}

/* ------------------------------------------------------------------ */
/* Case + grader parsing                                               */
/* ------------------------------------------------------------------ */

function parseTarget(value: YamlValue | undefined, where: string): GraderTarget | undefined {
  if (value === undefined || value === null) return undefined;
  if (typeof value === "string") {
    if (!["last_message", "trace", "files", "mock_calls"].includes(value)) {
      throw new Error(where + ": target must be last_message, trace, files, mock_calls, or { source: file, path }");
    }
    return value as GraderTarget;
  }
  if (isRecord(value)) {
    const source = asString(value.source);
    const file = asString(value.path);
    if (source !== "file" || file === undefined) throw new Error(where + ": a target object must be { source: file, path: <path> }");
    return { source: "file", path: file };
  }
  throw new Error(where + ": invalid target");
}

function parseToolMatch(value: YamlValue | undefined, where: string): ToolMatch | undefined {
  if (value === undefined) return undefined;
  if (typeof value === "string") return { tool: value };
  if (isRecord(value)) {
    const tool = asString(value.tool);
    if (tool === undefined) throw new Error(where + ": expected a tool name or { tool, input_match }");
    const input = asString(value.input_match);
    return { tool, ...(input !== undefined ? { inputMatch: input } : {}) };
  }
  throw new Error(where + ": expected a tool name or { tool, input_match }");
}

function parseGrader(data: Record<string, YamlValue>, name: string, body: string, where: string): EvalGrader {
  checkKeys(data, GRADER_KEYS, where);
  const type = asString(data.type);
  if (type === undefined || !(GRADER_TYPES as readonly string[]).includes(type)) {
    throw new Error(where + ": type must be one of " + GRADER_TYPES.join(", "));
  }
  const arm = asString(data.arm);
  if (arm !== undefined && arm !== "with-only" && arm !== "both") throw new Error(where + ": arm must be with-only or both");
  const weight = asNumber(data.weight) ?? 1;
  if (weight <= 0) throw new Error(where + ": weight must be positive");

  const grader: EvalGrader = {
    name,
    type: type as GraderType,
    weight,
    ...(arm !== undefined ? { arm } : {}),
  };

  switch (grader.type) {
    case "regex": {
      const pattern = asString(data.pattern);
      if (pattern === undefined) throw new Error(where + ": regex needs a pattern");
      grader.pattern = pattern;
      grader.flags = asString(data.flags) ?? "";
      grader.match = asString(data.match) ?? "contains";
      grader.target = parseTarget(data.target, where) ?? "last_message";
      break;
    }
    case "tool_used": {
      const tool = asString(data.tool);
      if (tool === undefined) throw new Error(where + ": tool_used needs a tool");
      grader.tool = tool;
      grader.inputMatch = asString(data.input_match);
      grader.min = asNumber(data.min) ?? 1;
      grader.max = asNumber(data.max) ?? Number.POSITIVE_INFINITY;
      if (grader.min < 0 || grader.max < grader.min) throw new Error(where + ": min/max are not a valid range");
      break;
    }
    case "tool_order": {
      grader.before = parseToolMatch(data.before, where + " before");
      grader.after = parseToolMatch(data.after, where + " after");
      if (grader.before === undefined || grader.after === undefined) throw new Error(where + ": tool_order needs before and after");
      break;
    }
    case "file_exists": {
      const filePath = asString(data.path);
      if (filePath === undefined) throw new Error(where + ": file_exists needs a path");
      grader.filePath = filePath;
      grader.exists = asBoolean(data.exists) ?? true;
      break;
    }
    case "llm": {
      const criteria = asString(data.criteria) ?? body.trim();
      if (criteria === "") throw new Error(where + ": llm needs criteria (frontmatter criteria or a body)");
      grader.criteria = criteria;
      grader.focus = parseTarget(data.focus, where) ?? "last_message";
      break;
    }
    case "baseline": {
      const file = asString(data.baseline_file);
      if (file === undefined) throw new Error(where + ": baseline needs baseline_file");
      grader.baselineFile = file;
      grader.criteria = asString(data.criteria) ?? body.trim();
      // Kept in the type for schema honesty, but not implemented: refuse the case
      // rather than silently scoring it differently from Claude Code.
      throw new Error(where + ": baseline graders are not supported by THE-VEL yet");
    }
  }
  return grader;
}

function parseCase(caseDir: string, warnings: string[]): EvalCase {
  const promptFile = path.join(caseDir, "prompt.md");
  const yamlFile = path.join(caseDir, "case.yaml");
  const hasPrompt = fs.existsSync(promptFile);
  const hasYaml = fs.existsSync(yamlFile);
  if (!hasPrompt && !hasYaml) throw new Error("not a case directory (no prompt.md or case.yaml)");

  const promptFileData = hasPrompt ? splitFrontmatter(fs.readFileSync(promptFile, "utf-8")) : { data: {}, body: "" };
  const caseData = hasYaml ? splitFrontmatter(fs.readFileSync(yamlFile, "utf-8")) : { data: {}, body: "" };
  checkKeys(promptFileData.data, PROMPT_KEYS, "prompt.md");
  checkKeys(caseData.data, CASE_KEYS, "case.yaml");

  const execution = isRecord(caseData.data.execution) ? caseData.data.execution : {};
  checkKeys(execution, EXECUTION_KEYS, "case.yaml execution");
  const context = isRecord(caseData.data.context) ? caseData.data.context : {};
  checkKeys(context, CONTEXT_KEYS, "case.yaml context");

  const pick = <T>(promptValue: T | undefined, yamlValue: T | undefined, fallback: T): T =>
    promptValue ?? yamlValue ?? fallback;

  const name = pick(asString(promptFileData.data.name), asString(caseData.data.name), path.basename(caseDir));
  const description = pick(asString(promptFileData.data.description), asString(caseData.data.description), "");
  const tags = pick(asStringList(promptFileData.data.tags), asStringList(caseData.data.tags), []);
  const runs = pick(asNumber(promptFileData.data.runs), asNumber(caseData.data.runs), 3);
  const model = pick(asString(promptFileData.data.model), asString(execution.model), undefined);
  const maxTurns = pick(asNumber(promptFileData.data.max_turns), asNumber(execution.max_turns), 10);
  const timeoutSeconds = pick(asNumber(promptFileData.data.timeout_seconds), asNumber(execution.timeout_seconds), 300);
  const allowedTools = pick(asStringList(promptFileData.data.allowed_tools), asStringList(execution.allowed_tools), []);
  const appendSystemPrompt = pick(asString(promptFileData.data.append_system_prompt), asString(execution.append_system_prompt), undefined);
  const env = pick(asStringRecord(promptFileData.data.env), asStringRecord(execution.env), {});

  if (runs < 1 || runs > 50) throw new Error("runs must be between 1 and 50");
  if (maxTurns < 1 || maxTurns > 200) throw new Error("max_turns must be between 1 and 200");
  if (timeoutSeconds < 1 || timeoutSeconds > 3600) throw new Error("timeout_seconds must be between 1 and 3600");
  for (const key of Object.keys(env)) {
    if (!/^EVAL_[A-Z0-9_]*$/.test(key)) throw new Error("env keys must match EVAL_[A-Z0-9_]*; got " + key);
  }

  const prompt = hasPrompt && promptFileData.body.trim() !== ""
    ? promptFileData.body
    : asString(execution.prompt) ?? "";
  if (prompt.trim() === "") throw new Error("the case has no prompt");

  const graders: EvalGrader[] = [];
  const inlineGraders = caseData.data.graders;
  if (inlineGraders !== undefined) {
    if (!Array.isArray(inlineGraders)) throw new Error("case.yaml graders must be a list");
    inlineGraders.forEach((entry, index) => {
      if (!isRecord(entry)) throw new Error("case.yaml graders[" + index + "] must be a mapping");
      const graderName = asString(entry.name) ?? "grader-" + (index + 1);
      graders.push(parseGrader(entry, graderName, "", "case.yaml graders[" + index + "]"));
    });
  }
  const gradersDir = path.join(caseDir, "graders");
  if (fs.existsSync(gradersDir)) {
    const files = fs.readdirSync(gradersDir).filter((f) => f.endsWith(".md")).sort();
    for (const file of files) {
      const parsed = splitFrontmatter(fs.readFileSync(path.join(gradersDir, file), "utf-8"));
      graders.push(parseGrader(parsed.data, file.replace(/\.md$/, ""), parsed.body, "graders/" + file));
    }
  }
  if (graders.length === 0) throw new Error("the case has no graders (add graders/<name>.md or case.yaml graders)");

  if (asString(context.history_file) !== undefined) {
    throw new Error("context.history_file is not supported by THE-VEL evals yet");
  }
  const scaffoldScript = asString(context.scaffold_script);
  if (scaffoldScript !== undefined) warnings.push(name + ": scaffold_script runs only with --scaffold");
  if (fs.existsSync(path.join(caseDir, "mocks"))) warnings.push(name + ": mocks/ is ignored (plugin MCP servers are not started)");

  return {
    name,
    description,
    dir: caseDir,
    prompt,
    tags,
    runs,
    ...(model !== undefined ? { model } : {}),
    maxTurns,
    timeoutSeconds,
    allowedTools,
    ...(appendSystemPrompt !== undefined ? { appendSystemPrompt } : {}),
    env,
    graders,
    warnings,
    ...(scaffoldScript !== undefined ? { scaffoldScript } : {}),
  };
}

/* ------------------------------------------------------------------ */
/* Default runner                                                      */
/* ------------------------------------------------------------------ */

const ENV_KEEP = /^(PATH|PATHEXT|SYSTEMROOT|SYSTEMDRIVE|WINDIR|COMSPEC|TEMP|TMP|TZ|LANG|LC_[A-Z]+|NODE_OPTIONS|NODE_EXTRA_CA_CERTS|SSL_CERT_FILE|SSL_CERT_DIR|HTTP_PROXY|HTTPS_PROXY|NO_PROXY|http_proxy|https_proxy|no_proxy|.*(API_KEY|AUTH_TOKEN|BASE_URL)|EVAL_[A-Z0-9_]*)$/;

function childEnv(extra: Record<string, string>, home: string): NodeJS.ProcessEnv {
  const out: NodeJS.ProcessEnv = {};
  for (const [key, value] of Object.entries(process.env)) {
    if (value !== undefined && ENV_KEEP.test(key)) out[key] = value;
  }
  out.HOME = home;
  out.USERPROFILE = home;
  out.XDG_CONFIG_HOME = path.join(home, ".config");
  out.XDG_CACHE_HOME = path.join(home, ".cache");
  out.TERM = "dumb";
  out.NO_COLOR = "1";
  return { ...out, ...extra };
}

function walkFiles(root: string, base = root, depth = 0): string[] {
  if (depth > 6) return [];
  let entries: fs.Dirent[];
  try {
    entries = fs.readdirSync(base, { withFileTypes: true });
  } catch {
    return [];
  }
  const out: string[] = [];
  for (const entry of entries) {
    if (entry.name === "node_modules" || entry.name === ".git") continue;
    const full = path.join(base, entry.name);
    if (entry.isDirectory()) out.push(...walkFiles(root, full, depth + 1));
    else if (entry.isFile()) out.push(path.relative(root, full).replace(/\\/g, "/"));
  }
  return out;
}

/** Spawns a `thevel -p` child and reads its stream-json events. */
export const defaultEvalRunner: EvalRunner = (request) => new Promise((resolve) => {
  const cli = fileURLToPath(new URL("../cli.js", import.meta.url));
  const args = [
    cli,
    "-p", request.prompt,
    "--output-format", "stream-json",
    "--cwd", request.cwd,
    "--permission-mode", "default",
  ];
  if (request.pluginDir !== null) args.push("--plugin-dir", request.pluginDir);
  if (request.provider !== undefined) args.push("--provider", request.provider);
  if (request.model !== undefined) args.push("--model", request.model);
  if (request.maxTurns !== undefined) args.push("--max-turns", String(request.maxTurns));
  if (request.appendSystemPrompt !== undefined) args.push("--append-system-prompt", request.appendSystemPrompt);
  for (const tool of request.allowedTools) args.push("--allow", tool);

  const child = spawn(process.execPath, args, {
    cwd: request.cwd,
    env: childEnv(request.env, path.join(request.cwd, "..", "home")),
    windowsHide: true,
  });
  let stdout = "";
  let stderr = "";
  let settled = false;
  let timedOut = false;
  const timer = setTimeout(() => {
    timedOut = true;
    child.kill();
  }, request.timeoutMs);

  child.stdout.on("data", (chunk: Buffer) => { stdout += chunk.toString("utf-8"); });
  child.stderr.on("data", (chunk: Buffer) => { stderr += chunk.toString("utf-8"); });

  const finish = (exitCode: number | null): void => {
    if (settled) return;
    settled = true;
    clearTimeout(timer);
    const events: Array<Record<string, unknown>> = [];
    let finalText = "";
    let reportedError: string | null = null;
    for (const line of stdout.split(/\r?\n/)) {
      if (line.trim() === "") continue;
      try {
        const parsed: unknown = JSON.parse(line);
        if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) continue;
        const event = parsed as Record<string, unknown>;
        events.push(event);
        if (event.type === "result") {
          if (typeof event.finalText === "string") finalText = event.finalText;
          if (event.status !== "success" && typeof event.status === "string") reportedError = "run ended with " + event.status;
        }
      } catch {
        // A non-JSON line is progress output, not part of the result.
      }
    }
    const toolCalls: ToolCall[] = [];
    for (const event of events) {
      if (event.type === "tool_call.ready" && typeof event.toolName === "string") {
        toolCalls.push({ tool: event.toolName, input: event.args });
      }
    }
    const authFailed = /401|403|unauthori[sz]ed|invalid (?:api )?key|no (?:provider|api key)|insufficient credits/i.test(stderr);
    let error: string | null = reportedError;
    if (timedOut) error = "timed out after " + Math.round(request.timeoutMs / 1000) + "s";
    else if (error === null && exitCode !== 0) {
      error = stderr.trim().split(/\r?\n/).slice(-3).join(" ").slice(0, 500) || "run exited with code " + String(exitCode);
    }
    resolve({ finalText, toolCalls, events, error, authFailed, exitCode });
  };

  child.on("error", (err) => {
    stderr += err.message;
    finish(null);
  });
  child.on("close", (code) => finish(code));
});

/* ------------------------------------------------------------------ */
/* Grading                                                             */
/* ------------------------------------------------------------------ */

function globToRegExp(glob: string): RegExp {
  const normalized = glob.replace(/\\/g, "/");
  let out = "";
  for (let i = 0; i < normalized.length; i++) {
    const ch = normalized[i] as string;
    if (ch === "*") {
      if (normalized[i + 1] === "*") {
        out += ".*";
        i++;
        if (normalized[i + 1] === "/") i++;
      } else {
        out += "[^/]*";
      }
    } else if (ch === "?") {
      out += "[^/]";
    } else {
      out += ch.replace(/[.+^${}()|[\]\\]/g, "\\$&");
    }
  }
  return new RegExp("^" + out + "$");
}

function matchesTool(call: ToolCall, match: ToolMatch): boolean {
  if (call.tool !== match.tool) return false;
  if (match.inputMatch === undefined) return true;
  try {
    return new RegExp(match.inputMatch, "s").test(JSON.stringify(call.input ?? null));
  } catch {
    return false;
  }
}

function targetText(target: GraderTarget, run: EvalArmRun, workspace: string): { text: string; note: string } {
  if (typeof target === "object") {
    const file = path.join(workspace, target.path);
    try {
      return { text: fs.readFileSync(file, "utf-8"), note: "file " + target.path };
    } catch {
      return { text: "", note: "file " + target.path + " was not written" };
    }
  }
  switch (target) {
    case "last_message":
      return { text: run.finalText, note: "the final message" };
    case "trace":
      return { text: JSON.stringify(run.toolCalls), note: "tool calls" };
    case "files":
      return { text: run.files.join("\n"), note: "the files Claude created" };
    case "mock_calls":
      return { text: "", note: "mock_calls is not available (no MCP mocks)" };
  }
}

async function judge(criteria: string, artifact: string, request: EvalRunRequest, runner: EvalRunner): Promise<{ passed: boolean; explanation: string }> {
  const prompt = [
    "You are grading one eval run. Answer with PASS or FAIL on the first line, then one sentence of reasoning.",
    "",
    "Criteria:",
    criteria,
    "",
    "What the agent produced:",
    artifact.slice(0, 12_000),
  ].join("\n");
  let passes = 0;
  const votes: string[] = [];
  for (let vote = 0; vote < 3; vote++) {
    const result = await runner({ ...request, prompt, allowedTools: [], timeoutMs: Math.min(request.timeoutMs, 120_000) });
    if (result.error !== null) {
      votes.push("judge error: " + result.error);
      continue;
    }
    const line = result.finalText.trim();
    const verdict = /\bPASS\b/i.test(line) && !/\bFAIL\b/i.test(line) ? "PASS" : /\bFAIL\b/i.test(line) ? "FAIL" : "unclear";
    if (verdict === "PASS") passes++;
    votes.push(verdict);
  }
  return {
    passed: passes >= 2,
    explanation: "judge votes: " + votes.join(", "),
  };
}

async function gradeRun(
  graders: EvalGrader[],
  run: EvalArmRun,
  workspace: string,
  arm: "with" | "without",
  twoArm: boolean,
  judgeRequest: EvalRunRequest,
  runner: EvalRunner,
): Promise<GraderVerdict[]> {
  const verdicts: GraderVerdict[] = [];
  for (const grader of graders) {
    // `arm: with-only` graders measure what the plugin adds, so the baseline
    // arm reports them unscored instead of failing them.
    const scored = !(twoArm && arm === "without" && grader.arm === "with-only");
    let passed = false;
    let explanation = "";
    if (!scored) {
      verdicts.push({ name: grader.name, type: grader.type, weight: grader.weight, scored, passed, explanation: "not scored in the no-plugin arm" });
      continue;
    }
    try {
      switch (grader.type) {
        case "regex": {
          const target = grader.target ?? "last_message";
          const { text, note } = targetText(target, run, workspace);
          const re = new RegExp(grader.pattern ?? "", grader.flags ?? "");
          const count = (text.match(new RegExp(re.source, re.flags.includes("g") ? re.flags : re.flags + "g")) ?? []).length;
          const wants = grader.match ?? "contains";
          if (wants === "contains") passed = re.test(text);
          else if (wants === "not_contains") passed = !re.test(text);
          else if (wants.startsWith("count:")) passed = count === Number(wants.slice(6));
          else explanation = "unknown match: " + wants;
          explanation = explanation !== "" ? explanation : (passed ? "matched " : "did not match ") + String(grader.pattern) + " in " + note;
          break;
        }
        case "tool_used": {
          const count = run.toolCalls.filter((call) => grader.tool !== undefined && call.tool === grader.tool && (
            grader.inputMatch === undefined || (() => { try { return new RegExp(grader.inputMatch, "s").test(JSON.stringify(call.input ?? null)); } catch { return false; } })()
          )).length;
          const min = grader.min ?? 1;
          const max = grader.max ?? Number.POSITIVE_INFINITY;
          passed = count >= min && count <= max;
          explanation = String(grader.tool) + " called " + count + " time(s) (wanted " + min + ".." + (max === Number.POSITIVE_INFINITY ? "∞" : String(max)) + ")";
          break;
        }
        case "tool_order": {
          const before = grader.before;
          const after = grader.after;
          if (before === undefined || after === undefined) { explanation = "missing before/after"; break; }
          const first = run.toolCalls.findIndex((call) => matchesTool(call, before));
          const second = run.toolCalls.findIndex((call) => matchesTool(call, after));
          passed = first >= 0 && second >= 0 && first < second;
          explanation = before.tool + " at " + (first + 1 || "never") + ", " + after.tool + " at " + (second + 1 || "never");
          break;
        }
        case "file_exists": {
          const re = globToRegExp(grader.filePath ?? "");
          const found = run.files.some((file) => re.test(file));
          passed = (grader.exists ?? true) ? found : !found;
          explanation = (found ? "found " : "did not find ") + String(grader.filePath) + " among " + run.files.length + " created file(s)";
          break;
        }
        case "llm": {
          const { text, note } = targetText(grader.focus ?? "last_message", run, workspace);
          const verdict = await judge(grader.criteria ?? "", text, judgeRequest, runner);
          passed = verdict.passed;
          explanation = verdict.explanation + " (" + note + ")";
          break;
        }
        case "baseline":
          explanation = "baseline graders are not supported";
          break;
      }
    } catch (e) {
      passed = false;
      explanation = "grader error: " + (e as Error).message;
    }
    verdicts.push({ name: grader.name, type: grader.type, weight: grader.weight, scored, passed, explanation });
  }
  return verdicts;
}

function scoreVerdicts(verdicts: GraderVerdict[]): number {
  const scored = verdicts.filter((v) => v.scored);
  if (scored.length === 0) return 0;
  const total = scored.reduce((sum, v) => sum + v.weight, 0);
  const passed = scored.reduce((sum, v) => sum + (v.passed ? v.weight : 0), 0);
  return total === 0 ? 0 : passed / total;
}

/* ------------------------------------------------------------------ */
/* Suite runner                                                        */
/* ------------------------------------------------------------------ */

function timestamp(): string {
  return new Date().toISOString().replace(/[:.]/g, "-");
}

function caseMatches(name: string, commandGlob: string | undefined, tags: string[], commandTags: string[]): boolean {
  if (commandGlob !== undefined && !globToRegExp(commandGlob).test(name)) return false;
  if (commandTags.length > 0 && !tags.some((tag) => commandTags.includes(tag))) return false;
  return true;
}

function sanitizeDirName(name: string): string {
  return name.replace(/[^a-zA-Z0-9._-]+/g, "-").replace(/^-+|-+$/g, "") || "case";
}

async function runCase(
  evalCase: EvalCase,
  evalDir: string,
  pluginRoot: string | null,
  options: EvalCommandOptions,
  runner: EvalRunner,
  warnings: string[],
): Promise<EvalCaseResult> {
  const runs = options.runs ?? evalCase.runs;
  const twoArm = (options.ablation ?? (pluginRoot !== null ? "with-without" : "none")) === "with-without" && pluginRoot !== null;
  const baseTemp = fs.mkdtempSync(path.join(os.tmpdir(), "vel-eval-" + sanitizeDirName(evalCase.name) + "-"));
  const model = options.model ?? evalCase.model;

  const execute = async (arm: "with" | "without", index: number): Promise<EvalArmRun> => {
    const workspace = path.join(baseTemp, arm + "-" + index, "workspace");
    const home = path.join(baseTemp, arm + "-" + index, "home");
    fs.mkdirSync(workspace, { recursive: true });
    fs.mkdirSync(home, { recursive: true });

    if (options.scaffold && evalCase.scaffoldScript !== undefined) {
      const script = path.resolve(evalCase.dir, evalCase.scaffoldScript);
      const scaffold = spawn("bash", [script], {
        cwd: workspace,
        env: { PATH: process.env.PATH ?? "", HOME: home, TMPDIR: os.tmpdir(), TERM: "dumb", ...evalCase.env },
        windowsHide: true,
      });
      await new Promise<void>((resolve) => {
        const timer = setTimeout(() => { scaffold.kill(); resolve(); }, 120_000);
        scaffold.on("close", () => { clearTimeout(timer); resolve(); });
        scaffold.on("error", () => { clearTimeout(timer); resolve(); });
      });
    }

    const before = new Set(walkFiles(workspace));
    const request: EvalRunRequest = {
      prompt: evalCase.prompt,
      cwd: workspace,
      env: evalCase.env,
      pluginDir: arm === "with" ? pluginRoot : null,
      ...(options.provider !== undefined ? { provider: options.provider } : {}),
      ...(model !== undefined ? { model } : {}),
      maxTurns: evalCase.maxTurns,
      ...(evalCase.appendSystemPrompt !== undefined ? { appendSystemPrompt: evalCase.appendSystemPrompt } : {}),
      allowedTools: [...new Set([...evalCase.allowedTools, ...options.allowedTools])],
      timeoutMs: evalCase.timeoutSeconds * 1000,
    };
    const result = await runner(request);
    const created = walkFiles(workspace).filter((file) => !before.has(file));
    const run: EvalArmRun = {
      index,
      score: 0,
      error: result.error,
      finalText: result.finalText,
      toolCalls: result.toolCalls,
      files: created,
      graders: [],
    };
    const judgeRequest: EvalRunRequest = {
      prompt: "",
      cwd: workspace,
      env: evalCase.env,
      pluginDir: null,
      ...(options.provider !== undefined ? { provider: options.provider } : {}),
      ...(options.judgeModel !== undefined
        ? { model: options.judgeModel }
        : model !== undefined ? { model } : {}),
      allowedTools: [],
      timeoutMs: 120_000,
    };
    run.graders = await gradeRun(evalCase.graders, run, workspace, arm, twoArm, judgeRequest, runner);
    run.score = result.authFailed ? 0 : scoreVerdicts(run.graders);
    if (!options.keepTemp) fs.rmSync(path.join(baseTemp, arm + "-" + index), { recursive: true, force: true });
    return run;
  };

  const pairs: Array<{ arm: "with" | "without"; index: number }> = [];
  for (let i = 0; i < runs; i++) pairs.push({ arm: "with", index: i });
  if (twoArm) for (let i = 0; i < runs; i++) pairs.push({ arm: "without", index: i });

  const completed = new Map<string, EvalArmRun>();
  let cursor = 0;
  const workers = Array.from({ length: Math.min(options.concurrency, pairs.length) }, async () => {
    for (;;) {
      const at = cursor++;
      const pair = pairs[at];
      if (pair === undefined) return;
      const run = await execute(pair.arm, pair.index);
      completed.set(pair.arm + "-" + pair.index, run);
      if (!options.quiet) {
        const failed = run.graders.filter((g) => g.scored && !g.passed).map((g) => g.name);
        process.stdout.write(
          "  " + evalCase.name + " [" + pair.arm + " " + (pair.index + 1) + "/" + runs + "] " +
          run.score.toFixed(2) + (run.error !== null ? " error: " + run.error : failed.length > 0 ? " failed: " + failed.join(", ") : " all graders passed") + "\n",
        );
      }
    }
  });
  await Promise.all(workers);

  const withRuns: EvalArmRun[] = [];
  const withoutRuns: EvalArmRun[] = [];
  for (let i = 0; i < runs; i++) {
    const withRun = completed.get("with-" + i);
    if (withRun !== undefined) withRuns.push(withRun);
    const withoutRun = completed.get("without-" + i);
    if (withoutRun !== undefined) withoutRuns.push(withoutRun);
  }
  const mean = (runsToMean: EvalArmRun[]): number =>
    runsToMean.length === 0 ? 0 : runsToMean.reduce((sum, run) => sum + run.score, 0) / runsToMean.length;
  const score = mean(withRuns);
  const result: EvalCaseResult = {
    name: evalCase.name,
    dir: evalCase.dir,
    tags: evalCase.tags,
    prompt: evalCase.prompt,
    graders: evalCase.graders,
    aggregates: {
      score,
      ...(twoArm ? { delta: score - mean(withoutRuns) } : {}),
    },
    arms: {
      with: withRuns,
      ...(twoArm ? { without: withoutRuns } : {}),
    },
  };
  if (!options.keepTemp) {
    fs.rmSync(baseTemp, { recursive: true, force: true });
  } else {
    warnings.push(evalCase.name + ": kept " + baseTemp);
  }
  void evalDir;
  return result;
}

/** Loads and runs a suite. `runner` is injectable so tests need no model call. */
export async function runEvalSuite(
  options: EvalCommandOptions,
  deps: { runner?: EvalRunner; home?: string; cwd?: string } = {},
): Promise<EvalSuiteResult> {
  const started = Date.now();
  const warnings: string[] = [];
  const runner = deps.runner ?? defaultEvalRunner;
  const cwd = path.resolve(deps.cwd ?? process.cwd());
  const home = deps.home ?? os.homedir();
  const target = path.resolve(cwd, options.target);

  let pluginRoot: string | null = null;
  let evalDir: string;
  let explicitCase: string | null = null;

  if (fs.existsSync(target) && fs.statSync(target).isFile()) {
    explicitCase = path.dirname(target);
    pluginRoot = findPluginRoot(path.dirname(target));
  } else if (fs.existsSync(target) && fs.statSync(target).isDirectory()) {
    if (isCaseDir(target)) explicitCase = target;
    pluginRoot = findPluginRoot(target);
  } else {
    // Installed plugin by name (optionally name@marketplace).
    const name = options.target.split("@")[0] ?? options.target;
    const installed = (await import("./plugins.js")).listPlugins(home).find((p) => p.name === name);
    if (installed !== undefined) pluginRoot = installed.root;
  }

  if (pluginRoot === null && explicitCase === null) {
    throw new Error("Nothing to evaluate at " + options.target + " (no plugin manifest and no case files)");
  }

  if (pluginRoot !== null) {
    evalDir = resolveEvalDir(pluginRoot, options.evalDir, warnings);
  } else {
    evalDir = path.resolve(cwd, safeEvalDirName(options.evalDir ?? "evals") ?? "evals");
  }

  const caseDirs = explicitCase !== null ? [explicitCase] : findCaseDirs(evalDir);
  const loadErrors: EvalCaseError[] = [];
  const cases: EvalCase[] = [];
  for (const dir of caseDirs) {
    try {
      const parsed = parseCase(dir, warnings);
      if (!caseMatches(parsed.name, options.caseGlob, parsed.tags, options.tags)) continue;
      cases.push(parsed);
    } catch (e) {
      loadErrors.push({ case: path.basename(dir), dir, error: (e as Error).message });
    }
  }
  if (caseDirs.length === 0) {
    loadErrors.push({ case: path.basename(evalDir), dir: evalDir, error: "no eval cases found under " + evalDir });
  }

  const results: EvalCaseResult[] = [];
  for (const evalCase of cases) {
    results.push(await runCase(evalCase, evalDir, pluginRoot, options, runner, warnings));
  }

  const threshold = options.threshold;
  const twoArm = (options.ablation ?? (pluginRoot !== null ? "with-without" : "none")) === "with-without";
  const overallScore = results.length === 0 ? 0 : results.reduce((sum, c) => sum + c.aggregates.score, 0) / results.length;
  const deltas = results.map((c) => c.aggregates.delta).filter((d): d is number => d !== undefined);
  const suite: EvalSuiteResult = {
    schemaVersion: 1,
    harnessVersion: version,
    partial: false,
    partialReason: null,
    threshold,
    model: options.model ?? null,
    ablation: twoArm ? "with-without" : "none",
    evalDir,
    durationSeconds: Math.round((Date.now() - started) / 100) / 10,
    costUsd: 0,
    aggregates: {
      overallScore,
      casesPassed: results.filter((c) => c.aggregates.score >= threshold).length,
      casesTotal: results.length,
      ...(deltas.length > 0 ? { meanDelta: deltas.reduce((a, b) => a + b, 0) / deltas.length } : {}),
    },
    cases: results,
    loadErrors,
  };

  for (const warning of warnings) process.stderr.write("[eval] " + warning + "\n");

  // Results directory + JSON + HTML report (unless --json printed to stdout).
  const outDir = options.outputDir !== undefined
    ? path.resolve(cwd, options.outputDir)
    : path.join(evalDir, "results", timestamp());
  try {
    fs.mkdirSync(outDir, { recursive: true });
    fs.writeFileSync(path.join(outDir, "aggregate-result.json"), JSON.stringify(suite, null, 2) + "\n", "utf-8");
    fs.writeFileSync(path.join(outDir, "report.html"), renderHtmlReport(suite), "utf-8");
    if (options.json !== true && typeof options.json !== "string") {
      process.stdout.write("Report: " + path.join(outDir, "report.html") + "\n");
    }
  } catch (e) {
    process.stderr.write("[eval] could not write results: " + (e as Error).message + "\n");
  }

  return suite;
}

/* ------------------------------------------------------------------ */
/* Output                                                              */
/* ------------------------------------------------------------------ */

function summaryTable(suite: EvalSuiteResult): string {
  const twoArm = suite.ablation === "with-without";
  const header = twoArm
    ? "CASE".padEnd(28) + "WITH".padEnd(7) + "W/OUT".padEnd(8) + "DELTA".padEnd(8) + "RUNS"
    : "CASE".padEnd(28) + "SCORE".padEnd(8) + "RUNS";
  const lines = [header];
  for (const c of suite.cases) {
    const runs = c.arms.with.length + (c.arms.without?.length ?? 0);
    lines.push(
      c.name.slice(0, 27).padEnd(28) +
      c.aggregates.score.toFixed(2).padEnd(twoArm ? 7 : 8) +
      (twoArm
        ? ((c.arms.without !== undefined && c.arms.without.length > 0
          ? (c.arms.without.reduce((s, r) => s + r.score, 0) / c.arms.without.length).toFixed(2)
          : "-").padEnd(8) +
          ((c.aggregates.delta ?? 0) >= 0 ? "+" : "") + (c.aggregates.delta ?? 0).toFixed(2).padEnd(6))
        : "") +
      String(runs).padEnd(6) +
      (c.arms.with.find((r) => r.error !== null)?.error ?? ""),
    );
  }
  lines.push("");
  lines.push(
    suite.aggregates.casesTotal + " case(s) · score " + suite.aggregates.overallScore.toFixed(2) +
    (suite.aggregates.meanDelta !== undefined ? " · mean delta " + (suite.aggregates.meanDelta >= 0 ? "+" : "") + suite.aggregates.meanDelta.toFixed(2) : "") +
    " · " + suite.durationSeconds + "s",
  );
  return lines.join("\n");
}

function renderHtmlReport(suite: EvalSuiteResult): string {
  const escape = (text: string): string =>
    text.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
  const rows = suite.cases.map((c) => {
    const runs = c.arms.with.map((run) => {
      const graders = run.graders.map((g) =>
        "<li class=\"" + (g.passed ? "pass" : "fail") + "\">" + escape(g.name) + " (" + escape(g.type) + (g.scored ? "" : ", indicator") + "): " + escape(g.explanation) + "</li>",
      ).join("");
      return "<li>run " + (run.index + 1) + " — " + run.score.toFixed(2) + (run.error !== null ? " — " + escape(run.error) : "") + "<ul>" + graders + "</ul></li>";
    }).join("");
    return "<section><h2>" + escape(c.name) + " — " + c.aggregates.score.toFixed(2) + (c.aggregates.delta !== undefined ? " (Δ " + (c.aggregates.delta >= 0 ? "+" : "") + c.aggregates.delta.toFixed(2) + ")" : "") + "</h2>" +
      "<p class=\"prompt\">" + escape(c.prompt).slice(0, 4000) + "</p><ul>" + runs + "</ul></section>";
  }).join("");
  const errors = suite.loadErrors.map((e) => "<li>" + escape(e.case) + ": " + escape(e.error) + "</li>").join("");
  return "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>THE-VEL plugin eval</title><style>" +
    "body{font:15px/1.5 system-ui,sans-serif;margin:2rem;max-width:70rem;color:#1f2328}" +
    "h1{font-size:1.4rem}h2{font-size:1.05rem;margin-top:2rem}" +
    ".prompt{white-space:pre-wrap;background:#f6f8fa;padding:1rem;border-radius:8px}" +
    ".pass{color:#1a7f37}.fail{color:#cf222e}li{margin:.25rem 0}" +
    "</style></head><body><h1>THE-VEL plugin eval — " + escape(suite.evalDir) + "</h1>" +
    "<p>Score " + suite.aggregates.overallScore.toFixed(2) + " · " + suite.aggregates.casesPassed + "/" + suite.aggregates.casesTotal +
    " case(s) at or above " + suite.threshold + (suite.aggregates.meanDelta !== undefined ? " · mean Δ " + (suite.aggregates.meanDelta >= 0 ? "+" : "") + suite.aggregates.meanDelta.toFixed(2) : "") +
    " · " + suite.durationSeconds + "s</p>" + errors + rows +
    "<p>Cost is not estimated. Generated by THE-VEL " + escape(suite.harnessVersion) + ".</p></body></html>";
}

/* ------------------------------------------------------------------ */
/* CLI                                                                 */
/* ------------------------------------------------------------------ */

function needValue(argv: string[], index: number, flag: string): string {
  const value = argv[index + 1];
  if (value === undefined || value.startsWith("--")) throw new Error(flag + " needs a value");
  return value;
}

export function parseEvalArgs(argv: string[]): EvalCommandOptions {
  const options: EvalCommandOptions = {
    target: ".",
    tags: [],
    threshold: 1,
    concurrency: 1,
    allowedTools: [],
    scaffold: false,
    keepTemp: false,
    quiet: false,
  };
  let i = 0;
  let sawTarget = false;
  while (i < argv.length) {
    const arg = argv[i] as string;
    switch (arg) {
      case "--case": options.caseGlob = needValue(argv, i, arg); i += 2; break;
      case "--tag": {
        const value = needValue(argv, i, arg);
        options.tags.push(...value.split(",").map((t) => t.trim()).filter((t) => t !== ""));
        i += 2;
        break;
      }
      case "--runs": options.runs = Number(needValue(argv, i, arg)); i += 2; break;
      case "--model": options.model = needValue(argv, i, arg); i += 2; break;
      case "--provider": options.provider = needValue(argv, i, arg); i += 2; break;
      case "--judge-model": options.judgeModel = needValue(argv, i, arg); i += 2; break;
      case "--threshold": options.threshold = Number(needValue(argv, i, arg)); i += 2; break;
      case "--ablation": {
        const value = needValue(argv, i, arg);
        if (value !== "none" && value !== "with-without") throw new Error("--ablation must be none or with-without");
        options.ablation = value;
        i += 2;
        break;
      }
      case "--eval-dir": options.evalDir = needValue(argv, i, arg); i += 2; break;
      case "--output-dir": options.outputDir = needValue(argv, i, arg); i += 2; break;
      case "--json": {
        const next = argv[i + 1];
        if (next !== undefined && !next.startsWith("--")) { options.json = next; i += 2; } else { options.json = true; i += 1; }
        break;
      }
      case "-j":
      case "--concurrency": options.concurrency = Number(needValue(argv, i, arg)); i += 2; break;
      case "--allow-tools": {
        // Accepts one or more values until the next flag.
        i += 1;
        while (i < argv.length && !(argv[i] as string).startsWith("--")) {
          options.allowedTools.push(argv[i] as string);
          i += 1;
        }
        break;
      }
      case "--scaffold": options.scaffold = true; i += 1; break;
      case "--no-scaffold": options.scaffold = false; i += 1; break;
      case "--keep-temp": options.keepTemp = true; i += 1; break;
      case "--trust-plugin": i += 1; break;
      case "--no-publish": i += 1; break;
      case "--quiet": options.quiet = true; i += 1; break;
      default:
        if (arg.startsWith("-")) throw new Error("Unknown eval option: " + arg);
        if (sawTarget) throw new Error("Unexpected extra argument: " + arg);
        options.target = arg;
        sawTarget = true;
        i += 1;
        break;
    }
  }
  if (!Number.isFinite(options.threshold) || options.threshold < 0 || options.threshold > 1) throw new Error("--threshold must be between 0 and 1");
  if (options.runs !== undefined && (!Number.isInteger(options.runs) || options.runs < 1 || options.runs > 50)) throw new Error("--runs must be an integer between 1 and 50");
  if (!Number.isInteger(options.concurrency) || options.concurrency < 1 || options.concurrency > 8) throw new Error("-j/--concurrency must be between 1 and 8");
  return options;
}

/** Entry point used by `runPluginCommand("eval ...")`. */
export async function runEvalCommand(argv: string[], deps: { runner?: EvalRunner; home?: string; cwd?: string } = {}): Promise<string> {
  const options = parseEvalArgs(argv);
  if (options.json === true) options.quiet = true;
  const suite = await runEvalSuite(options, deps);
  if (options.json === true) {
    return JSON.stringify(suite, null, 2);
  }
  if (typeof options.json === "string") {
    const file = path.resolve(deps.cwd ?? process.cwd(), options.json);
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, JSON.stringify(suite, null, 2) + "\n", "utf-8");
  }
  const below = suite.cases.filter((c) => c.aggregates.score < suite.threshold);
  process.exitCode = suite.loadErrors.length > 0 || suite.cases.length === 0 || below.length > 0 ? 1 : 0;
  return summaryTable(suite) +
    (suite.loadErrors.length > 0 ? "\n\nCould not load:\n" + suite.loadErrors.map((e) => "  " + e.case + ": " + e.error).join("\n") : "");
}
