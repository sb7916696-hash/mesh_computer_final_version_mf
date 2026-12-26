/**
 * THE-VEL's catalog of CLI coding agents (cli-catalog.json): 123 agents from the
 * awesome-cli-coding-agents list and Termdex, each with its GitHub repo, its binary, its install
 * command and the connection templates its own README documents (one-shot prompt form, ACP
 * command, MCP-server command, RPC, own server). Built by reading every listed repo's README on
 * 2026-11-09 and keeping only command lines run with the agent's own binary.
 */
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

export interface CatalogAgent {
  id: string;
  name: string;
  repo: string;
  stars: string | null;
  binary: string | null;
  install: string | null;
  acp?: string[];
  mcpServer?: string[];
  rpc?: string[];
  server?: string[];
  /** The documented one-shot form, the prompt as "{prompt}": e.g. ["-m", "{prompt}"]. */
  oneshot?: string[];
  documented?: string[];
}

let cache: CatalogAgent[] | null = null;

export function loadCatalog(): CatalogAgent[] {
  if (cache !== null) return cache;
  const here = path.dirname(fileURLToPath(import.meta.url));
  for (const p of [path.join(here, "..", "cli-catalog.json"), path.join(here, "..", "..", "src", "cli-catalog.json")]) {
    try {
      cache = (JSON.parse(fs.readFileSync(p, "utf8")) as { agents: CatalogAgent[] }).agents;
      return cache;
    } catch { /* next */ }
  }
  cache = [];
  return cache;
}

/**
 * Whether a program's help looks like this catalog agent's, so a different program with a common
 * name (`forge`, `zap`, `agent`) isn't taken for it: its name, its binary or its repo appears, or
 * the help talks about prompts / agents / models.
 */
export function looksLike(agent: CatalogAgent, help: string): boolean {
  const h = help.toLowerCase();
  // Its name or its repo's name, not just the program name it was found by (that is how `ollama`
  // was once taken for claw-code-agent).
  const names = [agent.name, agent.repo.split("/").pop() ?? ""].map((n) => n.toLowerCase()).filter((n) => n.length >= 3);
  if (names.some((n) => h.includes(n))) return /prompt|agent|model|\bai\b|llm|chat|code/.test(h);
  return /\bagent\b/.test(h) && /prompt|model|llm/.test(h);
}
