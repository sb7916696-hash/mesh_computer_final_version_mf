/**
 * Built-in subagents (spec 5 / master §7.4): defined in code, never writable
 * from disk. explore/plan are strictly read-only toolsets; general-purpose
 * inherits the full parent suite.
 */
export interface AgentDef {
  name: string; // kebab-case id, unique (built-ins win over custom files)
  description: string;
  /** tool names allowed; undefined = inherit the parent's full toolset */
  tools?: string[];
  /** model override; when unresolvable the child inherits the parent's model */
  model?: string;
  maxTurns: number;
  systemPromptAddendum?: string;
  builtin?: true;
}

export const BUILTIN_AGENTS: AgentDef[] = [
  {
    name: "general-purpose",
    description: "Multi-step research, implementation and edits with a fresh context; full tool suite.",
    maxTurns: 25,
    systemPromptAddendum:
      "You are the general-purpose subagent. Own the task end to end: investigate, act, and verify. " +
      "Return a concise final report (what you did, files changed, results).",
    builtin: true,
  },
  {
    name: "explore",
    description: "Fast read-only codebase search: find code, symbols and patterns. Cannot modify files.",
    tools: ["Read", "Glob", "Grep"],
    maxTurns: 25,
    systemPromptAddendum:
      "You are the explore subagent: a read-only investigator. Search broadly (Glob/Grep), read precisely (Read), " +
      "and report findings with specific file paths and line references. You cannot create or modify files.",
    builtin: true,
  },
  {
    name: "plan",
    description: "Read-only architectural planner: proposes designs and implementation plans from code evidence.",
    tools: ["Read", "Glob", "Grep", "TodoWrite"],
    maxTurns: 25,
    systemPromptAddendum:
      "You are the planning subagent. Investigate the codebase read-only and produce a structured plan " +
      "(goals, approach, touched files, risks). Do not modify files.",
    builtin: true,
  },
];
