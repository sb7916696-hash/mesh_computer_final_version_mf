#!/usr/bin/env node
/**
 * One-command launcher (Phase 9 gate).
 *
 * `npm start` builds only when an output is missing, then runs the server with
 * the built UI mounted at `/` and opens the default browser. The workspace is
 * the directory `npm start` was invoked from, unless HARNESS_WORKSPACE points
 * somewhere else.
 *
 * Environment:
 *   HARNESS_PORT=4747      override the port
 *   HARNESS_WORKSPACE=dir  workspace the agent operates on
 *   HARNESS_NO_OPEN=1      do not launch a browser
 */
import { spawn, spawnSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const serverEntry = path.join(root, "packages", "server", "dist", "start.js");
const uiDir = path.join(root, "packages", "web", "dist");
const uiIndex = path.join(uiDir, "index.html");

function buildIfNeeded() {
  const missing = [];
  if (!fs.existsSync(serverEntry)) missing.push(path.relative(root, serverEntry));
  if (!fs.existsSync(uiIndex)) missing.push(path.relative(root, uiIndex));
  if (missing.length === 0) return;

  console.log(`THE-VEL: missing build output (${missing.join(", ")}); running npm run build…`);
  // Node refuses to launch a .cmd file, which is what npm is on Windows, without a shell.
  const result = spawnSync("npm", ["run", "build"], { cwd: root, stdio: "inherit", shell: process.platform === "win32", windowsHide: true });
  if (result.error) {
    console.error(`THE-VEL: build failed: ${result.error.message}`);
    process.exit(1);
  }
  if (result.status !== 0) {
    console.error("THE-VEL: build failed; fix the errors above and retry `npm start`.");
    process.exit(result.status ?? 1);
  }
  if (!fs.existsSync(serverEntry) || !fs.existsSync(uiIndex)) {
    console.error("THE-VEL: build finished but expected outputs are still missing.");
    process.exit(1);
  }
}

buildIfNeeded();

const port = process.env.HARNESS_PORT ?? "4747";
const args = [serverEntry, "--port", port, "--ui-dir", uiDir];
if (process.env.HARNESS_NO_OPEN !== "1") args.push("--open");
if (process.env.HARNESS_WORKSPACE) args.push(path.resolve(process.env.HARNESS_WORKSPACE));

// npm's own settings for this launch mustn't reach the projects the agent works on.
const env = Object.fromEntries(Object.entries(process.env).filter(([name]) => !/^npm_/i.test(name)));

// `npm run start:background` (or --background): no console window at all. The server runs on its
// own, writes to ~/.harness/data/logs/server.log, and this launcher exits at once.
if (process.argv.includes("--background")) {
  const logDir = path.join(process.env.USERPROFILE ?? process.env.HOME ?? root, ".harness", "data", "logs");
  fs.mkdirSync(logDir, { recursive: true });
  const logFile = path.join(logDir, "server.log");
  if (process.platform === "win32") {
    // A hidden console of its own (see scripts/run-hidden.vbs): with no console at all, every
    // console program an agent starts would open a window that flashes up and closes.
    const q = (s) => '"' + s + '"';
    const line = [process.execPath, ...args].map(q).join(" ");
    const cmd = `cmd.exe /d /s /c "${line} >> ${q(logFile)} 2>&1"`;
    const bg = spawn("wscript.exe", [path.join(root, "scripts", "run-hidden.vbs")], { cwd: process.cwd(), env: { ...env, THEVEL_HIDDEN_CMD: cmd }, detached: true, windowsHide: true, stdio: "ignore" });
    bg.unref();
  } else {
    const log = fs.openSync(logFile, "a");
    const bg = spawn(process.execPath, args, { cwd: process.cwd(), env, detached: true, stdio: ["ignore", log, log] });
    bg.unref();
  }
  console.log(`THE-VEL: running in the background on http://localhost:${port}; log: ${logFile}`);
  process.exit(0);
}

console.log(`THE-VEL: starting on http://localhost:${port} …`);
const child = spawn(process.execPath, args, {
  cwd: process.cwd(),
  stdio: "inherit",
  windowsHide: true,
  env,
});

let stopping = false;
for (const signal of ["SIGINT", "SIGTERM"]) {
  process.on(signal, () => {
    if (stopping) return;
    stopping = true;
    // On Windows the server gets Ctrl+C itself, and kill() would end it before it cleans up.
    if (process.platform === "win32") return;
    try {
      child.kill(signal);
    } catch {
      /* already gone */
    }
  });
}

child.on("error", (error) => {
  console.error(`THE-VEL: failed to start the server: ${error.message}`);
  process.exit(1);
});

child.on("exit", (code, signal) => {
  if (signal && !stopping) {
    console.error(`THE-VEL: server exited on ${signal}`);
    process.exit(1);
  }
  process.exit(code ?? 0);
});
