#!/usr/bin/env node
/**
 * npm run verify:router
 *
 * 1. The scan and router test suites.
 * 2. A live scan of this machine: every app found, its status, reason and fix.
 * 3. With --live: a one-line test prompt to each agent that can take one, through its own
 *    login (this uses a little of each agent's quota), and a ping to each local runtime.
 *
 * Needs a build first (npm run build). Exits non-zero if a test fails.
 */
import { spawnSync } from "node:child_process";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const live = process.argv.includes("--live");

console.log("== Tests: scan and router");
const tests = spawnSync("npx", ["vitest", "run", "tests/desktop-scan.test.ts", "tests/router.test.ts", "tests/browser-tools.test.ts"], { cwd: path.join(root, "packages", "server"), stdio: "inherit", shell: true });
if (tests.status !== 0) process.exit(tests.status ?? 1);

const { scanDesktopApps, testCliAgent, testLocalHttp } = await import(pathToFileURL(path.join(root, "packages", "server", "dist", "desktop-scan.js")).href);

console.log("\n== Live scan of this machine");
const started = Date.now();
const apps = await scanDesktopApps();
console.log(apps.length + " found in " + Math.round((Date.now() - started) / 1000) + "s\n");
for (const app of apps) {
  console.log("- " + app.name + "  [" + app.kind + ", " + app.status + ", " + app.reasonCode + "]  via " + (app.transport ?? "-"));
  console.log("    " + app.humanReason);
  if (app.fixHint !== "") console.log("    fix: " + app.fixHint);
  console.log("    found in: " + app.sources.join(", ") + (app.path !== null ? "  ->  " + app.path : ""));
}

if (live) {
  console.log("\n== Live connection tests (uses each agent's own login and quota)");
  for (const app of apps) {
    if (app.cli === undefined && app.transport !== "LOCAL-HTTP") continue;
    const result = app.cli !== undefined ? await testCliAgent(app.cli.id) : await testLocalHttp(app.id);
    console.log("- " + app.name + ": " + (result.ok ? "ANSWERED" : "FAILED") + " in " + Math.round(result.ms / 1000) + "s" + (result.pid !== null ? ", pid " + result.pid : "") + (result.model !== null ? ", model " + result.model : ""));
    console.log("    " + (result.ok ? result.excerpt : result.error ?? "").slice(0, 300));
  }
} else {
  console.log("\n(Add --live to send a one-line test prompt to each agent through its own login.)");
}
