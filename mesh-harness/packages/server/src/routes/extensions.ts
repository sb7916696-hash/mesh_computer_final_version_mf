/**
 * Extension routes: list and manage skills, plugins and hooks, and import an
 * existing Claude Code setup. User-level changes go to `~/.harness/`. Running
 * sessions keep what they loaded; new sessions pick changes up.
 */
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import type { FastifyInstance } from "fastify";
import { z } from "zod";
import {
  ClaudeImportBodySchema,
  ClaudeImportPreviewSchema,
  ClaudeImportReportSchema,
  ExtensionsResponseSchema,
  HookCreateBodySchema,
  MarketplacesResponseSchema,
  OkResponseSchema,
  PluginInstallBodySchema,
  PluginOptionsBodySchema,
  PluginPatchBodySchema,
  PluginViewSchema,
  SkillCreateBodySchema,
} from "@harness-studio/shared";
import {
  HOOK_EVENTS,
  addMarketplace,
  applyClaudeImport,
  commandRoots,
  enabledPluginComponents,
  installFromMarketplace,
  installPlugin,
  listMarketplacePlugins,
  listMarketplaces,
  listPlugins,
  loadAgents,
  loadCustomCommands,
  normalizeHookSettings,
  removePlugin,
  scanClaudeConfig,
  scanSkillCatalog,
  setPluginEnabled,
  setPluginOptions,
  skillRoots,
  type PluginInfo,
} from "@harness-studio/harness";
import type { ServerContext } from "../context.js";
import { badRequest, notFound, parseBody, parseParams, sendParsed } from "../errors.js";
import { readJson } from "../settings.js";

const NameParams = z.object({ name: z.string().min(1) });
const IdParams = z.object({ id: z.string().min(1) });
const IndexParams = z.object({ index: z.coerce.number().int().min(0) });

function pluginView(p: PluginInfo): z.infer<typeof PluginViewSchema> {
  return {
    name: p.name,
    version: p.version,
    description: p.description,
    enabled: p.enabled,
    skills: p.skills,
    commands: p.commands,
    agents: p.agents,
    hooks: p.hooks,
    mcpServers: p.mcpServers,
    warnings: p.warnings,
    options: p.options,
  };
}

function userSkillsDir(home: string): string {
  return path.join(home, ".harness", "skills");
}

function yamlValue(text: string): string {
  return JSON.stringify(text.replace(/\s+/g, " ").trim());
}

/** Clones a repository and copies in the skills it holds: itself, or folders under it or `skills/`. */
function installSkillsFromGit(url: string, root: string): void {
  if (!url.startsWith("https://")) throw badRequest("Use an https:// git address");
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), "vel-skill-"));
  try {
    const clone = spawnSync("git", ["clone", "--depth", "1", "--", url, temp], { encoding: "utf-8", windowsHide: true, timeout: 120_000 });
    if (clone.status !== 0) throw badRequest("Could not download that repository: " + String(clone.stderr).trim().slice(0, 300));
    const candidates = [
      temp,
      ...[temp, path.join(temp, "skills")].flatMap((dir) =>
        fs.existsSync(dir) ? fs.readdirSync(dir, { withFileTypes: true }).filter((e) => e.isDirectory() && e.name !== ".git").map((e) => path.join(dir, e.name)) : []),
    ];
    const found = candidates.filter((dir) => fs.existsSync(path.join(dir, "SKILL.md")));
    if (found.length === 0) throw badRequest("No SKILL.md found in that repository");
    for (const dir of found) {
      const name = dir === temp ? path.basename(new URL(url).pathname).replace(/\.git$/, "") : path.basename(dir);
      fs.cpSync(dir, path.join(root, name), { recursive: true, filter: (from) => ![".git", "node_modules"].includes(path.basename(from)) });
    }
  } finally {
    fs.rmSync(temp, { recursive: true, force: true, maxRetries: 3 });
  }
}

export function registerExtensionRoutes(app: FastifyInstance, ctx: ServerContext): void {
  const home = ctx.userHome;
  const workspace = (): string => ctx.workspace.path;
  const reloadMcp = async (): Promise<void> => {
    ctx.mcp.load();
    await ctx.mcp.connectAll();
  };
  // ConfigChange tells a running session that its extensions moved under it.
  const configChanged = (source: string, reason: string): void => {
    void ctx.sessions.fireHook("ConfigChange", { source, reason });
  };

  app.get("/api/extensions", async (_request, reply) => {
    const plugins = enabledPluginComponents(home);
    const skills = scanSkillCatalog([...plugins.skillRoots, ...skillRoots(workspace(), home)]);
    const userDir = path.resolve(userSkillsDir(home)) + path.sep;
    const commands = loadCustomCommands([...plugins.commandRoots, ...commandRoots(workspace(), home)]);
    const agents = loadAgents(workspace(), home, plugins.agentDirs);

    const userHooks = normalizeHookSettings(readJson(ctx.settings.userPath()).hooks).hooks;
    const projectHooks = normalizeHookSettings(ctx.settings.effectiveProject().hooks).hooks;

    return sendParsed(reply, ExtensionsResponseSchema, {
      skills: [...skills.bodies.values()].map((s) => ({
        id: s.id,
        name: s.name,
        description: s.description,
        source: s.source,
        removable: (path.resolve(s.baseDir) + path.sep).startsWith(userDir),
      })),
      plugins: listPlugins(home).map(pluginView),
      hooks: [
        ...userHooks.map((h, index) => ({ index, scope: "user" as const, event: h.event, matcher: h.matcher ?? null, command: h.url ?? h.prompt ?? h.command, timeout: h.timeout })),
        ...projectHooks.map((h) => ({ index: null, scope: "project" as const, event: h.event, matcher: h.matcher ?? null, command: h.url ?? h.prompt ?? h.command, timeout: h.timeout })),
        ...plugins.hooks.map((h) => ({ index: null, scope: "plugin" as const, event: h.event, matcher: h.matcher ?? null, command: h.url ?? h.prompt ?? h.command, timeout: h.timeout })),
      ],
      hookEvents: [...HOOK_EVENTS],
      commands: [...commands.commands.values()].map((c) => ({ name: c.id, description: c.description ?? "" })),
      agents: agents.defs.map((a) => ({ name: a.name, description: a.description })),
    });
  });

  // ---- skills ----

  app.post("/api/extensions/skills", async (request, reply) => {
    const body = parseBody(SkillCreateBodySchema, request.body);
    const root = userSkillsDir(home);
    fs.mkdirSync(root, { recursive: true });
    if ("fromUrl" in body) {
      installSkillsFromGit(body.fromUrl, root);
      configChanged("skill", "skills installed from " + body.fromUrl);
      return sendParsed(reply, OkResponseSchema, { ok: true }, 201);
    }
    if ("fromPath" in body) {
      const source = path.resolve(body.fromPath);
      if (!fs.existsSync(path.join(source, "SKILL.md"))) {
        throw badRequest("No SKILL.md in " + source);
      }
      const target = path.join(root, path.basename(source));
      fs.cpSync(source, target, {
        recursive: true,
        filter: (from) => ![".git", "node_modules"].includes(path.basename(from)),
      });
      configChanged("skill", "skill added from " + source);
      return sendParsed(reply, OkResponseSchema, { ok: true }, 201);
    }
    const dir = path.join(root, body.name);
    if (fs.existsSync(dir)) throw badRequest("A skill named " + body.name + " already exists");
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(
      path.join(dir, "SKILL.md"),
      "---\nname: " + body.name + "\ndescription: " + yamlValue(body.description) + "\n---\n\n" + body.body.trim() + "\n",
      "utf-8",
    );
    configChanged("skill", "skill created: " + body.name);
    return sendParsed(reply, OkResponseSchema, { ok: true }, 201);
  });

  app.delete("/api/extensions/skills/:id", async (request, reply) => {
    const { id } = parseParams(IdParams, request.params);
    const root = path.resolve(userSkillsDir(home));
    const target = path.resolve(root, id);
    if (!target.startsWith(root + path.sep) || !fs.existsSync(path.join(target, "SKILL.md"))) {
      throw notFound("Unknown user skill: " + id);
    }
    fs.rmSync(target, { recursive: true, force: true });
    configChanged("skill", "skill removed: " + id);
    return sendParsed(reply, OkResponseSchema, { ok: true });
  });

  // ---- plugins ----

  app.post("/api/extensions/plugins", async (request, reply) => {
    const { source } = parseBody(PluginInstallBodySchema, request.body);
    let info: PluginInfo;
    try {
      info = installPlugin(home, source);
    } catch (e) {
      throw badRequest((e as Error).message);
    }
    await reloadMcp();
    configChanged("plugin", "plugin installed: " + info.name);
    return sendParsed(reply, PluginViewSchema, pluginView(info), 201);
  });

  app.patch("/api/extensions/plugins/:name", async (request, reply) => {
    const { name } = parseParams(NameParams, request.params);
    const { enabled } = parseBody(PluginPatchBodySchema, request.body);
    if (!listPlugins(home).some((p) => p.name === name)) throw notFound("Unknown plugin: " + name);
    setPluginEnabled(home, name, enabled);
    await reloadMcp();
    configChanged("plugin", "plugin " + (enabled ? "enabled" : "disabled") + ": " + name);
    return sendParsed(reply, OkResponseSchema, { ok: true });
  });

  app.put("/api/extensions/plugins/:name/options", async (request, reply) => {
    const { name } = parseParams(NameParams, request.params);
    const { values } = parseBody(PluginOptionsBodySchema, request.body);
    if (!listPlugins(home).some((p) => p.name === name)) throw notFound("Unknown plugin: " + name);
    await setPluginOptions(home, name, values, async (keyId, value) => {
      await ctx.vault.write(keyId, value);
    });
    await reloadMcp();
    configChanged("plugin", "plugin options saved: " + name);
    return sendParsed(reply, OkResponseSchema, { ok: true });
  });

  app.delete("/api/extensions/plugins/:name", async (request, reply) => {
    const { name } = parseParams(NameParams, request.params);
    if (!removePlugin(home, name)) throw notFound("Unknown plugin: " + name);
    await reloadMcp();
    configChanged("plugin", "plugin removed: " + name);
    return sendParsed(reply, OkResponseSchema, { ok: true });
  });

  // ---- marketplaces ----

  app.get("/api/extensions/marketplaces", async (_request, reply) => {
    return sendParsed(reply, MarketplacesResponseSchema, {
      marketplaces: listMarketplaces(home).map((m) => ({ name: m.name, origin: m.origin })),
      plugins: listMarketplacePlugins(home),
    });
  });

  app.post("/api/extensions/marketplaces", async (request, reply) => {
    const { source } = parseBody(PluginInstallBodySchema, request.body);
    try {
      addMarketplace(home, source);
    } catch (e) {
      throw badRequest((e as Error).message);
    }
    configChanged("plugin", "marketplace added: " + source);
    return sendParsed(reply, OkResponseSchema, { ok: true }, 201);
  });

  app.post("/api/extensions/marketplaces/install", async (request, reply) => {
    const { source } = parseBody(PluginInstallBodySchema, request.body);
    let info: PluginInfo;
    try {
      info = installFromMarketplace(home, source);
    } catch (e) {
      throw badRequest((e as Error).message);
    }
    await reloadMcp();
    configChanged("plugin", "plugin installed from marketplace: " + info.name);
    return sendParsed(reply, PluginViewSchema, pluginView(info), 201);
  });

  // ---- hooks ----

  const writeUserHooks = (mutate: (hooks: unknown[]) => unknown[]): void => {
    const file = ctx.settings.userPath();
    const doc = readJson(file);
    const current = normalizeHookSettings(doc.hooks).hooks;
    doc.hooks = mutate(current);
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, JSON.stringify(doc, null, 2) + "\n", "utf-8");
  };

  app.post("/api/extensions/hooks", async (request, reply) => {
    const body = parseBody(HookCreateBodySchema, request.body);
    if (!(HOOK_EVENTS as readonly string[]).includes(body.event)) {
      throw badRequest("Unknown hook event: " + body.event);
    }
    const type = body.type ?? "command";
    if (type === "http" && !URL.canParse(body.command)) throw badRequest("A web hook needs a full address, such as https://example.com/hook");
    writeUserHooks((hooks) => [
      ...hooks,
      {
        event: body.event,
        ...(body.matcher !== undefined && body.matcher !== "" ? { matcher: body.matcher } : {}),
        ...(type === "command"
          ? { command: body.command, shell: true }
          : type === "http"
            ? { command: "", url: body.command }
            : { command: "", prompt: body.command, ...(type === "agent" ? { agent: true } : {}) }),
        timeout: body.timeout ?? 60,
      },
    ]);
    configChanged("hook", "hook added for " + body.event);
    return sendParsed(reply, OkResponseSchema, { ok: true }, 201);
  });

  app.delete("/api/extensions/hooks/:index", async (request, reply) => {
    const { index } = parseParams(IndexParams, request.params);
    const count = normalizeHookSettings(readJson(ctx.settings.userPath()).hooks).hooks.length;
    if (index >= count) throw notFound("Unknown hook: " + index);
    writeUserHooks((hooks) => hooks.filter((_, i) => i !== index));
    configChanged("hook", "hook removed at index " + index);
    return sendParsed(reply, OkResponseSchema, { ok: true });
  });

  // ---- Claude Code import ----

  app.get("/api/extensions/import/claude", async (_request, reply) => {
    return sendParsed(reply, ClaudeImportPreviewSchema, scanClaudeConfig(home, workspace()));
  });

  app.post("/api/extensions/import/claude", async (request, reply) => {
    const selection = parseBody(ClaudeImportBodySchema, request.body);
    const report = await applyClaudeImport(selection, {
      home,
      workspace: workspace(),
      storeSecret: async (keyId, value) => {
        await ctx.vault.write(keyId, value);
      },
    });
    if (report.mcpServers.length > 0 || report.plugins.length > 0) await reloadMcp();
    configChanged("import", "Claude Code setup imported");
    return sendParsed(reply, ClaudeImportReportSchema, {
      ...report,
      plugins: report.plugins.map((p) => p.name),
    });
  });
}
