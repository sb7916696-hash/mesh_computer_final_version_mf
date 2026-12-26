#!/usr/bin/env node
/**
 * THE-VEL as an MCP server for desktop apps, over stdio. Add it to Claude Desktop's
 * `claude_desktop_config.json` or Antigravity's `mcp_config.json`:
 *
 *   "the-vel": { "command": "node", "args": ["<THE-VEL>/packages/server/dist/mcp-bridge.js", "--port", "4747"] }
 *
 * Then tell the app's model to work on THE-VEL's tasks. Every tool call is forwarded to the
 * THE-VEL app running on this machine, which must be open.
 */
import readline from "node:readline";

const portArg = process.argv.indexOf("--port");
const PORT = portArg > 0 ? Number(process.argv[portArg + 1]) : Number(process.env.HARNESS_PORT ?? 4747);
const BASE = "http://127.0.0.1:" + PORT;

const TOOLS = [
  {
    name: "harness_get_next_task",
    description: "Ask THE-VEL for the next task for this app. Waits up to 25 seconds for one. Do the task in full, then send the result with harness_submit_output, then ask again. Messages from other apps come with it.",
    inputSchema: { type: "object", properties: { app_name: { type: "string", description: "This app's name, such as Claude Desktop or Antigravity" } }, required: ["app_name"] },
  },
  {
    name: "harness_submit_output",
    description: "Send THE-VEL the result of the task you took. Set limit_reached to true if you ran out of credit or hit a usage limit, so THE-VEL gives the task to another model.",
    inputSchema: {
      type: "object",
      properties: {
        app_name: { type: "string" },
        task_id: { type: "string", description: "The id harness_get_next_task gave you" },
        sub_model: { type: "string", description: "The model you used, as the app names it" },
        thinking_level: { type: "string", description: "low, medium or high, if the app has such a setting" },
        output: { type: "string", description: "Your full answer or report" },
        limit_reached: { type: "boolean" },
      },
      required: ["app_name", "output"],
    },
  },
  {
    name: "harness_register_app_models",
    description: "Tell THE-VEL which models and thinking levels this app offers, so it can show them.",
    inputSchema: {
      type: "object",
      properties: { app_name: { type: "string" }, sub_models: { type: "array", items: { type: "string" } }, thinking_levels: { type: "array", items: { type: "string" } } },
      required: ["app_name", "sub_models"],
    },
  },
  {
    name: "harness_peer_message",
    description: "Leave a message for another app working on the same project; it gets it with its next task. Use \"*\" as to_app for everyone.",
    inputSchema: {
      type: "object",
      properties: { from_app: { type: "string" }, to_app: { type: "string" }, content: { type: "string" } },
      required: ["from_app", "to_app", "content"],
    },
  },
];

const ROUTES: Record<string, string> = {
  harness_get_next_task: "/api/bridge/next",
  harness_submit_output: "/api/bridge/submit",
  harness_register_app_models: "/api/bridge/register",
  harness_peer_message: "/api/bridge/message",
};

async function callTool(name: string, args: Record<string, unknown>): Promise<string> {
  const route = ROUTES[name];
  if (route === undefined) throw new Error("Unknown tool: " + name);
  let res: Response;
  try {
    res = await fetch(BASE + route, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(args) });
  } catch {
    return "THE-VEL isn't running on port " + PORT + ". Start it with npm start, then try again.";
  }
  const body = (await res.json()) as { text?: string; error?: { message?: string } };
  if (!res.ok) return "THE-VEL refused: " + (body.error?.message ?? "HTTP " + res.status);
  return body.text ?? JSON.stringify(body);
}

const send = (message: unknown): void => {
  process.stdout.write(JSON.stringify(message) + "\n");
};

readline.createInterface({ input: process.stdin }).on("line", (line) => {
  let message: { id?: number | string; method?: string; params?: { protocolVersion?: string; name?: string; arguments?: Record<string, unknown> } };
  try {
    message = JSON.parse(line) as typeof message;
  } catch {
    return;
  }
  const { id, method, params } = message;
  if (id === undefined) return;
  const reply = (result: unknown): void => send({ jsonrpc: "2.0", id, result });
  if (method === "initialize") {
    reply({ protocolVersion: params?.protocolVersion ?? "2025-06-18", capabilities: { tools: {} }, serverInfo: { name: "the-vel", version: "0.1.0" } });
  } else if (method === "tools/list") {
    reply({ tools: TOOLS });
  } else if (method === "tools/call") {
    callTool(params?.name ?? "", params?.arguments ?? {})
      .then((text) => reply({ content: [{ type: "text", text }] }))
      .catch((error: unknown) => reply({ content: [{ type: "text", text: (error as Error).message }], isError: true }));
  } else if (method === "ping") {
    reply({});
  } else {
    send({ jsonrpc: "2.0", id, error: { code: -32601, message: "Method not found: " + method } });
  }
});
