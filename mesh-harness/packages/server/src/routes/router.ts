/**
 * Settings → Universal Router: the router (what each level would pick, recent decisions,
 * resting models), the CLI agents on this computer and how each is reached, their models, the
 * thinking level and benchmark file, and the endpoints THE-VEL's MCP bridge calls for agents
 * that work as MCP workers.
 */
import path from "node:path";
import { fileURLToPath } from "node:url";
import type { FastifyInstance } from "fastify";
import { z } from "zod";
import { CliRouterViewSchema, ModelPoolViewSchema, OkResponseSchema, RouterPutBodySchema, RouterViewSchema, type RouterView } from "@harness-studio/shared";
import type { ServerContext } from "../context.js";
import { connectMcpApp, MCP_APPS, mcpAppConnected, mcpAppPresent, type FoundCliAgent } from "../agents.js";
import { APP_REGISTRY, lastAgents, scanDesktopApps, testCliAgent, testLocalHttp, type DiscoveredApp, type Handshake } from "../desktop-scan.js";
import { badRequest, notFound, parseBody, parseParams, sendParsed } from "../errors.js";

/** Proof from this session's connection tests, by app or agent id. */
const handshakes = new Map<string, Handshake>();
/** Executables or folders the user pointed the scan at, kept for this run of THE-VEL. */
const addedPaths: string[] = [];
const testing = new Set<string>();
/** The CLI agents the last scan found. */
export function scannedAgents(): FoundCliAgent[] {
  return scan.agents;
}

const scan = { running: false, step: "Not scanned yet", done: 0, total: 0, finishedAt: null as number | null, apps: [] as DiscoveredApp[], agents: [] as FoundCliAgent[] };

/** Finds the CLI agents on this machine and how each can be reached. Runs at start and when asked. */
let scanning: Promise<void> = Promise.resolve();
export function startScan(_ctx: Omit<ServerContext, "app">): Promise<void> {
  if (scan.running) return scanning;
  scan.running = true;
  scanning = (async () => {
    try {
      scan.apps = await scanDesktopApps((p) => {
        scan.step = p.step;
        scan.done = p.done;
        scan.total = p.total + 1;
      }, { handshakes, extraPaths: addedPaths });
      scan.agents = lastAgents;
      scan.step = "Done";
    } catch (error) {
      scan.step = "Scan failed: " + (error as Error).message;
    } finally {
      scan.done = scan.total;
      scan.running = false;
      scan.finishedAt = Date.now();
    }
  })();
  return scanning;
}

/**
 * Gets every agent on this device ready before the first prompt: finds them, lists their
 * models, and starts a session for each agent that speaks ACP (which can take minutes), so the
 * first prompt doesn't pay for it. Tests of each quota group then go on in the background.
 */
export async function prepareAgents(ctx: Omit<ServerContext, "app">, onStep: (step: string) => void): Promise<void> {
  onStep("finding the CLI agents");
  await startScan(ctx);
  onStep("listing each agent's models");
  ctx.modelPool.setBudget({});
  await ctx.modelPool.refresh().catch(() => undefined);
  // No session is started here for every ACP agent: a signed-out or broken agent's session was
  // left running for nothing. Live sessions are kept only for agents the connection test proved
  // (keepAgentsReady, after the connections).
}

function view(ctx: ServerContext): RouterView {
  return {
    thinking: ctx.routerSettings.thinking,
    harnessOwnedWrites: ctx.routerSettings.harnessOwnedWrites,
    directAccess: ctx.routerSettings.directAccess,
    scan: {
      ...scan,
      apps: scan.apps.map((app) => ({ ...app, testing: testing.has(app.cli?.id ?? app.id), bridge: (ctx.bridge.lastSeen.get(app.id) ?? 0) > Date.now() - 90_000 })),
      agents: scan.agents.map((a) => ({ ...a, inRouter: a.ready })),
      mcpApps: MCP_APPS.map((m) => ({ id: m.id, name: m.name, file: m.file(), present: mcpAppPresent(m), connected: mcpAppConnected(m) })),
      added: [],
      registrySize: APP_REGISTRY.length,
    },
  };
}

const NextBody = z.object({ app_name: z.string().min(1).max(80), wait_seconds: z.number().min(0).max(25).optional() });
const SubmitBody = z.object({
  app_name: z.string().min(1).max(80),
  task_id: z.string().optional(),
  sub_model: z.string().max(120).optional(),
  thinking_level: z.string().max(40).optional(),
  output: z.string().max(400_000),
  limit_reached: z.boolean().optional(),
});
const RegisterBody = z.object({ app_name: z.string().min(1).max(80), sub_models: z.array(z.string().max(120)).max(20), thinking_levels: z.array(z.string().max(40)).max(10).optional() });
const MessageBody = z.object({ from_app: z.string().min(1).max(80), to_app: z.string().min(1).max(80), content: z.string().min(1).max(8000) });
const TextSchema = z.object({ text: z.string() });

/** An MCP worker names itself ("Freebuff"); it is known by its MCP app id where it has one. */
function appIdFor(name: string): string {
  const norm = (s: string) => s.toLowerCase().replace(/[^a-z0-9]/g, "");
  const wanted = norm(name);
  return MCP_APPS.find((m) => norm(m.id) === wanted || norm(m.name) === wanted || wanted.includes(norm(m.name)))?.id ?? wanted;
}

/** The bridge's own entry point, next to this file once built. */
function bridgeScript(): string {
  return path.join(path.dirname(fileURLToPath(import.meta.url)), "..", "mcp-bridge.js");
}

export function bridgeEntry(port: number): { command: string; args: string[] } {
  return { command: process.execPath, args: [bridgeScript(), "--port", String(port)] };
}

export function registerRouterRoutes(app: FastifyInstance, ctx: ServerContext): void {
  app.get("/api/router", async (_request, reply) => sendParsed(reply, RouterViewSchema, view(ctx)));

  // The prompt bar's thinking level, for every model that has one.
  app.put("/api/router", async (request, reply) => {
    const body = parseBody(RouterPutBodySchema, request.body);
    if (body.thinking !== undefined) ctx.routerSettings.setThinking(body.thinking);
    if (body.harnessOwnedWrites !== undefined) ctx.routerSettings.setHarnessOwnedWrites(body.harnessOwnedWrites);
    if (body.directAccess !== undefined) ctx.routerSettings.setDirectAccess(body.directAccess.agentId, body.directAccess.allowed);
    return sendParsed(reply, RouterViewSchema, view(ctx));
  });

  // The user's benchmark file, picked from disk in the tab. Each entry needs its source and date.
  app.post("/api/router/benchmarks", async (request, reply) => {
    try {
      const file = ctx.routerSettings.importBenchmarks(request.body);
      return sendParsed(reply, TextSchema, { text: "Imported " + file.entries.length + " benchmark entries." });
    } catch (e) {
      throw badRequest((e as Error).message);
    }
  });

  app.delete("/api/router/profiles", async (_request, reply) => {
    ctx.routerSettings.profiles.reset();
    return sendParsed(reply, RouterViewSchema, view(ctx));
  });

  // ---- the scan: every CLI agent here, and how it can be reached ----
  app.post("/api/router/scan", async (_request, reply) => {
    startScan(ctx);
    return sendParsed(reply, OkResponseSchema, { ok: true });
  });

  // Proves an agent answers: a one-line prompt through its own login, or a ping to a local server.
  app.post("/api/router/scan/test/:id", async (request, reply) => {
    const { id } = parseParams(z.object({ id: z.string().min(1).max(80) }), request.params);
    const found = scan.apps.find((a) => a.id === id);
    if (found === undefined) throw notFound("Not in the last scan: " + id);
    const agentId = found.cli?.id;
    const key = agentId ?? id;
    if (testing.has(key)) return sendParsed(reply, OkResponseSchema, { ok: true });
    testing.add(key);
    void (agentId !== undefined ? testCliAgent(agentId) : testLocalHttp(id))
      .then((shake) => {
        handshakes.set(key, shake);
        startScan(ctx);
      })
      .finally(() => testing.delete(key));
    return sendParsed(reply, OkResponseSchema, { ok: true });
  });

  app.post("/api/router/scan/add", async (request, reply) => {
    const { path: file } = parseBody(z.object({ path: z.string().min(2).max(500) }), request.body);
    const fs = await import("node:fs");
    if (!fs.existsSync(file)) throw badRequest("Nothing at " + file);
    if (!addedPaths.includes(file)) addedPaths.push(file);
    startScan(ctx);
    return sendParsed(reply, OkResponseSchema, { ok: true });
  });

  // ---- the models each agent brings ----
  const poolView = () => {
    const v = ctx.modelPool.view();
    return { ...v, agents: v.agents.map((a) => ({ ...a, minutesLeft: ctx.modelPool.minutesLeft(a.agentId) })) };
  };
  app.get("/api/router/pool", async (_request, reply) => sendParsed(reply, ModelPoolViewSchema, poolView()));
  app.post("/api/router/pool/refresh", async (_request, reply) => {
    void ctx.modelPool.refresh().catch(() => undefined);
    return sendParsed(reply, OkResponseSchema, { ok: true });
  });
  app.post("/api/router/pool/test", async (request, reply) => {
    const { key } = parseBody(z.object({ key: z.string().min(3).max(300) }), request.body);
    void ctx.modelPool.test(key, { force: true }).catch(() => undefined);
    return sendParsed(reply, OkResponseSchema, { ok: true });
  });
  // The user's OK to test, and then use, an agent's paid models. Testing them costs money.
  app.post("/api/router/pool/paid", async (request, reply) => {
    const { agentId, allow } = parseBody(z.object({ agentId: z.string().min(1).max(80), allow: z.boolean() }), request.body);
    if (allow) void ctx.modelPool.checkPaid(agentId).catch(() => undefined);
    else ctx.modelPool.allowPaid(agentId, false);
    return sendParsed(reply, OkResponseSchema, { ok: true });
  });
  // What the router may spend: paid models, local-only, token limits per task and per day. Paid use is off until turned on here.
  const LimitsBody = z.object({ allowPaid: z.boolean().optional(), localOnly: z.boolean().optional(), maxTokensPerTask: z.number().int().min(0).max(1_000_000_000).nullable().optional(), maxTokensPerDay: z.number().int().min(0).max(10_000_000_000).nullable().optional() });
  const limitsView = () => {
    const midnight = new Date();
    midnight.setHours(0, 0, 0, 0);
    return { limits: ctx.routerSettings.limits, usedToday: ctx.store.sumTokensSince(midnight.getTime()) };
  };
  app.get("/api/router/limits", async (_request, reply) => reply.send(limitsView()));
  app.put("/api/router/limits", async (request, reply) => {
    const body = parseBody(LimitsBody, request.body);
    ctx.routerSettings.setLimits({ ...body, ...(body.maxTokensPerTask === 0 ? { maxTokensPerTask: null } : {}), ...(body.maxTokensPerDay === 0 ? { maxTokensPerDay: null } : {}) } as never);
    return reply.send(limitsView());
  });
  app.put("/api/router/pool/settings", async (request, reply) => {
    const body = parseBody(z.object({ probesPerAgentPerDay: z.number().int().min(0).max(50).optional(), autoVerify: z.boolean().optional() }), request.body);
    ctx.modelPool.setBudget({ ...body, ...(body.autoVerify !== undefined ? { autoVerifyChosen: true } : {}) });
    return sendParsed(reply, ModelPoolViewSchema, poolView());
  });
  app.put("/api/router/pool/window", async (request, reply) => {
    const { agentId, minutes } = parseBody(z.object({ agentId: z.string().min(1).max(80), minutes: z.number().int().min(0).max(1440) }), request.body);
    ctx.modelPool.setWindow(agentId, minutes);
    return sendParsed(reply, ModelPoolViewSchema, poolView());
  });

  // ---- the router ----
  // What each level would pick now: direct models first, then CLI models THE-VEL drives.
  const routerView = async () => {
    const levels = ["easy", "medium", "hard"] as const;
    const ranked = await Promise.all(levels.map((level) => ctx.modelRouter.rank(level)));
    const preview = Object.fromEntries(levels.map((level, i) => [level, ranked[i]!.slice(0, 5).map((c) => ({ key: c.key, label: c.label, score: Math.round(c.score), why: c.why }))]));
    const connections = ctx.connections.view().map((c) => ({ ...c, way: c.way?.id ?? null }));
    return { lastKey: ctx.router.lastKey, preparing: ctx.router.preparationStep(), cooldowns: ctx.router.resting(), decisions: [...ctx.router.decisions].reverse().slice(0, 20), preview, connections };
  };
  app.get("/api/router/cli", async (_request, reply) => sendParsed(reply, CliRouterViewSchema, await routerView()));
  // Try every agent's ways again now (after signing in, or an update).
  app.post("/api/router/connections/retry", async (_request, reply) => {
    const versions = new Map(ctx.modelPool.view().agents.map((a) => [a.agentId, a.version]));
    void ctx.connections.connectAll(scan.agents.map((a) => ({ id: a.id, name: a.name, ready: a.ready, version: versions.get(a.id) ?? "?" })), { force: true });
    return reply.code(202).send({ ok: true });
  });
  app.post("/api/router/cli/cooldown/clear", async (request, reply) => {
    const { key } = parseBody(z.object({ key: z.string().min(3).max(300) }), request.body);
    ctx.router.wake(key);
    return sendParsed(reply, CliRouterViewSchema, await routerView());
  });

  // ---- the MCP bridge: agents that work as MCP workers pull tasks and hand back results ----
  app.post("/api/bridge/connect-all", async (_request, reply) => {
    const done: string[] = [];
    const failed: string[] = [];
    for (const m of MCP_APPS.filter(mcpAppPresent)) {
      try {
        connectMcpApp(m, bridgeEntry(ctx.config.port));
        done.push(m.name);
      } catch (e) {
        failed.push(m.name + ": " + (e as Error).message);
      }
    }
    const text = (done.length > 0 ? "Added THE-VEL to " + done.join(", ") + "." : "No MCP apps found to add THE-VEL to.") + (failed.length > 0 ? " Couldn't change: " + failed.join("; ") : "");
    return sendParsed(reply, TextSchema, { text });
  });

  app.post("/api/bridge/next", async (request, reply) => {
    const body = parseBody(NextBody, request.body);
    const { task, messages } = await ctx.bridge.next(appIdFor(body.app_name), (body.wait_seconds ?? 25) * 1000);
    const notes = messages.length === 0 ? "" : "\n\nMessages from other agents:\n" + messages.slice(-10).map((m) => "- " + m.from + ": " + m.content).join("\n");
    const text = task === null
      ? "No task for " + body.app_name + " right now. Ask again in a moment." + notes
      : "Task " + task.id + "\n\n" + (task.context !== "" ? task.context + "\n\n---\n\n" : "") + task.prompt + "\n\n---\nWhen done, call harness_submit_output with task_id \"" + task.id + "\"." + notes;
    return sendParsed(reply, TextSchema, { text });
  });

  app.post("/api/bridge/submit", async (request, reply) => {
    const body = parseBody(SubmitBody, request.body);
    const task = ctx.bridge.submit(appIdFor(body.app_name), body.task_id, body.output, body.limit_reached === true, body.sub_model, body.thinking_level);
    if (task === null) throw badRequest("No open task to submit to. Call harness_get_next_task first.");
    return sendParsed(reply, TextSchema, { text: body.limit_reached === true ? "Noted: THE-VEL gives this task to the next model." : "Thanks, THE-VEL has your result for " + task.id + "." });
  });

  app.post("/api/bridge/register", async (request, reply) => {
    const body = parseBody(RegisterBody, request.body);
    ctx.bridge.register(appIdFor(body.app_name), body.sub_models, body.thinking_levels ?? []);
    return sendParsed(reply, TextSchema, { text: "THE-VEL noted " + body.sub_models.length + " models for " + body.app_name + "." });
  });

  app.post("/api/bridge/message", async (request, reply) => {
    const body = parseBody(MessageBody, request.body);
    ctx.bridge.message(body.from_app, body.to_app === "*" ? "*" : appIdFor(body.to_app), body.content);
    return sendParsed(reply, TextSchema, { text: "Message left for " + body.to_app + "." });
  });

  app.get("/api/bridge/config", async (_request, reply) => {
    return sendParsed(reply, TextSchema, { text: JSON.stringify({ mcpServers: { "the-vel": bridgeEntry(ctx.config.port) } }, null, 2) });
  });
}
