/**
 * MCP Client Manager (spec 8 / master §7.4): connects to configured servers
 * (stdio / streamable-http / sse) via @modelcontextprotocol/sdk, keeps honest
 * health optics (connected | error | connecting), auto-reconnects a crashed
 * stdio server exactly once (2 s backoff), refreshes tool lists, and bridges
 * tools/resources/prompts into the harness:
 *   tools    → BuiltinTool with bridged name `mcp__<server>__<tool>`
 *   prompts  → McpPromptCommand for the slash router
 *   resources→ readResource() (permission ask handled by callers)
 */
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";
import { SSEClientTransport } from "@modelcontextprotocol/sdk/client/sse.js";
import { WebSocketClientTransport } from "@modelcontextprotocol/sdk/client/websocket.js";
import { UnauthorizedError } from "@modelcontextprotocol/sdk/client/auth.js";
import { z } from "zod";
import type { BuiltinTool, ToolContext, ToolOut } from "../tools/registry.js";
import { errorOut } from "../tools/registry.js";
import type { McpServerConfig, SecretResolver, StdioServerConfig, HttpClientConfig } from "./config.js";
import { resolveSecretRefs } from "./config.js";
import { validateDraft07 } from "./validate.js";
import { McpOAuthProvider, describeSignInFailure, type OAuthStore } from "./oauth.js";
import type { McpPromptCommand } from "../commands/router.js";

const CLIENT_NAME = "the-vel";
const CLIENT_VERSION = "0.1.0";

export type McpServerStatus = "connected" | "error" | "connecting" | "needs_auth";

export interface BridgedToolInfo {
  server: string;
  originalName: string;
  bridgedName: string;
  description: string;
  inputSchema: unknown;
  readOnlyHint: boolean;
}

export interface McpServerHealth {
  name: string;
  status: McpServerStatus;
  reason?: string;
  /** The service's own sign-in page, while status is needs_auth. */
  authUrl?: string;
  tools: BridgedToolInfo[];
  prompts: Array<{ name: string; description: string }>;
}

interface PendingSignIn {
  provider: McpOAuthProvider;
  transport: StreamableHTTPClientTransport | SSEClientTransport;
}

interface ServerEntry {
  name: string;
  config: McpServerConfig;
  client: Client | null;
  status: McpServerStatus;
  reason?: string;
  pendingSignIn: PendingSignIn | null;
  tools: BridgedToolInfo[];
  prompts: Array<{ name: string; description: string }>;
  /** stdio lifecycle: exactly ONE auto-reconnect (spec 8) */
  reconnectUsed: boolean;
  reconnectTimer: NodeJS.Timeout | null;
  intentionallyClosed: boolean;
}

export interface McpManagerOptions {
  /** `${secret:KEY}` resolution bridge (S10 vault) */
  getSecret?: SecretResolver;
  log?: (level: "warn" | "error", message: string) => void;
  /** Lets remote servers ask the user to sign in. */
  oauth?: { redirectUrl: string; store: OAuthStore };
}

export function sanitizeMcpName(raw: string): string {
  return raw.replace(/[^a-zA-Z0-9_-]/g, "_");
}

export function bridgedToolName(server: string, tool: string): string {
  return "mcp__" + sanitizeMcpName(server) + "__" + sanitizeMcpName(tool);
}

/** Minimal MCP tool shape from tools/list (annotated readOnlyHint honored). */
const ToolListItem = z.object({
  name: z.string(),
  description: z.string().optional(),
  annotations: z.object({ readOnlyHint: z.boolean().optional() }).passthrough().optional(),
});

const ToolContentPart = z.union([
  z.object({ type: z.literal("text"), text: z.string() }).passthrough(),
  z.object({ type: z.literal("image"), data: z.string(), mimeType: z.string() }).passthrough(),
]);

const ToolCallResponse = z.object({
  content: z.array(ToolContentPart).optional(),
  isError: z.boolean().optional(),
}).passthrough();

export class McpManager {
  private readonly entries = new Map<string, ServerEntry>();
  private readonly opts: McpManagerOptions;
  /** first-bridged-name wins (spec 8: collisions warn, first registered wins) */
  private readonly bridgedNames = new Map<string, string>();

  constructor(configs: Record<string, McpServerConfig>, opts: McpManagerOptions = {}) {
    this.opts = opts;
    for (const [name, cfg] of Object.entries(configs)) {
      if (cfg.disabled === true) continue;
      this.entries.set(name, {
        name,
        config: cfg,
        client: null,
        status: "connecting",
        pendingSignIn: null,
        tools: [],
        prompts: [],
        reconnectUsed: false,
        reconnectTimer: null,
        intentionallyClosed: false,
      });
    }
  }

  private log(level: "warn" | "error", message: string): void {
    this.opts.log?.(level, message);
  }

  health(): McpServerHealth[] {
    return [...this.entries.values()].map((e) => ({
      name: e.name,
      status: e.status,
      reason: e.reason,
      ...(e.pendingSignIn?.provider.authUrl != null ? { authUrl: e.pendingSignIn.provider.authUrl } : {}),
      tools: [...e.tools],
      prompts: [...e.prompts],
    }));
  }

  /** Connects + initializes one server and refreshes its tool/prompt lists. */
  async connect(name: string): Promise<void> {
    const entry = this.entries.get(name);
    if (entry === undefined) throw new Error("Unknown MCP server: " + name);
    await this.connectEntry(entry);
  }

  /** Connects every configured (non-disabled) server in parallel. */
  async connectAll(): Promise<void> {
    await Promise.allSettled([...this.entries.values()].map((e) => this.connectEntry(e)));
  }

  private async connectEntry(entry: ServerEntry): Promise<void> {
    // config secrets resolve fresh at connect time (spec 8; never persisted)
    let cfg: McpServerConfig;
    try {
      cfg = await resolveSecretRefs(entry.config, this.opts.getSecret ?? (async () => null));
    } catch (e) {
      entry.status = "error";
      entry.reason = (e as Error).message;
      this.log("error", "mcp " + entry.name + ": " + entry.reason);
      return;
    }
    entry.status = "connecting";
    entry.reason = undefined;
    entry.pendingSignIn = null;
    // A stdio server started with npx can need over 30 s cold, more when several start at once
    // with THE-VEL's agents (all four timed out at 30 s on 2026-11-09, then connected alone).
    const timeoutMs = cfg.timeoutMs ?? (cfg.type === "stdio" ? 120_000 : 30_000);
    // A server given its own Authorization header doesn't need signing in to.
    const hasOwnAuth = cfg.type !== "stdio" && Object.keys(cfg.headers ?? {}).some((h) => h.toLowerCase() === "authorization");
    const oauth = this.opts.oauth;
    const provider = (cfg.type === "streamable-http" || cfg.type === "sse") && oauth !== undefined && !hasOwnAuth
      ? new McpOAuthProvider(entry.name, oauth.redirectUrl, oauth.store)
      : undefined;
    let transport: ReturnType<McpManager["buildTransport"]> | null = null;
    try {
      const client = new Client({ name: CLIENT_NAME, version: CLIENT_VERSION }, { capabilities: {} });
      transport = this.buildTransport(cfg, provider);
      await Promise.race([
        client.connect(transport),
        new Promise<never>((_r, reject) =>
          setTimeout(() => reject(new Error("connect timeout after " + timeoutMs + "ms")), timeoutMs)),
      ]);
      // Only after a successful connect: a failed attempt must not use up the one auto-reconnect.
      client.onclose = () => this.onClientClosed(entry);
      entry.client = client;
      await this.refreshEntry(entry, client);
      entry.status = "connected";
    } catch (e) {
      entry.client = null;
      if (provider?.authUrl != null && (transport instanceof StreamableHTTPClientTransport || transport instanceof SSEClientTransport)) {
        entry.status = "needs_auth";
        entry.reason = "Sign in to connect this server.";
        entry.pendingSignIn = { provider, transport };
        return;
      }
      if (e instanceof UnauthorizedError) {
        entry.status = "needs_auth";
        entry.reason = "This server needs you to sign in.";
        return;
      }
      entry.status = "error";
      entry.reason = describeSignInFailure((e as Error).message);
      this.log("error", "mcp " + entry.name + ": failed to connect — " + entry.reason);
    }
  }

  /**
   * Completes a sign-in with the code the service sent back. `state` must match the
   * one issued for that attempt, so a forged callback can't attach someone else's
   * account. Returns the server's name, or null when no attempt matches.
   */
  async finishSignIn(state: string, code: string): Promise<string | null> {
    for (const entry of this.entries.values()) {
      const pending = entry.pendingSignIn;
      if (pending === null || pending.provider.expectedState !== state) continue;
      entry.pendingSignIn = null;
      await pending.transport.finishAuth(code);
      await this.connectEntry(entry);
      return entry.name;
    }
    return null;
  }

  private buildTransport(cfg: McpServerConfig, authProvider?: McpOAuthProvider): StdioClientTransport | StreamableHTTPClientTransport | SSEClientTransport | WebSocketClientTransport {
    if (cfg.type === "stdio") {
      const stdio = cfg as StdioServerConfig;
      return new StdioClientTransport({
        command: stdio.command,
        args: stdio.args ?? [],
        env: stdio.env,
        cwd: stdio.cwd,
        stderr: "pipe",
      });
    }
    const http = cfg as HttpClientConfig;
    const url = new URL(http.url);
    // A browser-style WebSocket can't send headers, so these servers can't take a token that way.
    if (http.type === "websocket") return new WebSocketClientTransport(url);
    const options = { requestInit: { headers: http.headers }, ...(authProvider !== undefined ? { authProvider } : {}) };
    return http.type === "streamable-http"
      ? new StreamableHTTPClientTransport(url, options)
      : new SSEClientTransport(url, options);
  }

  private async refreshEntry(entry: ServerEntry, client: Client): Promise<void> {
    // tools/list (annotation readOnlyHint honored, default false — spec 8)
    let bridged: BridgedToolInfo[] = [];
    try {
      const res = await client.listTools();
      bridged = (res.tools ?? []).map((raw) => {
        const parsed = ToolListItem.safeParse(raw);
        const name = parsed.success ? parsed.data.name : String((raw as { name?: unknown }).name ?? "unknown");
        const ann = parsed.success ? parsed.data.annotations : undefined;
        return {
          server: entry.name,
          originalName: name,
          bridgedName: bridgedToolName(entry.name, name),
          description: parsed.success && parsed.data.description !== undefined ? parsed.data.description : "",
          inputSchema: (raw as { inputSchema?: unknown }).inputSchema ?? { type: "object", properties: {} },
          readOnlyHint: ann?.readOnlyHint === true,
        };
      });
    } catch (e) {
      this.log("warn", "mcp " + entry.name + ": tools/list failed — " + (e as Error).message);
    }
    // collisions across servers: first-registered wins (spec 8). First, drop
    // this server's own previous registrations so a reconnect can re-claim
    // its tools (first-wins only applies BETWEEN servers).
    for (const [bridged, owner] of this.bridgedNames) {
      if (owner === entry.name) this.bridgedNames.delete(bridged);
    }
    const kept: BridgedToolInfo[] = [];
    for (const t of bridged) {
      if (this.bridgedNames.has(t.bridgedName)) {
        this.log("warn", "mcp " + entry.name + ": tool \"" + t.bridgedName + "\" already bridged by another server; first wins");
        continue;
      }
      this.bridgedNames.set(t.bridgedName, entry.name);
      kept.push(t);
    }
    entry.tools = kept;
    // prompts (surface as slash commands `/mcp__<server>__<prompt>`, spec 7)
    let prompts: Array<{ name: string; description: string }> = [];
    try {
      const res = await client.listPrompts();
      prompts = (res.prompts ?? []).map((p) => ({
        name: "mcp__" + sanitizeMcpName(entry.name) + "__" + sanitizeMcpName(p.name),
        description: p.description ?? "",
      }));
    } catch {
      prompts = []; // prompts capability is optional
    }
    entry.prompts = prompts;
  }

  private onClientClosed(entry: ServerEntry): void {
    if (entry.intentionallyClosed) return;
    entry.client = null;
    if (entry.reconnectUsed || entry.reconnectTimer !== null) {
      entry.status = "error";
      entry.reason = "server closed; the single auto-reconnect was already used — restart manually";
      this.log("error", "mcp " + entry.name + ": " + entry.reason);
      return;
    }
    entry.reconnectUsed = true;
    entry.reconnectTimer = setTimeout(() => {
      entry.reconnectTimer = null;
      void this.connectEntry(entry);
    }, 2_000);
  }

  /** Bridges the connected servers' tools into BuiltinTool objects. */
  bridgedTools(): BuiltinTool[] {
    const out: BuiltinTool[] = [];
    for (const entry of this.entries.values()) {
      if (entry.status !== "connected") continue;
      for (const t of entry.tools) out.push(this.bridgeTool(entry, t));
    }
    return out;
  }

  /** An already-bridged tool by name (permission tests / lookups). */
  toolByName(bridgedName: string): BuiltinTool | undefined {
    return this.bridgedTools().find((t) => t.name === bridgedName);
  }

  private bridgeTool(entry: ServerEntry, info: BridgedToolInfo): BuiltinTool {
    const schema = info.inputSchema;
    const makeOut = (text: string, isError: boolean): ToolOut => ({ text, isError });
    return {
      name: info.bridgedName,
      description: info.description !== "" ? info.description : "MCP tool \"" + info.originalName + "\" on server \"" + entry.name + "\".",
      // readOnlyHint honored; default false (spec 8 permission mapping)
      isReadOnly: info.readOnlyHint,
      parameters: z.record(z.string(), z.unknown()),
      // The server's own schema goes to the model (it was never sent before), loaded on demand.
      inputSchema: schema,
      deferred: true,
      parse(input: unknown) {
        // loose here; the real structural check runs against the server-provided
        // draft-07 schema inside execute() (spec 8 execution flow step 1)
        if (input === null || input === undefined) return { ok: true as const, args: {} };
        if (typeof input !== "object" || Array.isArray(input)) {
          return { ok: false as const, message: "MCP tool arguments must be an object." };
        }
        return { ok: true as const, args: input };
      },
      async execute(input: unknown, _ctx: ToolContext): Promise<ToolOut> {
        void _ctx;
        const gate = validateDraft07(input, schema);
        if (!gate.ok) return errorOut("Invalid input for " + info.bridgedName + ": " + gate.message);
        const client = entry.client;
        if (client === null) {
          return errorOut("MCP server \"" + entry.name + "\" is not connected (status: " + entry.status + ").");
        }
        try {
          const res = await client.callTool(
            { name: info.originalName, arguments: (input ?? {}) as Record<string, unknown> },
            undefined,
            { timeout: entry.config.timeoutMs ?? 120_000 },
          );
          const parsedRes = ToolCallResponse.safeParse(res);
          if (!parsedRes.success) return errorOut("MCP server returned an unexpected response shape.");
          const r = parsedRes.data;
          let text = "";
          let image: ToolOut["image"];
          for (const part of (r.content ?? []) as Array<{ type: string; text?: string; data?: string; mimeType?: string }>) {
            if (part.type === "text" && typeof part.text === "string") {
              text += (text.length > 0 ? "\n" : "") + part.text;
            } else if (part.type === "image" && typeof part.data === "string") {
              const mt = typeof part.mimeType === "string" && ["image/png", "image/jpeg", "image/webp"].includes(part.mimeType)
                ? part.mimeType
                : "image/png";
              image = { mediaType: mt as "image/png" | "image/jpeg" | "image/webp", data64: part.data };
            }
          }
          if (r.isError === true) {
            return errorOut("MCP tool reported an error: " + (text !== "" ? text : "no content returned"));
          }
          if (text === "" && image === undefined) {
            return errorOut("MCP tool returned no content.");
          }
          const out = makeOut(text, false);
          out.image = image;
          return out;
        } catch (e) {
          // server shutdown mid-call → structured error; auto-reconnect fires
          // only on process exit (onclose), not per-call failure (spec 8)
          return errorOut("MCP call failed: " + (e as Error).message);
        }
      },
    };
  }

  /** MCP prompts as slash commands (spec 7 prompts row). */
  promptCommands(): McpPromptCommand[] {
    return [...this.entries.values()].flatMap((e) =>
      e.prompts.map((p) => ({
        id: p.name,
        server: e.name,
        prompt: p.name.replace("mcp__" + sanitizeMcpName(e.name) + "__", ""),
        description: p.description,
      })));
  }

  /**
   * Fetches an MCP prompt's text from its server. The user's words after the command
   * fill the prompt's first argument; the server decides what the prompt says.
   */
  async expandPrompt(server: string, prompt: string, args: string): Promise<string> {
    const entry = this.entries.get(server);
    if (entry === undefined || entry.client === null) throw new Error("MCP server \"" + server + "\" is not connected.");
    const listed = await entry.client.listPrompts();
    const match = (listed.prompts ?? []).find((p) => sanitizeMcpName(p.name) === prompt);
    if (match === undefined) throw new Error("Unknown MCP prompt: " + prompt);
    const first = match.arguments?.[0]?.name;
    const res = await entry.client.getPrompt({ name: match.name, arguments: first !== undefined && args.trim() !== "" ? { [first]: args.trim() } : {} });
    return (res.messages ?? [])
      .flatMap((m) => (m.content.type === "text" ? [m.content.text] : []))
      .join("\n\n");
  }

  /** Reads an MCP resource; callers enforce the permission ask (`@mcp:` scheme). */
  async readResource(server: string, uri: string): Promise<{ text: string; mimeType?: string }> {
    const entry = this.entries.get(server);
    if (entry === undefined || entry.client === null) throw new Error("MCP server \"" + server + "\" is not connected.");
    const res = await entry.client.readResource({ uri });
    const first = (res.contents ?? [])[0];
    if (first === undefined) throw new Error("resource has no contents: " + uri);
    if ("text" in first) return { text: first.text, mimeType: first.mimeType };
    return { text: "[binary resource " + first.mimeType + " (" + (first.blob?.length ?? 0) + " b64 chars)]", mimeType: first.mimeType };
  }

  async shutdown(): Promise<void> {
    const closing: Array<Promise<unknown>> = [];
    for (const entry of this.entries.values()) {
      entry.intentionallyClosed = true;
      if (entry.reconnectTimer !== null) {
        clearTimeout(entry.reconnectTimer);
        entry.reconnectTimer = null;
      }
      if (entry.client !== null) {
        closing.push(entry.client.close().catch(() => undefined));
        entry.client = null;
      }
    }
    await Promise.allSettled(closing);
  }
}
