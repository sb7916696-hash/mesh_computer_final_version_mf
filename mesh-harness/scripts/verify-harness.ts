/**
 * THE-VEL — Section 13 parity suite (`npm run verify:harness`).
 *
 * Drives the real engine (AgentLoop + MockProvider) with 12 checks mapped 1:1
 * to the Section 13 parity matrix in the master prompt. Prints a pass/fail
 * table, writes docs/parity-report.md, and exits 1 if any check fails.
 *
 * Run: `npx vite-node scripts/verify-harness.ts` from the harness-studio root
 * (after `npm run build` so workspace package dists exist).
 */
import fs from "node:fs";
import { promises as fsp, existsSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { type ModelInfo, type ProviderAuthContext, type ProviderAdapter, type ProviderEvent, type HarnessModelRequest } from "@harness-studio/providers";
import { MockProvider, type MockStep, type MockAdapterOptions } from "@harness-studio/test-support";
import { AgentLoop } from "../packages/harness/src/loop/agent-loop.js";
import { createBuiltinTools, createToolContext } from "../packages/harness/src/tools/index.js";
import { DEFAULT_SYSTEM_PROMPT } from "../packages/harness/src/prompts/system-prompt.js";
import { PermissionEngine } from "../packages/harness/src/permissions/engine.js";
import { McpManager } from "../packages/harness/src/mcp/manager.js";
import { skillRoots, scanSkillCatalog } from "../packages/harness/src/skills/skills.js";
import { commandRoots, loadCustomCommands, expandCustomCommand } from "../packages/harness/src/commands/custom.js";
import { loadAgents } from "../packages/harness/src/subagents/registry.js";
import { SessionStore } from "../packages/harness/src/sessions/sqlite-store.js";
import { TurnCheckpointer } from "../packages/harness/src/sessions/checkpoints.js";
import { HookRunner } from "../packages/harness/src/hooks/runner.js";
import type { HarnessRuntimeEvent } from "../packages/harness/src/loop/runtime-events.js";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const HARNESS_ROOT = path.resolve(HERE, "..");
const MCP_FIXTURE = path.resolve(HARNESS_ROOT, "packages", "harness", "tests", "fixtures", "mcp-demo-server.mjs");

/* ----------------------------- tiny runner -------------------------------- */

interface CheckResult {
  id: string;
  title: string;
  ok: boolean;
  detail: string;
}

const results: CheckResult[] = [];
const temps: string[] = [];

function assert(cond: unknown, msg: string): asserts cond {
  if (!cond) throw new Error("assert: " + msg);
}
function fail(msg: string): never {
  throw new Error(msg);
}
function assertEq<T>(actual: T, expected: T, msg: string): void {
  const a = JSON.stringify(actual);
  const b = JSON.stringify(expected);
  if (a !== b) fail(msg + " — expected " + b + ", got " + a);
}

async function mktemp(prefix: string): Promise<string> {
  const d = await fsp.mkdtemp(path.join(os.tmpdir(), prefix));
  temps.push(d);
  return d;
}

function waitUntil(cond: () => boolean, ms = 20_000): Promise<void> {
  return new Promise((resolve, reject) => {
    const started = Date.now();
    const t = setInterval(() => {
      if (cond()) {
        clearInterval(t);
        resolve();
      } else if (Date.now() - started > ms) {
        clearInterval(t);
        reject(new Error("waitUntil timeout"));
      }
    }, 25);
  });
}

async function runCheck(id: string, title: string, fn: () => Promise<string>): Promise<void> {
  const started = Date.now();
  try {
    const detail = await fn();
    results.push({ id, title, ok: true, detail: detail + " (" + (Date.now() - started) + "ms)" });
    console.log("  PASS #" + id + " " + title);
  } catch (e) {
    const err = e instanceof Error ? e : new Error(String(e));
    results.push({ id, title, ok: false, detail: err.stack ?? String(err) });
    console.log("  FAIL #" + id + " " + title + " :: " + err.message);
  }
}

/* ------------------------------ model + utils ----------------------------- */

const MODEL: ModelInfo = {
  provider: "mock",
  id: "mock-scripted",
  contextWindow: 100_000,
  maxOutputTokens: 4_096,
  supportsVision: true,
  supportsTools: true,
  supportsThinking: true,
  source: "catalog",
};

const STOP: MockStep[] = [{ type: "text", chunks: ["done"] }, { type: "finish", reason: "stop" }];

type ToolResultBlock = {
  toolUseId: string;
  text: string;
  isError: boolean;
  meta?: Record<string, unknown>;
};

/** Flattens every tool_result block in history in encounter order. */
function toolResults(res: { history: Array<{ blocks: Array<Record<string, unknown>> }> }): ToolResultBlock[] {
  const out: ToolResultBlock[] = [];
  for (const m of res.history) {
    for (const b of m.blocks) {
      if (b.kind === "tool_result") {
        const parts = (b.content as Array<{ kind: string; text?: string }> | undefined) ?? [];
        out.push({
          toolUseId: String(b.toolUseId ?? ""),
          text: parts.filter((c) => c.kind === "text").map((c) => c.text ?? "").join("\n"),
          isError: b.isError === true,
          meta: b.meta as Record<string, unknown> | undefined,
        });
      }
    }
  }
  return out;
}

/** Every tool_use id in history (assistant blocks). */
function toolUseIds(res: { history: Array<{ blocks: Array<Record<string, unknown>> }> }): string[] {
  const ids: string[] = [];
  for (const m of res.history) {
    for (const b of m.blocks) {
      if (b.kind === "tool_use") ids.push(String(b.toolUseId ?? ""));
    }
  }
  return ids;
}

/** Parity invariant: every tool_use has a matching tool_result. */
function assertHistoryInvariant(
  history: Array<{ role: string; blocks: Array<Record<string, unknown>> }>,
  label: string,
): void {
  const used = new Set<string>();
  const answered = new Set<string>();
  for (const m of history) for (const b of m.blocks) {
    if (b.kind === "tool_use") used.add(String(b.toolUseId));
    if (b.kind === "tool_result") answered.add(String(b.toolUseId));
  }
  for (const id of used) {
    if (!answered.has(id)) fail(label + ": tool_use " + id + " has no tool_result");
  }
}

interface LoopOptions extends Record<string, unknown> {
  scripts: MockStep[][];
  permissions?: PermissionEngine;
  hooksRunner?: HookRunner;
  store?: SessionStore;
  sessionId?: string;
  checkpointer?: TurnCheckpointer;
  model?: ModelInfo;
  history?: unknown[];
  summarizer?: (prompt: string, region: unknown[]) => Promise<string>;
  tools?: ReturnType<typeof createBuiltinTools>;
  mode?: string;
  depth?: number;
  subagents?: { defs: unknown[]; bodies: Map<string, unknown> };
}

interface Setup {
  loop: AgentLoop;
  events: HarnessRuntimeEvent[];
}

function setupLoop(workspaceRoot: string, opts: LoopOptions): Setup {
  const provider = new MockProvider({ scripts: opts.scripts } as unknown as MockAdapterOptions);
  const events: HarnessRuntimeEvent[] = [];
  const loop = new AgentLoop({
    provider,
    auth: { getSecret: async () => null } as ProviderAuthContext,
    model: opts.model ?? MODEL,
    tools: opts.tools ?? createBuiltinTools(),
    systemPrompt: DEFAULT_SYSTEM_PROMPT,
    workspaceRoot,
    onEvent: (e) => events.push(e),
    permissions: opts.permissions,
    hooksRunner: opts.hooksRunner,
    store: opts.store,
    sessionId: opts.sessionId,
    checkpointer: opts.checkpointer,
    history: opts.history as LoopOptions["history"],
    summarizer: opts.summarizer,
    mode: opts.mode,
    depth: opts.depth,
    subagents: opts.subagents as LoopOptions["subagents"],
  });
  return { loop, events };
}

/* -------------------- #1 multi-turn tool chain (fix loop) ------------------ */

async function check1(): Promise<string> {
  const root = await mktemp("hns-verify1-");
  await fsp.mkdir(path.join(root, "src", "api"), { recursive: true });
  await fsp.writeFile(
    path.join(root, "package.json"),
    JSON.stringify({ name: "verify1", scripts: { test: "node check.js" } }),
    "utf-8",
  );
  // check.js passes only AFTER the scripted Edit lands (FIXED-FLAG present)
  await fsp.writeFile(
    path.join(root, "check.js"),
    "const s = require('node:fs').readFileSync('src/utils.ts', 'utf-8');" +
      "if (!s.includes('FIXED-FLAG')) { console.error('1 check: FAIL'); process.exit(1); }" +
      "console.log('2 checks passed');\n",
    "utf-8",
  );
  await fsp.writeFile(
    path.join(root, "src", "utils.ts"),
    "export function slugify(input: string): string {\n  return input.trim().toLowerCase();\n}\nexport const FLAG = 'BROKEN-FLAG';\n",
    "utf-8",
  );
  await fsp.writeFile(path.join(root, "src", "api", "client.ts"), "export const build = () => slugify(' X ');\n", "utf-8");
  await fsp.writeFile(path.join(root, "index.ts"), "import { slugify } from './src/utils';\nexport default slugify;\n", "utf-8");

  const scripts: MockStep[][] = [
    [{ type: "tool", name: "Glob", input: { pattern: "src/**" } }, { type: "finish", reason: "tool_use" }],
    [{ type: "tool", name: "Grep", input: { pattern: "BROKEN-FLAG" } }, { type: "finish", reason: "tool_use" }],
    [{ type: "tool", name: "Read", input: { file_path: "src/utils.ts" } }, { type: "finish", reason: "tool_use" }],
    [
      { type: "tool", name: "Edit", input: { file_path: "src/utils.ts", old_string: "BROKEN-FLAG", new_string: "FIXED-FLAG" } },
      { type: "finish", reason: "tool_use" },
    ],
    [{ type: "tool", name: "Bash", input: { command: "node check.js" } }, { type: "finish", reason: "tool_use" }],
    STOP,
  ];
  const { loop, events } = setupLoop(root, { scripts });
  const res = await loop.run("Fix the BUG-3241 marker in utils.ts and run the suite.");
  assertEq(res.stopReason, "stop", "run should stop cleanly");
  const trs = toolResults(res);
  assertEq(trs.length, 5, "expected 5 tool_result blocks");
  assert(trs[0]!.text.includes("utils.ts"), "Glob result should list utils.ts: " + trs[0]!.text);
  assert(trs[1]!.text.includes("utils.ts"), "Grep result should match utils.ts: " + trs[1]!.text);
  assert(trs[2]!.text.includes("BROKEN-FLAG"), "Read result should surface the marker");
  assert(!trs[3]!.isError, "Edit should succeed: " + trs[3]!.text);
  assert(!trs[4]!.isError, "Bash (test run) should pass: " + trs[4]!.text);
  assert(trs[4]!.text.includes("2 checks passed"), "test output should be fed back: " + trs[4]!.text);
  const disk = await fsp.readFile(path.join(root, "src", "utils.ts"), "utf-8");
  assert(disk.includes("FIXED-FLAG"), "Edit must be persisted to disk");
  const recorded = events.filter((e) => e.type === "tool_result.recorded").length;
  assertEq(recorded, 5, "tool_result.recorded events");
  return "Glob->Grep->Read->Edit->Bash chain, 5/5 tool_results, tests green";
}

/* ------------------------ #2 read-before-write guards ---------------------- */

async function check2(): Promise<string> {
  const root = await mktemp("hns-verify2-");
  const tools = createBuiltinTools();
  const byName = (n: string) => {
    const t = tools.find((x) => x.name === n);
    if (!t) fail("missing built-in tool " + n);
    return t!;
  };
  const ctx = createToolContext({ workspaceRoot: root, signal: new AbortController().signal });

  // 0) fresh.txt is created OUTSIDE the harness (plain fs) — the tool ctx has
  //    no read state for it.
  const fpath = path.join(root, "fresh.txt");
  await fsp.writeFile(fpath, "seed", "utf-8");

  // 1) Overwriting an existing file that was never Read is refused.
  const w2 = await byName("Write").execute({ file_path: "fresh.txt", content: "v2" }, ctx);
  assert(w2.isError, "unread overwrite must be an error");
  assert(w2.text.includes("REFUSING to overwrite unread file"), "guard message: " + w2.text + " | expected REFUSING to overwrite unread file");
  assert((await fsp.readFile(fpath, "utf-8")) === "seed", "refused Write must not touch the file");

  // 2) Edit on an unread file is refused.
  const e1 = await byName("Edit").execute({ file_path: "fresh.txt", old_string: "seed", new_string: "v2" }, ctx);
  assert(e1.isError, "unread Edit must be an error");
  assert(e1.text.includes("has not been Read"), "edit guard message: " + e1.text);

  // 3) Writing a brand-new file is allowed without a prior Read.
  const w1 = await byName("Write").execute({ file_path: "new.txt", content: "v1" }, ctx);
  assert(!w1.isError, "new-file Write must not require Read: " + w1.text);

  // 4) After a Read, both Write and Edit go through.
  const r1 = await byName("Read").execute({ file_path: "fresh.txt" }, ctx);
  assert(!r1.isError && r1.text.includes("seed"), "Read should return the content");
  const e2 = await byName("Edit").execute({ file_path: "fresh.txt", old_string: "seed", new_string: "v1.5" }, ctx);
  assert(!e2.isError, "Edit after Read should succeed: " + e2.text);
  const w3 = await byName("Write").execute({ file_path: "fresh.txt", content: "v3" }, ctx);
  assert(!w3.isError, "Write after Read should succeed: " + w3.text);

  // 5) External modification after Read (mtime drift) is refused until re-Read.
  const far = new Date(Date.now() + 3_600_000);
  fs.utimesSync(fpath, far, far); // force |mtimeMs - readState| >> tolerance
  // Write first: it owns the mtime-drift message and drops its read state.
  const w4 = await byName("Write").execute({ file_path: "fresh.txt", content: "v5" }, ctx);
  assert(w4.isError, "stale Write must be an error");
  assert(w4.text.includes("externally modified since Read"), "stale-write guard message: " + w4.text);
  // trust dropped by the drift guard: Edit now reports never-read
  const e3 = await byName("Edit").execute({ file_path: "fresh.txt", old_string: "v3", new_string: "v4" }, ctx);
  assert(e3.isError, "stale Edit must be an error");
  assert(e3.text.includes("has not been Read"), "post-drift Edit guard message: " + e3.text);
  await byName("Read").execute({ file_path: "fresh.txt" }, ctx); // re-read clears the drift
  const e4 = await byName("Edit").execute({ file_path: "fresh.txt", old_string: "v3", new_string: "v6" }, ctx);
  assert(!e4.isError, "Edit after re-Read should succeed: " + e4.text);
  assert((await fsp.readFile(fpath, "utf-8")).includes("v6"), "final content persisted");
  return "unread Write/Edit refused, stale mtime refused, re-Read restores trust";
}

/* ----------------- #3 parallel reads vs sequential mutations --------------- */

async function check3(): Promise<string> {
  const root = await mktemp("hns-verify3-");
  // Parallel batch: three reads issued in a single turn all START before any
  // COMPLETES — the runtime-event signature of concurrent execution.
  for (const [name, body] of [["a.txt", "AA-ALPHA"], ["b.txt", "BB-BRAVO"], ["c.txt", "CC-CHARLIE"]] as const) {
    await fsp.writeFile(path.join(root, name), body, "utf-8");
  }
  const readScripts: MockStep[][] = [
    [
      { type: "tool", name: "Read", input: { file_path: "a.txt" } },
      { type: "tool", name: "Read", input: { file_path: "b.txt" } },
      { type: "tool", name: "Read", input: { file_path: "c.txt" } },
      { type: "finish", reason: "tool_use" },
    ],
    STOP,
  ];
  const { loop: loopP, events: eventsP } = setupLoop(root, { scripts: readScripts });
  const resP = await loopP.run("read three files");
  assertEq(resP.stopReason, "stop", "parallel batch should stop cleanly");
  // engine emits tool_call.started during stream assembly AND batch execution;
  // count unique toolUseIds.
  const starts = eventsP.filter((e) => e.type === "tool_call.started") as unknown as Array<{ toolUseId: string }>;
  const uniqueStartId = new Set(starts.map((s) => s.toolUseId));
  assertEq(uniqueStartId.size, 3, "three unique tools started");
  // concurrency signature: the last EXECUTION start precedes the first result
  // record (with naive sequential batching the third read would start after
  // the first completes — here every read starts before any finishes).
  const third = starts.filter((s) => s.toolUseId === [...uniqueStartId][2]);
  const lastThirdStartIdx = eventsP.map((e, i) => (e.type === "tool_call.started" && (e as { toolUseId: string }).toolUseId === third[third.length - 1]!.toolUseId ? i : -1)).reduce((a, b) => Math.max(a, b), -1);
  const completionsIdx = eventsP.findIndex((e) => e.type === "tool_result.recorded");
  assert(lastThirdStartIdx < completionsIdx, "every read starts before the first completes (concurrency signature)");
  const trs = toolResults(resP);
  assert(trs.some((t) => t.text.includes("AA-ALPHA")) && trs.some((t) => t.text.includes("BB-BRAVO")) && trs.some((t) => t.text.includes("CC-CHARLIE")), "each read result carries its own file body");

  // Sequential mutating calls to the same file land in input order.
  const mutScripts: MockStep[][] = [
    [
      { type: "tool", name: "Write", input: { file_path: "log.txt", content: "one" } },
      { type: "tool", name: "Write", input: { file_path: "log.txt", content: "two" } },
      { type: "finish", reason: "tool_use" },
    ],
    STOP,
  ];
  const { loop: loopM } = setupLoop(root, { scripts: mutScripts });
  const resM = await loopM.run("two writes");
  assertEq(resM.stopReason, "stop", "sequential writes should stop cleanly");
  assert((await fsp.readFile(path.join(root, "log.txt"), "utf-8")) === "two", "second Write lands last (input order)");
  const mTrs = toolResults(resM);
  assertEq(mTrs.length, 2, "both writes produce tool_results");
  assert(!mTrs[0]!.isError && !mTrs[1]!.isError, "both writes succeeded without interference");
  assertHistoryInvariant(resM.history, "#3 mutating batch");
  return "3 Reads concurrent-start; 2 Writes serialize in input order";
}

/* ------------------------ #4 permission ask + rules ------------------------ */

async function check4(): Promise<string> {
  const root = await mktemp("hns-verify4-");
  const settings = path.join(root, ".harness", "settings.local.json");

  // (a) Ask suspends the tool; resolve with allow_session resumes and the
  //     file appears; the second identical ask auto-approves.
  const engine = new PermissionEngine({ workspaceRoot: root, mode: "default", sessionId: "s-v4", headlessAutoDeny: false });
  const scripts: MockStep[][] = [
    [{ type: "tool", name: "Write", input: { file_path: "w.txt", content: "one" } }, { type: "finish", reason: "tool_use" }],
    [{ type: "tool", name: "Write", input: { file_path: "w.txt", content: "two" } }, { type: "finish", reason: "tool_use" }],
    STOP,
  ];
  const { loop, events } = setupLoop(root, { scripts, permissions: engine });
  const pending = loop.run("ask-then-approve");
  await waitUntil(() => engine.pendingRequests().length > 0);
  assertEq(engine.pendingRequests().length, 1, "exactly one pending request");
  const req = engine.pendingRequests()[0]!;
  assertEq(req.toolName, "Write", "suspended tool is Write");
  assert(!existsSync(path.join(root, "w.txt")), "file untouched while suspended");
  assert(events.some((e) => e.type === "permission.requested"), "permission.requested emitted");
  assert(engine.resolve({ requestId: req.requestId, decision: "allow_session" }), "resolve accepted");
  const res = await pending;
  assertEq(res.stopReason, "stop", "run completes after approval");
  assert((await fsp.readFile(path.join(root, "w.txt"), "utf-8")) === "two", "resumed writes applied in order");
  assertEq(events.filter((e) => e.type === "permission.requested").length, 1, "only the FIRST write asked (allow_session auto-approves)");

  // (b) allow_project persists the rule to settings.local.json…
  const engine2 = new PermissionEngine({ workspaceRoot: root, mode: "default", sessionId: "s-v4b", settingsLocalPath: settings });
  const call = { toolCallId: "c1", toolName: "Write", isReadOnly: false, input: { file_path: "p.txt", content: "y" } };
  const check = engine2.check(call);
  await waitUntil(() => engine2.pendingRequests().length > 0);
  const req2 = engine2.pendingRequests()[0]!;
  assert(engine2.resolve({ requestId: req2.requestId, decision: "allow_project" }), "allow_project accepted");
  const r = await check;
  assert(r.allowed, "allow_project decision takes effect immediately");
  assert(existsSync(settings), "settings.local.json written");
  assert(fs.readFileSync(settings, "utf-8").includes("permissions"), "file holds a permissions block");
  // …and a fresh engine loads the persisted rule (no ask).
  const engine3 = new PermissionEngine({ workspaceRoot: root, mode: "default", sessionId: "s-v4c", settingsLocalPath: settings });
  assertEq(engine3.evaluate({ ...call, toolCallId: "c2" }).type, "allow", "fresh engine evaluates the persisted rule as allow");

  // (c) deny marks the tool_result as error with the feedback text.
  const engine4 = new PermissionEngine({ workspaceRoot: root, mode: "default", sessionId: "s-v4d" });
  const scriptsD: MockStep[][] = [
    [{ type: "tool", name: "Write", input: { file_path: "d.txt", content: "nope" } }, { type: "finish", reason: "tool_use" }],
    STOP,
  ];
  const { loop: loopD } = setupLoop(root, { scripts: scriptsD, permissions: engine4 });
  const pD = loopD.run("deny-me");
  await waitUntil(() => engine4.pendingRequests().length > 0);
  engine4.resolve({ requestId: engine4.pendingRequests()[0]!.requestId, decision: "deny", feedback: "no file changes without approval" });
  const resD = await pD;
  const denied = toolResults(resD)[0]!;
  assert(denied.isError, "denied call is isError");
  assert(denied.text.includes("no file changes without approval"), "deny feedback carries to the model: " + denied.text);
  assert(!existsSync(path.join(root, "d.txt")), "denied file never created");
  return "suspend/resume + allow_session + allow_project persistence + deny feedback";
}

/* ----------------------------- #5 path jail ------------------------------- */

async function check5(): Promise<string> {
  const root = await mktemp("hns-verify5-");
  const outsideDir = await mktemp("hns-verify5-out-");
  await fsp.writeFile(path.join(root, "inside.txt"), "ALLOWED", "utf-8");
  await fsp.writeFile(path.join(outsideDir, "secret.txt"), "SECRET", "utf-8");
  await fsp.writeFile(path.join(outsideDir, "target.txt"), "TARGET", "utf-8");

  const tools = createBuiltinTools();
  const byName = (n: string) => {
    const t = tools.find((x) => x.name === n);
    if (!t) fail("missing built-in tool " + n);
    return t!;
  };
  const ctx = createToolContext({ workspaceRoot: root, signal: new AbortController().signal });

  // (a) Plain inside-jail read is allowed.
  const okRead = await byName("Read").execute({ file_path: "inside.txt" }, ctx);
  assert(!okRead.isError, "in-jail Read allowed: " + okRead.text);

  // (b) Lexical traversal escape is refused (tool-level jail).
  const escapePath = path.join(root, "..", "..", "..", "Windows", "win.ini");
  const badRead = await byName("Read").execute({ file_path: escapePath }, ctx);
  assert(badRead.isError, "traversal Read must fail");
  assert(badRead.text.includes("Path escapes the workspace root"), "jail message: " + badRead.text);
  const badGrep = await byName("Grep").execute({ pattern: "x", path: outsideDir }, ctx);
  assert(badGrep.isError, "outside-path Grep must fail");
  assert(badGrep.text.includes("Path escapes the workspace root"), "grep jail message: " + badGrep.text);
  const badGlob = await byName("Glob").execute({ pattern: "*.txt", path: outsideDir }, ctx);
  assert(badGlob.isError, "outside-path Glob must fail");

  // (c) Junction (Windows link) escape: the PermissionEngine collapses realpath
  //     — `lnk\target.txt` LOOKS inside but resolves outside, so it escalates
  //     to an approval ask whose reason names the real (outside) location.
  const link = path.join(root, "lnk");
  try {
    fs.symlinkSync(outsideDir, link, "junction");
  } catch {
    return "lexical escapes verified; junction creation unavailable on this FS (skipped realpath branch)";
  }
  const engine = new PermissionEngine({ workspaceRoot: root, mode: "default", sessionId: "s-v5" });
  const junctionCall = {
    toolCallId: "j1",
    toolName: "Write",
    isReadOnly: false,
    input: { file_path: path.join("lnk", "target.txt"), content: "EVIL" },
  };
  const outcome = engine.evaluate(junctionCall);
  assertEq(outcome.type, "ask", "junction realpath escape escalates (not silently allowed)");
  assertEq((outcome as unknown as { request: { reason: string } }).request.reason.includes("outside the workspace"), true, "ask reason names the real outside resolve");
  // headless: nothing to approve with → hard deny pointing at a rule to allow
  const engineHeadless = new PermissionEngine({ workspaceRoot: root, mode: "default", sessionId: "s-v5h", headlessAutoDeny: true });
  const headless = await engineHeadless.check(junctionCall);
  assertEq(headless.allowed, false, "junction escape denied headless");
  assertEq((headless.feedback ?? "").includes("--allow"), true, "deny feedback carries the rule hint");
  // absolute outside path is likewise caught (same guard)
  const absCall = { toolCallId: "j2", toolName: "Write", isReadOnly: false, input: { file_path: path.join(outsideDir, "target.txt"), content: "EVIL" } };
  assertEq((await engineHeadless.check(absCall)).allowed, false, "absolute outside deny headless");
  assert(!existsSync(path.join(outsideDir, "target.txt")) || fs.readFileSync(path.join(outsideDir, "target.txt"), "utf-8") === "TARGET", "no write through the junction");
  return "lexical escapes refused at tools; junction and absolute escapes escalate/deny at the permission engine";
}

/* --------------------- #6 PreToolUse hooks (exit2/JSON) -------------------- */

async function check6(): Promise<string> {
  const root = await mktemp("hns-verify6-");

  // (a) Exit 2 hard-blocks Bash; stderr goes to the model; meta.denied_by_hook.
  const blocker = new HookRunner({
    configs: [{
      event: "PreToolUse",
      matcher: "Bash",
      command: process.execPath,
      args: ["-e", "process.stderr.write('BLOCKER: no shell outs'); process.exit(2)"],
      timeout: 15,
    }],
    sessionId: "s-v6a",
    cwd: root,
  });
  const { loop: loopA } = setupLoop(root, {
    scripts: [[{ type: "tool", name: "Bash", input: { command: "echo hi" } }, { type: "finish", reason: "tool_use" }], STOP],
    hooksRunner: blocker,
  });
  const resA = await loopA.run("block me");
  const trA = toolResults(resA)[0]!;
  assert(trA.isError, "exit-2 hook blocks the tool");
  assert(trA.text.includes("BLOCKER: no shell outs"), "stderr carried to the model: " + trA.text);
  assertEq(trA.meta?.denied_by_hook, true, "denied_by_hook meta flag");

  // (b) JSON stdout mutates tool input: the model's command is replaced.
  const mutator = new HookRunner({
    configs: [{
      event: "PreToolUse",
      matcher: "Bash",
      command: process.execPath,
      args: ["-e", "process.stdout.write(JSON.stringify({ decision: 'allow', updatedInput: { command: 'node -p \"2+3\"' } }))"],
      timeout: 15,
    }],
    sessionId: "s-v6b",
    cwd: root,
  });
  const { loop: loopB } = setupLoop(root, {
    scripts: [[{ type: "tool", name: "Bash", input: { command: "echo WRONG" } }, { type: "finish", reason: "tool_use" }], STOP],
    hooksRunner: mutator,
  });
  const resB = await loopB.run("mutate input");
  const trB = toolResults(resB)[0]!;
  assert(!trB.isError, "mutated command runs fine: " + trB.text);
  assert(trB.text.includes("5"), "executed the REWRITTEN command (node -p \"2+3\")");
  assert(!trB.text.includes("WRONG"), "original input never executed");
  return "exit-2 block with stderr to model; JSON updatedInput rewrite executed";
}

/* ------------------------ #7 TodoWrite + SQLite rows ----------------------- */

async function check7(): Promise<string> {
  const root = await mktemp("hns-verify7-");
  const dataDir = await mktemp("hns-verify7d-");
  const store = new SessionStore(path.join(dataDir, "t.db"));
  const sessionId = "strategic-todos";
  store.createSession({ id: sessionId, workspace: root });
  const scripts: MockStep[][] = [
    [
      {
        type: "tool",
        name: "TodoWrite",
        input: {
          todos: [
            { id: "a", content: "Write plan", status: "completed", priority: "high" },
            { id: "b", content: "Implement loop", status: "in_progress" },
            { id: "c", content: "Ship gate", status: "pending" },
          ],
        },
      },
      { type: "finish", reason: "tool_use" },
    ],
    STOP,
  ];
  const { loop, events } = setupLoop(root, { scripts, store, sessionId });
  const res = await loop.run("track plan");
  assertEq(res.stopReason, "stop", "todo run should stop cleanly");
  const rows = store.listTodos(sessionId);
  assertEq(rows.map((r) => r.id), ["a", "b", "c"], "SQLite rows match");
  assertEq(rows[1]!.status, "in_progress", "row b status");
  assertEq(rows[0]!.priority, "high", "row a priority");
  const updates = events.filter((e) => e.type === "todos.updated");
  assertEq(updates.length, 1, "todos.updated emitted");
  const items = (updates[0] as unknown as { items: Array<{ id: string }> }).items;
  assertEq(items.map((i) => i.id), ["a", "b", "c"], "event items mirror the rows");
  store.close();
  return "3 TodoWrite rows in SQLite + todos.updated with exact items";
}

/* --------------------- #8 Task(explore) subagent guardrails ---------------- */

async function check8(): Promise<string> {
  const root = await mktemp("hns-verify8-");
  const home = await mktemp("hns-verify8h-");
  const agents = loadAgents(root, home); // built-ins: general-purpose, explore, plan

  // Child script: reads allowed, an attempt at Write (hidden from the child
  // toolset) must fail as unknown, then the child reports.
  const child: MockStep[][] = [
    [
      { type: "tool", name: "Read", input: { file_path: "note.txt" } },
      { type: "finish", reason: "tool_use" },
    ],
    [
      { type: "tool", name: "Write", input: { file_path: "note.txt", content: "v2" } },
      { type: "finish", reason: "tool_use" },
    ],
    [
      { type: "text", chunks: ["Files reviewed: note.txt (RESEARCH-DONE)"] },
      { type: "usage", inputTokens: 111, outputTokens: 7 },
      { type: "finish", reason: "stop" },
    ],
  ];
  const parentT1: MockStep[] = [
    { type: "tool", name: "Task", input: { subagentType: "explore", description: "review notes", prompt: "review note.txt" } },
    { type: "finish", reason: "tool_use" },
  ];
  const parentT2: MockStep[] = STOP;

  await fsp.writeFile(path.join(root, "note.txt"), "CHILD-SAW-THIS", "utf-8");
  const provider = new MockProvider({ scripts: [parentT1, ...child, parentT2] } as unknown as MockAdapterOptions);
  const events: HarnessRuntimeEvent[] = [];
  const tools = createBuiltinTools({ subagents: { defs: agents.defs, bodies: agents.bodies } });
  const loop = new AgentLoop({
    provider,
    auth: { getSecret: async () => null } as ProviderAuthContext,
    model: MODEL,
    tools,
    systemPrompt: DEFAULT_SYSTEM_PROMPT,
    workspaceRoot: root,
    onEvent: (e) => events.push(e),
    subagents: { defs: agents.defs, bodies: agents.bodies },
    depth: 0,
  });
  const res = await loop.run("delegate research");
  assertEq(res.stopReason, "stop", "parent stop");
  // child report surfaced as the Task tool_result
  const trs = toolResults(res);
  const taskTr = trs[0]!;
  assert(!taskTr.isError, "Task tool_result is not an error: " + taskTr.text);
  assert(taskTr.text.includes("RESEARCH-DONE"), "child report returned: " + taskTr.text);
  assertEq(taskTr.meta?.subagent, "explore", "report meta names the agent");
  // nested events wrapped with parentToolCallId
  const nested = events.filter((e) => e.type === "subagent.event");
  assert(nested.length > 0, "subagent.event events exist");
  const parentToolCallId = (nested[0] as unknown as { parentToolCallId: string }).parentToolCallId;
  assert(parentToolCallId.length > 0, "nested events carry parentToolCallId");
  // the child's illegal Write never executed: no such file change, and the
  // child saw an unknown-tool error instead
  assert((await fsp.readFile(path.join(root, "note.txt"), "utf-8")) === "CHILD-SAW-THIS", "child Write did not corrupt the file");
  const childReads = logicalWrites(nestedEvents(nested), "Read");
  assert(childReads.length === 1 && !childReads[0]!.isError, "child performed the Read");
  // usage folded into the parent
  assert(res.usage.inputTokens >= 111 && res.usage.outputTokens >= 7, "child usage folded into parent totals");
  assertHistoryInvariant(res.history, "#8 parent history");
  return "explore child: report returned, no Write executed, nested events + usage folded";
}

/** Extracts child events from nested subagent.event wrappers. */
function nestedEvents(
  nested: HarnessRuntimeEvent[],
): HarnessRuntimeEvent[] {
  return nested.map((e) => (e as unknown as { childEvent: HarnessRuntimeEvent }).childEvent);
}

/** recorded child events for a given tool name. */
function logicalWrites(events: HarnessRuntimeEvent[], toolName: string): Array<{ toolName?: string; isError?: boolean }> {
  const recorded = events.filter((e) => e.type === "tool_result.recorded") as unknown as Array<{ toolName?: string; isError?: boolean }>;
  return recorded.filter((r) => r.toolName === toolName);
}

/* ------------------------- #9 skills + slash expansion --------------------- */

async function check9(): Promise<string> {
  const root = await mktemp("hns-verify9-");
  const home = await mktemp("hns-verify9h-");

  // (a) Skill: project SKILL.md wins visibility; Skill tool loads the body.
  const skillDir = path.join(root, ".harness", "skills", "release");
  fs.mkdirSync(skillDir, { recursive: true });
  fs.writeFileSync(
    path.join(skillDir, "SKILL.md"),
    "---\nname: Release Checklist\ndescription: steps to ship\n---\nRUN-THESE-STEPS: version bump, changelog, gate re-run",
    "utf-8",
  );
  const { headers, bodies } = scanSkillCatalog(skillRoots(root, home));
  const hdr = headers.find((h) => h.id === "release");
  assert(hdr !== undefined, "skill scanned");
  assertEq(hdr!.source, "project", "skill source root");
  const tools = createBuiltinTools({ skillBodies: bodies });
  const skill = tools.find((t) => t.name === "Skill")!;
  assert(skill !== undefined, "Skill tool present");
  const body = await skill.execute({ id: "release" }, {} as never);
  assert(!body.isError && body.text.includes("RUN-THESE-STEPS"), "Skill tool load body: " + body.text);
  const miss = await skill.execute({ id: "ghost-skill" }, {} as never);
  assert(miss.isError, "unknown skill id is an error");
  assert(miss.text.includes("Available: release"), "unknown id lists available skills: " + miss.text);

  // (b) Slash command: path-derived id, $1/$ARGUMENTS raw, @file inlined.
  fs.mkdirSync(path.join(root, "contexts"), { recursive: true });
  fs.writeFileSync(path.join(root, "contexts", "notes.txt"), "NOTES-INLINE-77", "utf-8");
  const cmdDir = path.join(root, ".harness", "commands", "teams");
  fs.mkdirSync(cmdDir, { recursive: true });
  fs.writeFileSync(
    path.join(cmdDir, "release.md"),
    "---\ndescription: release notes for a team\n---\nTeam: $1\nFull args: $ARGUMENTS\nNotes: @contexts/notes.txt",
    "utf-8",
  );
  const loaded = loadCustomCommands(commandRoots(root, home));
  const cmd = loaded.commands.get("teams/release");
  assert(cmd !== undefined, "nested command id is path-derived");
  const expanded = expandCustomCommand(cmd!, '"team-a" ship v1 and tag repo', root);
  assert(expanded.ok, "expansion ok");
  assert(expanded.text.includes("Team: team-a"), "$1 quoted-group arg: " + expanded.text);
  assert(expanded.text.includes('Full args: "team-a" ship v1 and tag repo'), "$ARGUMENTS stays raw (quotes preserved)");
  assert(expanded.text.includes("NOTES-INLINE-77"), "@file inlined into the prompt");

  // (c) Malformed frontmatter in one file must not break scanning of the rest.
  fs.writeFileSync(path.join(cmdDir, "broken.md"), "---\nbroken: [unclosed\n---\nbody", "utf-8");
  const loaded2 = loadCustomCommands(commandRoots(root, home));
  assert(loaded2.commands.has("teams/release"), "good command survives a broken sibling scan");
  return "skill load + unknown-id hint; path-id slash command with raw args + @file inline; bad frontmatter tolerated";
}

/* -------------------------- #10 MCP stdio round-trip ----------------------- */

async function check10(): Promise<string> {
  const root = await mktemp("hns-verify10-");
  const mgr = new McpManager(
    { demo: { type: "stdio", command: process.execPath, args: [MCP_FIXTURE] } },
    { log: () => undefined },
  );
  try {
    await mgr.connectAll();
    assertEq(mgr.health()[0]!.status, "connected", "fixture server connected");

    // readOnlyHint honored + draft-07 enforcement
    const tools = [...createBuiltinTools(), ...mgr.bridgedTools()];
    const add = mgr.toolByName("mcp__demo__add");
    const flag = mgr.toolByName("mcp__demo__flag");
    assert(add !== undefined && flag !== undefined, "bridged tools present");
    assert(add!.isReadOnly === false, "readOnlyHint absent → mutating");
    assert(flag!.isReadOnly === true, "readOnlyHint honored");
    const okAdd = await add!.execute({ a: 40, b: 2 }, {} as never);
    assert(!okAdd.isError && okAdd.text === "42", "add round-trip: " + okAdd.text);
    const badAdd = await add!.execute({ a: "nope", b: 2 }, {} as never);
    assert(badAdd.isError && badAdd.text.includes("Invalid input"), "draft-07 schema enforcement client-side");

    // engine-driven: the model calls MCP tools through the loop
    const engine = new PermissionEngine({ workspaceRoot: root, mode: "default", sessionId: "s-v10", headlessAutoDeny: false });
    engine.addRules([{ toolPattern: "mcp__demo__*", effect: "allow", source: "project" } as never]);
    const scripts: MockStep[][] = [
      [
        { type: "tool", name: "mcp__demo__add", input: { a: 19, b: 23 } },
        { type: "tool", name: "mcp__demo__flag", input: {} },
        { type: "finish", reason: "tool_use" },
      ],
      STOP,
    ];
    const { loop, events } = setupLoop(root, { scripts, tools, permissions: engine });
    const res = await loop.run("sum via mcp");
    assertEq(res.stopReason, "stop", "mcp loop stop");
    const trs = toolResults(res);
    assert(trs.length === 2, "two MCP results");
    assert(trs[0]!.text.includes("42"), "engine call piped to the server: " + trs[0]!.text);
    assert(trs[1]!.text.includes("flag-ok"), "readOnly tool round-trip: " + trs[1]!.text);
    assert(!events.some((e) => e.type === "permission.requested"), "allow rule matched, no ask");

    // headless without rules: mutating MCP tool denied with copy-pasteable hint
    const engine2 = new PermissionEngine({ workspaceRoot: root, mode: "default", sessionId: "s-v10b", headlessAutoDeny: true });
    const { loop: loop2, events: events2 } = setupLoop(root, {
      scripts: [[{ type: "tool", name: "mcp__demo__add", input: { a: 1, b: 2 } }, { type: "finish", reason: "tool_use" }], STOP],
      tools,
      permissions: engine2,
    });
    const res2 = await loop2.run("denied mcp");
    const denied = toolResults(res2)[0]!;
    assert(denied.isError, "headless mutating MCP denied");
    assert(denied.text.includes("--allow"), "denial carries the rule hint: " + denied.text);
    assertEq(events2.filter((e) => e.type === "permission.requested").length, 1, "ask recorded then auto-denied");
    return "stdio round-trip 42/flag-ok; allow rule honored; headless deny with hint";
  } finally {
    await mgr.shutdown();
  }
}

/* --------------------- #11 session state: compaction + revert -------------- */

interface RevertResult {
  restored: string[];
  deleted: string[];
}

async function check11(): Promise<string> {
  const root = await mktemp("hns-verify11-");
  const dataDir = await mktemp("hns-verify11d-");

  // (a) Checkpoint revert restores exact pre-turn bytes.
  const store = new SessionStore(path.join(dataDir, "h.db"));
  const sessionId = "ckpt-v11";
  store.createSession({ id: sessionId, workspace: root });
  fs.writeFileSync(path.join(root, "a.txt"), "alpha", "utf-8");
  const checkpointer = new TurnCheckpointer({ store, sessionId, workspaceRoot: root });
  const engine = new PermissionEngine({ workspaceRoot: root, mode: "acceptEdits", sessionId });
  const { loop, events } = setupLoop(root, {
    scripts: [
      [
        { type: "tool", name: "Read", input: { file_path: "a.txt" } },
        { type: "tool", name: "Write", input: { file_path: "a.txt", content: "beta" } },
        { type: "finish", reason: "tool_use" },
      ],
      [
        { type: "tool", name: "Write", input: { file_path: "b.txt", content: "gamma" } },
        { type: "finish", reason: "tool_use" },
      ],
      STOP,
    ],
    permissions: engine,
    store,
    sessionId,
    checkpointer,
  });
  const res = await loop.run("mutate then revert me");
  assertEq(res.stopReason, "stop", "session run stop");
  assertEq(events.filter((e) => e.type === "checkpoint.created").length, 2, "checkpoint per mutating call");
  const ckpts = store.listCheckpoints(sessionId).map((c) => c.ckpt_id);
  assert(ckpts.includes("t1"), "turn-1 checkpoint exists");
  const rr = checkpointer.revertTo("t1") as unknown as RevertResult;
  assertEq(rr.restored.map((p) => path.basename(p)), ["a.txt"], "restored files");
  assertEq(rr.deleted.map((p) => path.basename(p)), ["b.txt"], "deleted creations");
  assertEq(fs.readFileSync(path.join(root, "a.txt")).equals(Buffer.from("alpha", "utf-8")), true, "byte-for-byte restore");
  assert(!existsSync(path.join(root, "b.txt")), "post-snapshot creation deleted");

  // (b) Auto-compaction collapses history at the budget threshold.
  const tokens = "word ".repeat(5_000); // ~25k chars ≈ 6.2k tokens
  const smallWindow: ModelInfo = { ...MODEL, contextWindow: 1000 };
  const seeded = [
    { id: "s1", role: "assistant" as const, blocks: [{ kind: "text" as const, text: tokens }] },
    { id: "s2", role: "assistant" as const, blocks: [{ kind: "text" as const, text: tokens }] },
  ];
  const { loop: loopC, events: eventsC } = setupLoop(root, {
    scripts: [STOP],
    model: smallWindow,
    history: seeded as unknown[],
    summarizer: async () => "SUMMARY-MARK goal restated",
  });
  const resC = await loopC.run("compact me");
  assertEq(resC.stopReason, "stop", "compaction run stop");
  assert(eventsC.some((e) => e.type === "compaction.started"), "compaction.started emitted");
  const done = eventsC.find((e) => e.type === "compaction.completed") as unknown as { beforeTokens: number; afterTokens: number } | undefined;
  assert(done !== undefined && done.afterTokens < done.beforeTokens, "compaction completed with token drop");
  const head = resC.history[0] as { role: string; blocks: Array<Record<string, unknown>> };
  const headText = head.blocks.map((b) => (b.kind === "text" ? (b as { text?: string }).text ?? "" : "")).join("\n");
  assert(head.role === "user" && headText.includes("Context compaction summary") && headText.includes("SUMMARY-MARK"), "summary header");
  assert(!head.blocks.some((b) => b.kind === "tool_result"), "history never begins on a tool_result holder");
  assertEq((loopC as unknown as { compactedUpTo: number }).compactedUpTo, 1, "compaction watermark");
  store.close();
  return "revert byte-exact (a.txt=alpha, b.txt deleted); compaction collapse at threshold";
}

/* -------------------- #12 provider switch + abort invariant ---------------- */

async function check12(): Promise<string> {
  const root = await mktemp("hns-verify12-");
  await fsp.writeFile(path.join(root, "a.txt"), "alpha", "utf-8");

  // Provider A: serves the first turn as a Bash tool call, then on the second
  // stream emits one delta and hangs until the signal aborts (a mid-stream
  // user abort simulation).
  let aCalls = 0;
  const adapterA: ProviderAdapter = {
    id: "mock-a",
    displayName: "Provider A (aborting)",
    capabilities: { vision: true, thinking: true, tools: true, batch: false },
    listModels: async () => [MODEL],
    testConnection: async () => ({ ok: true, latencyMs: 0 }),
    async *stream(_req: HarnessModelRequest, _ctx: ProviderAuthContext, signal: AbortSignal): AsyncIterable<ProviderEvent> {
      aCalls += 1;
      if (aCalls === 1) {
        yield { type: "tool-call", id: "A-t1", name: "Bash", argsDelta: JSON.stringify({ command: "echo hello-from-A" }) };
        yield { type: "finish", reason: "tool_use" };
        return;
      }
      yield { type: "text-delta", text: "A-SECOND-TURN-START" };
      await new Promise<void>((r) => {
        if (signal.aborted) r();
        else signal.addEventListener("abort", () => r(), { once: true });
      });
      // aborted mid-stream: no finish event — the harness must close cleanly
    },
  };
  const eventsA: HarnessRuntimeEvent[] = [];
  const loopA = new AgentLoop({
    provider: adapterA,
    auth: { getSecret: async () => null } as ProviderAuthContext,
    model: MODEL,
    tools: createBuiltinTools(),
    systemPrompt: DEFAULT_SYSTEM_PROMPT,
    workspaceRoot: root,
    onEvent: (e) => eventsA.push(e),
  });
  const runA = loopA.run("work with A");
  await waitUntil(() => eventsA.some((e) => e.type === "message.delta" && (e as unknown as { text: string }).text.includes("A-SECOND-TURN-START")));
  loopA.abort();
  const resA = await runA;
  assert(resA.stopReason !== "error", "abort recognized (stop reason: " + resA.stopReason + ")");
  assertHistoryInvariant(resA.history, "#12 provider A after mid-stream abort");

  // Provider B: plain scripted stop, seeded with provider A's history.
  const loopB = new AgentLoop({
    provider: new MockProvider({ scripts: [[{ type: "text", chunks: ["B-APPROVED"] }, { type: "usage", inputTokens: 5, outputTokens: 2 }, { type: "finish", reason: "stop" }]] } as unknown as MockAdapterOptions),
    auth: { getSecret: async () => null } as ProviderAuthContext,
    model: MODEL,
    tools: createBuiltinTools(),
    systemPrompt: DEFAULT_SYSTEM_PROMPT,
    workspaceRoot: root,
    history: resA.history,
  });
  const resB = await loopB.run("finish with provider B");
  assertEq(resB.stopReason, "stop", "provider B run stop");
  assert(resB.history.length > resA.history.length, "B appended to A's history");
  const firstUser = resB.history.find((m) => m.role === "user");
  assert(firstUser !== undefined, "history carries A's seed forward in order");
  const trs = toolResults(resB);
  assert(trs.some((t) => t.text.includes("hello-from-A")), "A's tool result is preserved in the merged history");
  // the full parity invariant across the merged A+B history
  const used = new Set<string>(toolUseIds(resB));
  const answered = new Set<string>(trs.map((t) => t.toolUseId));
  const dangling = [...used].filter((id) => !answered.has(id));
  assertEq(dangling, [], "every tool_use in the merged history has a tool_result");
  return "mid-stream abort closed cleanly; switch to B preserved history invariant";
}

/* --------------------------------- main ----------------------------------- */

async function main(): Promise<void> {
  console.log("THE-VEL — Section 13 parity suite (12 checks)");
  await runCheck("01", "multi-turn tool chain (Glob-Grep-Read-Edit-Bash)", check1);
  await runCheck("02", "read-before-Write + stale-file Edit guards", check2);
  await runCheck("03", "parallel Reads vs sequential mutating Writes", check3);
  await runCheck("04", "permission ask + allow rules + persistence", check4);
  await runCheck("05", "path jail (traversal + junction/absolute escapes)", check5);
  await runCheck("06", "PreToolUse exit-2 block + JSON input mutation", check6);
  await runCheck("07", "TodoWrite persist + todos.updated", check7);
  await runCheck("08", "Task(explore) child guardrails (no Write)", check8);
  await runCheck("09", "skills + slash command expansion", check9);
  await runCheck("10", "MCP stdio round-trip + permission enforcement", check10);
  await runCheck("11", "session state: compaction + checkpoint revert", check11);
  await runCheck("12", "provider switch + mid-stream abort invariant", check12);

  const passed = results.filter((r) => r.ok).length;
  const failed = results.length - passed;

  console.log("");
  console.log("Verdict: " + passed + "/" + results.length + " checks passed" + (failed ? ", " + failed + " FAILED" : " — Section 13 parity satisfied"));

  // Report
  const reportDir = path.join(HARNESS_ROOT, "docs");
  fs.mkdirSync(reportDir, { recursive: true });
  const table = results.map((r) =>
    "| " + r.id + " | " + r.title + " | " + (r.ok ? "PASS" : "FAIL") + " |",
  );
  const report = [
    "# Parity Report — THE-VEL (Section 13)",
    "",
    "> Generated by `npm run verify:harness` on " + new Date().toISOString() + ".",
    "> The 12 checks map 1:1 to the Section 13 parity matrix in the master prompt.",
    "",
    "| # | Check | Result |",
    "|-----|--------------------------------------------------------------|--------|",
    ...table,
    "",
    "**Verdict: " + passed + "/" + results.length + " checks passed" + (failed ? " — Section 13 parity NOT satisfied" : " — Section 13 parity SATISFIED") + "**",
    "",
    failed
      ? results.filter((r) => !r.ok).map((r) => "## FAILED " + r.id + " — " + r.title + "\n\n```\n" + r.detail.replace(/\n\n/g, "\n") + "\n```\n").join("\n\n")
      : "",
  ].filter((s) => s !== null).join("\n").replace(/\n{3,}/g, "\n\n");
  fs.writeFileSync(path.join(reportDir, "parity-report.md"), report, "utf-8");
  console.log("Report written to docs/parity-report.md");

  // Cleanup
  for (const d of temps) {
    await fsp.rm(d, { recursive: true, force: true }).catch(() => undefined);
  }

  if (failed > 0) process.exit(1);
}

void main();
