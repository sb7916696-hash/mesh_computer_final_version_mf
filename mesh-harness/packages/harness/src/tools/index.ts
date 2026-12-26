/**
 * Built-in tool wiring (master §7.2 Phase 3 origin). Returns tool objects
 * whose provider-facing JSON Schema is built lazily so tools/index has no
 * circular dependency with providers' zodToDraft07.
 */
import { zodToDraft07 } from "@harness-studio/providers";
import type { ToolSchema } from "@harness-studio/providers";
import type { BuiltinTool } from "./registry.js";
import type { ProcessRegistry } from "../loop/cancellation.js";
import { readTool } from "./read.js";
import { writeTool } from "./write.js";
import { editTool } from "./edit.js";
import { globTool } from "./glob.js";
import { grepTool } from "./grep.js";
import { bashTool } from "./bash.js";
import { bashOutputTool, killShellTool } from "./background-shells.js";
import { notebookEditTool } from "./notebook.js";
import { webFetchTool } from "./webfetch.js";
import { webSearchTool } from "./websearch.js";
import { todoTool } from "./todo.js";
import { skillTool } from "./skill.js";
import { taskTool } from "./task.js";
import { askUserTool } from "./ask-user.js";
import { exitPlanTool } from "./exit-plan.js";
import { memoryTool } from "../context/auto-memory.js";
import { lspTool } from "./lsp.js";
import type { LspManager } from "../lsp/manager.js";
import type { SkillBody } from "../skills/skills.js";
import type { AgentDef } from "../subagents/builtins.js";
import type { SubagentRegistryView } from "../loop/agent-loop.js";

export interface ToolContextOptions {
  workspaceRoot: string;
  signal: AbortSignal;
  processes?: ProcessRegistry;
}

export interface BuiltinToolsExtras {
  /** scanned skill catalog bodies (Skill tool loads on demand, spec 6) */
  skillBodies?: Map<string, SkillBody>;
  /** subagent registry view (Task tool ads available agents, spec 5) */
  subagents?: SubagentRegistryView;
  /** false leaves out the Memory tool (`autoMemory: false` in user settings) */
  memory?: boolean;
  /** language servers; when present the Lsp tool is registered */
  lsp?: LspManager;
}

export function createBuiltinTools(extras: BuiltinToolsExtras = {}): BuiltinTool[] {
  const tools: BuiltinTool[] = [
    readTool, writeTool, editTool, notebookEditTool, globTool, grepTool, bashTool, bashOutputTool, killShellTool,
    webFetchTool, webSearchTool, todoTool,
  ];
  if (extras.skillBodies !== undefined) tools.push(skillTool(() => extras.skillBodies!.values()));
  if (extras.subagents !== undefined) {
    const defs: AgentDef[] = extras.subagents.defs;
    tools.push(taskTool(() => defs.map((d) => ({ name: d.name }))));
  }
  tools.push(askUserTool());
  tools.push(exitPlanTool());
  if (extras.lsp !== undefined) tools.push(lspTool(extras.lsp));
  if (extras.memory !== false) tools.push(memoryTool());
  return tools;
}

export function createToolContext(opts: ToolContextOptions) {
  return { workspaceRoot: opts.workspaceRoot, readFiles: new Map(), signal: opts.signal, processes: opts.processes };
}

/** Raw BuiltinTool -> LLM-facing ToolSchema[] (draft-07). */
export function toProviderToolSchemas(tools: BuiltinTool[]): ToolSchema[] {
  return tools.map((t) => ({
    name: t.name,
    description: t.description,
    // An MCP tool's own schema, as its server gave it; built-in tools from their zod shape.
    parameters: t.inputSchema !== undefined ? (t.inputSchema as ReturnType<typeof zodToDraft07>) : zodToDraft07(t.parameters),
  }));
}
