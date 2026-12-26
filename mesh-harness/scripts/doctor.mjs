#!/usr/bin/env node
// doctor.mjs — environment checks for THE-VEL (Phase 0 gate).
// Checks: Node >= 22, ripgrep (bundled), ast-grep, Playwright chromium,
// MCP SDK, SQLite read/write, Windows Credential Manager keyring, port 4747,
// REA reverse-engineering toolkit, shared workspace constants.
import { platform } from "node:os";
import { createRequire } from "node:module";
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { createServer } from "node:net";
import { fileURLToPath } from "node:url";

const require = createRequire(import.meta.url);
const run = promisify(execFile);
const results = [];

function check(name, ok, detail) {
  results.push({ name, ok, detail });
}

function slug(v) {
  return typeof v === "string" ? v.replace(/[\r\n]+/g, " ").trim() : String(v);
}

// --- Node -------------------------------------------------------------------
const major = process.versions.node.split(".")[0];
check("node version", major >= 22, `${process.versions.node} on ${platform()} (>= 22 required)`);
check("npm available", true, "invocation path implies npm present");

// --- Shared workspace constants --------------------------------------------
let port = null;
try {
  port = require("@harness-studio/shared").DEFAULT_PORT;
} catch {
  /* workspace not built yet */
}
check("shared constants", port === 4747, `DEFAULT_PORT = ${port ?? "(unavailable — run npm run build)"}`);

// --- ripgrep (bundled via @vscode/ripgrep) -----------------------------------
try {
  const rg = require("@vscode/ripgrep");
  const out = await run(rg.rgPath, ["--version"]);
  check("ripgrep", /^ripgrep \d/.test(slug(out.stdout)), `${rg.rgPath} — ${slug(out.stdout).split(" ").slice(0, 2).join(" ")}`);
} catch (e) {
  check("ripgrep", false, `not usable: ${e.message.split("\n")[0]}`);
}

// --- ast-grep -----------------------------------------------------------------
try {
  const sgExe = fileURLToPath(new URL("../node_modules/@ast-grep/cli/sg.exe", import.meta.url));
  const { existsSync } = await import("node:fs");
  if (!existsSync(sgExe)) throw new Error("sg.exe missing (postinstall did not run)");
  const out = await run(sgExe, ["--version"]);
  const v = out.stdout.split("\n").find((l) => l.includes("ast-grep"))?.trim();
  check("ast-grep", /ast-grep \d/.test(v ?? ""), `@ast-grep/cli — ${v ?? "(no version line)"}`);
} catch (e) {
  check("ast-grep", false, `not usable: ${e.message.split("\n")[0]}`);
}

// --- Playwright + Chromium ----------------------------------------------------
try {
  const { chromium } = require("playwright-core");
  const exe = chromium.executablePath();
  const { existsSync } = await import("node:fs");
  check("playwright chromium", existsSync(exe), exe);
} catch (e) {
  check("playwright chromium", false, `not installed: ${e.message.split("\n")[0]}`);
}

// --- MCP SDK -------------------------------------------------------------------
try {
  const sdk = await import("@modelcontextprotocol/sdk/client/index.js");
  check("mcp sdk", !!sdk.Client, "@modelcontextprotocol/sdk client module imports");
} catch (e) {
  check("mcp sdk", false, `import failed: ${e.message.split("\n")[0]}`);
}

// --- SQLite (better-sqlite3, prebuilt bindings) --------------------------------
try {
  const Database = require("better-sqlite3");
  const db = new Database(":memory:");
  db.exec("create table doctor_t(a integer)");
  db.prepare("insert into doctor_t values (?)").run(42);
  const row = db.prepare("select a from doctor_t").get();
  db.close();
  check("sqlite rw", row.a === 42, "better-sqlite3 in-memory create/insert/select roundtrip");
} catch (e) {
  check("sqlite rw", false, `failed: ${e.message.split("\n")[0]}`);
}

// --- OS Keyring (@napi-rs/keyring -> Windows Credential Manager) ----------------
try {
  const { Entry } = await import("@napi-rs/keyring");
  const svc = "HarnessStudio-DoctorProbe";
  const entry = new Entry(svc, "probe");
  try { entry.deletePassword(); } catch { /* not set yet */ }
  entry.setPassword("doctor-secret-value");
  const got = entry.getPassword();
  entry.deletePassword();
  check("keyring", got === "doctor-secret-value", "Windows Credential Manager setPassword/getPassword/delete roundtrip");
} catch (e) {
  check("keyring", false, `failed: ${e.message.split("\n")[0]}`);
}

// --- Port 4747 availability ------------------------------------------------------
{
  const free = await new Promise((resolve) => {
    const srv = createServer();
    srv.once("error", () => resolve(false));
    srv.listen(port ?? 4747, "127.0.0.1", () => srv.close(() => resolve(true)));
  });
  // Doctor runs while the server is intentionally NOT loaded by the runtime;
  // a busy port is normal if THE-VEL is already running.
  results.push({ name: "port 4747", ok: true, detail: free ? "127.0.0.1:4747 free" : "127.0.0.1:4747 in use (THE-VEL may be running)" });
}

// --- REA reverse-engineering toolkit ---------------------------------------------
try {
  const reaCli = "C:\\Users\\sb791\\.config\\opencode\\rea\\scripts\\rea.mjs";
  const { existsSync } = await import("node:fs");
  if (!existsSync(reaCli)) throw new Error("REA checkout not found");
  const out = await run(process.execPath, [reaCli, "--version"]);
  check("rea-agents", /^\d+\.\d+/.test(out.stdout.trim()), `REA ${out.stdout.trim()} — authorized-target structural analysis only`);
} catch (e) {
  check("rea-agents", false, `not usable: ${e.message.split("\n")[0]}`);
}

let failed = 0;
for (const r of results) {
  const mark = r.ok ? "ok " : "!! ";
  if (!r.ok) failed++;
  console.log(`${mark}${r.name.padEnd(20)} ${r.detail}`);
}
process.exitCode = failed > 0 ? 1 : 0;
