#!/usr/bin/env node
/**
 * CLI entry point (`npm start --workspace @harness-studio/server`).
 *
 * Usage:
 *   harness-server [workspace] [--host=127.0.0.1] [--port=4747]
 *                  [--ui-dir=packages/web/dist] [--open]
 *                  [--auth-token=...] [--db=...] [--vault-passphrase=...]
 *                  [--data-dir=...] [--allow-origin=https://...]...
 *
 * Binding a non-loopback host without `--auth-token` is refused by the auth
 * guard (spec 15 Â§S7).
 */
import process from "node:process";
import os from "node:os";
import path from "node:path";
import { spawn } from "node:child_process";
import { fileURLToPath } from "node:url";
import { BIND_HOST, DEFAULT_PORT, VERSION } from "@harness-studio/shared";
import { copyInstallSkills, ensureGlobalHome } from "@harness-studio/harness";
import { buildApp } from "./app.js";
import { connectMcpApp, MCP_APPS, mcpAppConnected } from "./agents.js";
import { bridgeEntry, prepareAgents } from "./routes/router.js";
import { closeWarmAcp } from "./acp.js";
import { closeAllBrains, keepAgentsReady } from "./router/acp-brain.js";
import { initialWorkspace, rememberWorkspace } from "./workspace-state.js";

interface CliOptions {
  workspace: string;
  host: string;
  port: number;
  authToken?: string;
  dbPath?: string;
  dataDir?: string;
  vaultPassphrase?: string;
  allowedOrigins: string[];
  uiDir?: string;
  open: boolean;
}

function parseArgs(argv: string[]): CliOptions {
  const options: CliOptions = {
    workspace: process.cwd(),
    host: BIND_HOST,
    port: DEFAULT_PORT,
    allowedOrigins: [],
    open: false,
  };
  const positional: string[] = [];

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === undefined) continue;
    if (!arg.startsWith("--")) {
      positional.push(arg);
      continue;
    }
    const eq = arg.indexOf("=");
    const key = eq >= 0 ? arg.slice(2, eq) : arg.slice(2);
    if (key === "help") {
      printHelp();
      process.exit(0);
    }
    if (key === "open" || key === "no-open") {
      options.open = key === "open" && arg.slice(key.length + 2) !== "=false";
      continue;
    }
    const value = eq >= 0 ? arg.slice(eq + 1) : argv[i + 1];
    if (eq < 0 && value !== undefined && !value.startsWith("--")) i += 1;

    switch (key) {
      case "host":
        if (value !== undefined) options.host = value;
        break;
      case "port": {
        const port = Number.parseInt(value ?? "", 10);
        if (!Number.isInteger(port) || port < 0 || port > 65535) {
          throw new Error(`Invalid --port: ${value ?? "(missing)"}`);
        }
        options.port = port;
        break;
      }
      case "ui-dir":
        if (value !== undefined) options.uiDir = path.resolve(value);
        break;
      case "auth-token":
        if (value !== undefined) options.authToken = value;
        break;
      case "db":
        if (value !== undefined) options.dbPath = path.resolve(value);
        break;
      case "data-dir":
        if (value !== undefined) options.dataDir = path.resolve(value);
        break;
      case "vault-passphrase":
        if (value !== undefined) options.vaultPassphrase = value;
        break;
      case "allow-origin":
        if (value !== undefined) options.allowedOrigins.push(value);
        break;
      default:
        throw new Error(`Unknown option: --${key}`);
    }
  }

  const workspace = positional[0];
  if (workspace !== undefined) options.workspace = path.resolve(workspace);
  return options;
}

function printHelp(): void {
  console.log(`THE-VEL server ${VERSION}

Usage: harness-server [workspace] [options]

Options:
  --host=<addr>              Bind address (default ${BIND_HOST})
  --port=<n>                 Port (default ${DEFAULT_PORT})
  --ui-dir=<dir>             Serve the built UI (SPA) from this directory
  --open                     Open the UI in the default browser
  --no-open                  Do not open a browser (also HARNESS_NO_OPEN=1)
  --auth-token=<token>       Bearer token; required for non-loopback hosts
  --db=<file>                SQLite database path
  --data-dir=<dir>           App data directory (vault, database)
  --vault-passphrase=<pass>  Encrypted-file vault passphrase
  --allow-origin=<origin>    Extra allowed CORS origin (repeatable)
  --help                     Show this message`);
}

/** Launches the default browser; failures are warnings, never fatal. */
function openBrowser(url: string): void {
  if (process.env.HARNESS_NO_OPEN === "1") return;
  try {
    // On Windows the URL goes straight to the default browser: `cmd /c start` flashed a console window.
    const [command, args] =
      process.platform === "win32"
        ? ["rundll32.exe", ["url.dll,FileProtocolHandler", url]]
        : process.platform === "darwin"
          ? ["open", [url]]
          : ["xdg-open", [url]];
    const child = spawn(command, args, { detached: true, stdio: "ignore", windowsHide: true });
    child.on("error", (error: Error) => {
      console.warn(`could not open a browser: ${error.message}`);
    });
    child.unref();
  } catch (error) {
    console.warn(`could not open a browser: ${(error as Error).message}`);
  }
}

async function main(): Promise<void> {
  const options = parseArgs(process.argv.slice(2));
  // Named on the command line, it stands. Otherwise reopen where the user was working.
  if (!process.argv.slice(2).some((arg, i, all) => !arg.startsWith("--") && !/^--(?:host|port|ui-dir|auth-token|db|data-dir|vault-passphrase|allow-origin)$/.test(all[i - 1] ?? ""))) {
    options.workspace = initialWorkspace(process.cwd(), os.homedir());
  }
  if (options.vaultPassphrase !== undefined) {
    process.env.HARNESS_VAULT_PASSPHRASE = options.vaultPassphrase;
  }
  if (options.dataDir !== undefined) {
    process.env.HARNESS_DATA_DIR = options.dataDir;
  }

  // From this file's own location, never the current folder: a project can't pose as the install.
  const installRoot = fileURLToPath(new URL("../../../", import.meta.url));
  const globalHome = ensureGlobalHome({ installRoot });
  if (globalHome.copiedData) console.log("Copied your sessions and key index to " + globalHome.paths.data);
  if (globalHome.copiedSettings.length > 0) {
    console.log("Now available in every folder: " + globalHome.copiedSettings.join(", "));
  }
  void copyInstallSkills({ installRoot }).catch((error: unknown) => {
    console.warn("Could not copy skills to the global folder: " + (error as Error).message);
  });

  const { app, ctx } = buildApp({
    workspaceRoot: options.workspace,
    host: options.host,
    port: options.port,
    version: VERSION,
    allowedOrigins: options.allowedOrigins,
    ...(options.authToken !== undefined ? { authToken: options.authToken } : {}),
    ...(options.dbPath !== undefined ? { dbPath: options.dbPath } : {}),
    ...(options.dataDir !== undefined ? { dataDir: options.dataDir } : {}),
    ...(options.uiDir !== undefined ? { uiDir: options.uiDir } : {}),
    logger: false,
  });

  if (!ctx.workspace.path) throw new Error("No workspace resolved");
  rememberWorkspace(ctx.userHome, ctx.workspace.path);
  await app.listen({ host: options.host, port: options.port });
  const browserHost = options.host === "0.0.0.0" || options.host === "::" ? "127.0.0.1" : options.host;
  const url = `http://${browserHost.includes(":") ? `[${browserHost}]` : browserHost}:${options.port}`;
  console.log(
    `THE-VEL server ${VERSION} listening on ${url} (workspace: ${ctx.workspace.path})`,
  );
  if (options.uiDir !== undefined) {
    console.log(`UI: ${url}/  (serving ${options.uiDir})`);
  }
  if (!ctx.trust.isAllowed(ctx.workspace.path)) {
    console.log("This folder's hooks, MCP servers and providers stay off until you trust it in the app.");
  }
  // In the background: a slow server must not hold up the UI.
  void ctx.mcp.connectAll().catch((error: unknown) => {
    console.warn(`MCP connect failed: ${(error as Error).message}`);
  });
  ctx.scheduler.start();
  // New coding agents join the Universal Router without the user having to scan.
  if (process.env.HARNESS_NO_SCAN !== "1") {
    // Every agent is found, its models listed and its ACP session started before the first
    // prompt; the router waits for it. Then the lists are read again every 15 minutes.
    let step = "starting";
    const ready = prepareAgents(ctx, (s) => {
      step = s;
      console.log("THE-VEL: " + s + "…");
    }).catch((e: unknown) => console.warn("Preparing agents failed: " + (e as Error).message));
    ctx.router.setPreparation(ready.then(() => undefined), () => step);
    void ready.then(() => {
      console.log("THE-VEL: agents ready.");
      ctx.modelPool.watch();
      // Then THE-VEL connects every CLI agent itself: from each one's --help it finds a way to use
      // it as a model and tries it once; kept until the agent's version changes. Every 30 minutes
      // agents that were busy, not signed in or new are tried again.
      const connect = () => {
        const versions = new Map(ctx.modelPool.view().agents.map((a) => [a.agentId, a.version]));
        void import("./routes/router.js").then(({ scannedAgents }) =>
          ctx.connections.connectAll(scannedAgents().map((a) => ({ id: a.id, name: a.name, ready: a.ready, version: versions.get(a.id) ?? "?" }))),
        ).then(() => {
          console.log("THE-VEL: CLI connections: " + ctx.connections.view().map((c) => c.name + " " + c.state).join(", "));
          // Every agent connected over ACP gets a live session ready now, kept ready while THE-VEL runs.
          const live = ctx.connections.view().filter((c) => c.state === "connected" && c.transport === "CLI-ACP").map((c) => c.agentId);
          if (live.length > 0) {
            keepAgentsReady(live, ctx.workspace.path);
            console.log("THE-VEL: live sessions ready for " + live.join(", "));
          }
        });
      };
      connect();
      setInterval(connect, 30 * 60_000).unref();
    });
    // Agents that can only work as MCP workers (Freebuff) get THE-VEL in their MCP settings,
    // merged in with a backup of the file, so they can pull tasks as soon as they are opened.
    for (const m of MCP_APPS.filter((a) => a.present !== undefined && a.present() && !mcpAppConnected(a))) {
      try {
        console.log("THE-VEL added itself to " + m.name + "'s MCP settings: " + connectMcpApp(m, bridgeEntry(options.port)));
      } catch (e) {
        console.warn("Couldn't add THE-VEL to " + m.name + ": " + (e as Error).message);
      }
    }
  }
  if (options.open) openBrowser(`http://localhost:${options.port}`);

  let closing = false;
  const shutdown = (signal: string): void => {
    if (closing) return;
    closing = true;
    console.log(`\n${signal} received, shutting down`);
    void closeWarmAcp()
      .catch(() => undefined)
      .then(() => closeAllBrains())
      .catch(() => undefined)
      .then(() => app.close())
      .then(() => process.exit(0))
      .catch((e: unknown) => {
        console.error(`shutdown failed: ${(e as Error).message}`);
        process.exit(1);
      });
  };
  // A background job (model tests, agent connections, MCP) that fails must never stop THE-VEL.
  process.on("unhandledRejection", (reason) => console.warn("THE-VEL: a background task failed: " + (reason instanceof Error ? reason.stack ?? reason.message : String(reason))));
  process.on("uncaughtException", (error) => console.warn("THE-VEL: an unexpected error was caught: " + (error.stack ?? error.message)));
  process.on("SIGINT", () => shutdown("SIGINT"));
  process.on("SIGTERM", () => shutdown("SIGTERM"));
  // Closing the terminal window on Windows.
  process.on("SIGHUP", () => shutdown("SIGHUP"));
}

main().catch((error: unknown) => {
  console.error(`THE-VEL server failed to start: ${(error as Error).message}`);
  process.exit(1);
});
