/**
 * Catalog route (spec 14 / master §10.1): the combined menu model for the UI —
 * slash commands (built-in + custom + MCP), subagents, skills, and effective
 * permission rules.
 */
import type { FastifyInstance } from "fastify";
import { z } from "zod";
import { CatalogResponseSchema } from "@harness-studio/shared";
import {
  CommandRouter,
  builtinDenyRules,
  commandRoots,
  loadAgents,
  loadPermissionRules,
  permissionRuleSources,
  scanSkillCatalog,
  skillRoots,
  type Rule,
} from "@harness-studio/harness";
import type { ServerContext } from "../context.js";
import { sendParsed } from "../errors.js";

/**
 * The DTO narrows rule sources to builtin/project/session; user/local rules
 * fold into `project` because the UI only distinguishes built-in defaults.
 */
function toWireRule(rule: Rule): { toolPattern: string; effect: "allow" | "deny" | "ask"; source: "builtin" | "project" | "session" } {
  const source = rule.source === "builtin"
    ? "builtin"
    : rule.source === "session"
      ? "session"
      : "project";
  return { toolPattern: rule.toolPattern, effect: rule.effect, source };
}

export function registerCatalogRoutes(app: FastifyInstance, ctx: ServerContext): void {
  app.get("/api/catalog", async (_request, reply) => {
    const workspaceRoot = ctx.workspace.path;
    const router = new CommandRouter({ roots: commandRoots(workspaceRoot, ctx.userHome) });
    router.setMcpPrompts(ctx.mcp.promptCommands());

    const agents = loadAgents(workspaceRoot, ctx.userHome);
    const skills = scanSkillCatalog(skillRoots(workspaceRoot, ctx.userHome));
    router.setSkills(skills.bodies.values());

    const rules: Rule[] = [
      ...builtinDenyRules(),
      ...loadPermissionRules(
        workspaceRoot,
        permissionRuleSources(workspaceRoot, ctx.userHome, ctx.trust.isAllowed(workspaceRoot)),
      ),
    ];

    return sendParsed(reply, CatalogResponseSchema, {
      slashCommands: router.catalog().map((entry) => ({
        name: entry.name,
        description: entry.description,
        source: entry.source,
        ...(entry.usage !== undefined ? { usage: entry.usage } : {}),
        ...(entry.allowedTools !== undefined ? { allowedTools: entry.allowedTools } : {}),
        ...(entry.model !== undefined ? { model: entry.model } : {}),
      })),
      subagents: agents.defs.map((def) => ({
        name: def.name,
        description: def.description,
        ...(def.tools !== undefined ? { tools: def.tools } : {}),
        maxTurns: def.maxTurns,
      })),
      skills: [...skills.bodies.values()].map((skill) => ({
        id: skill.id,
        name: skill.name,
        description: skill.description,
        autoinvoke: skill.autoinvoke,
      })),
      permissionRules: rules.map(toWireRule),
    });
  });
}

void z;
