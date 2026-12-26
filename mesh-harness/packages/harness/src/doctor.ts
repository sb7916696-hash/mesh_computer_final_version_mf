/**
 * `harness doctor` (Phase 9 gate).
 *
 * A self-contained environment check that answers "can this machine run the
 * harness?" without starting the server or touching the network. Hard checks
 * fail the process; optional tooling only produces warnings. It deliberately
 * avoids importing `@harness-studio/server`, so it works even when only the
 * engine + provider packages are installed.
 */
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import process from "node:process";
import { execFile } from "node:child_process";
import { createRequire } from "node:module";
import { createServer } from "node:net";
import { promisify } from "node:util";
import { fileURLToPath } from "node:url";
import { defaultDataDir } from "./global-home.js";
import { version } from "./meta.js";

const require = createRequire(import.meta.url);
const execFileP = promisify(execFile);

type Status = "ok" | "warn" | "fail";

interface CheckResult {
  name: string;
  status: Status;
  detail: string;
}

const HARD: CheckResult[] = [];
const SOFT: CheckResult[] = [];

function hard(name: string, ok: boolean, detail: string): void {
  HARD.push({ name, status: ok ? "ok" : "fail", detail });
}

function soft(name: string, ok: boolean, detail: string): void {
  SOFT.push({ name, status: ok ? "ok" : "warn", detail });
}

function firstLine(error: unknown): string {
  const message = error instanceof Error ? error.message : String(error);
  return message.split(/\r?\n/)[0] ?? message;
}

function probeWrite(dir: string, label: string): void {
  const file = path.join(dir, `.harness-doctor-${process.pid}-${Date.now()}.tmp`);
  try {
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(file, "ok", "utf-8");
    const read = fs.readFileSync(file, "utf-8");
    fs.rmSync(file, { force: true });
    hard(label, read === "ok", dir);
  } catch (error) {
    hard(label, false, `${dir}: ${firstLine(error)}`);
  }
}

async function checkNode(): Promise<void> {
  const major = Number.parseInt(process.versions.node.split(".")[0] ?? "0", 10);
  hard(
    "node version",
    major >= 22,
    `${process.versions.node} on ${process.platform} (>= 22 required)`,
  );
}

function checkWorkspace(): void {
  probeWrite(process.cwd(), "workspace writable");
  probeWrite(os.tmpdir(), "temp dir writable");
  probeWrite(defaultDataDir(), "data dir writable");
}

function checkSqlite(): void {
  try {
    const Database = require("better-sqlite3") as new (file: string) => {
      exec(sql: string): void;
      prepare(sql: string): { run(...args: unknown[]): void; get(): { a: number } };
      close(): void;
    };
    const db = new Database(":memory:");
    try {
      db.exec("create table doctor_t(a integer)");
      db.prepare("insert into doctor_t values (?)").run(42);
      const row = db.prepare("select a from doctor_t").get();
      hard("sqlite rw", row.a === 42, "better-sqlite3 in-memory create/insert/select roundtrip");
    } finally {
      db.close();
    }
  } catch (error) {
    hard("sqlite rw", false, `better-sqlite3 failed: ${firstLine(error)}`);
  }
}

function checkCrypto(): void {
  try {
    const key = crypto.randomBytes(32);
    const iv = crypto.randomBytes(12);
    const cipher = crypto.createCipheriv("aes-256-gcm", key, iv);
    const encrypted = Buffer.concat([cipher.update("harness-studio", "utf8"), cipher.final()]);
    const tag = cipher.getAuthTag();
    const decipher = crypto.createDecipheriv("aes-256-gcm", key, iv);
    decipher.setAuthTag(tag);
    const plain = Buffer.concat([decipher.update(encrypted), decipher.final()]).toString("utf8");
    hard("vault crypto", plain === "harness-studio" && tag.length === 16, "AES-256-GCM encrypt/decrypt roundtrip");
  } catch (error) {
    hard("vault crypto", false, `AES-256-GCM unavailable: ${firstLine(error)}`);
  }
}

function uiIndexCandidates(): string[] {
  return [
    // packages/harness/dist/doctor.js → packages/web/dist/index.html
    fileURLToPath(new URL("../../web/dist/index.html", import.meta.url)),
    path.join(process.cwd(), "packages", "web", "dist", "index.html"),
    path.join(process.cwd(), "dist", "index.html"),
  ];
}

function checkUiBundle(): void {
  const found = uiIndexCandidates().find((candidate) => fs.existsSync(candidate));
  soft("ui bundle", found !== undefined, found ?? "not built yet — run `npm run build`");
}

async function checkPort(): Promise<void> {
  const port = 4747;
  const free = await new Promise<boolean>((resolve) => {
    const server = createServer();
    server.once("error", () => resolve(false));
    server.listen(port, "127.0.0.1", () => server.close(() => resolve(true)));
  });
  soft(
    "port 4747",
    true, // busy is not a failure: the app may already be running
    free ? "127.0.0.1:4747 free" : "127.0.0.1:4747 in use (THE-VEL may already be running)",
  );
}

async function checkRipgrep(): Promise<void> {
  try {
    const rg = require("@vscode/ripgrep") as { rgPath: string };
    const out = await execFileP(rg.rgPath, ["--version"], { timeout: 10_000 });
    const first = (out.stdout.split(/\r?\n/)[0] ?? "").trim();
    soft("ripgrep", /^ripgrep \d/.test(first), `${rg.rgPath} — ${first || "no version output"}`);
  } catch (error) {
    soft("ripgrep", false, `optional: not usable — ${firstLine(error)}`);
  }
}

async function checkPlaywright(): Promise<void> {
  try {
    const { chromium } = require("playwright-core") as { chromium: { executablePath(): string } };
    const executable = chromium.executablePath();
    soft("playwright chromium", fs.existsSync(executable), executable);
  } catch (error) {
    soft("playwright chromium", false, `optional: not installed — ${firstLine(error)}`);
  }
}

async function checkKeyring(): Promise<void> {
  try {
    const keyring = await import("@napi-rs/keyring");
    soft("os keyring", typeof keyring.Entry === "function", "Windows Credential Manager / libsecret binding imports");
  } catch (error) {
    soft("os keyring", false, `optional: not available — ${firstLine(error)}; encrypted-file fallback needs HARNESS_VAULT_PASSPHRASE`);
  }
}

function printSection(title: string, results: CheckResult[]): void {
  console.log(title);
  for (const result of results) {
    const mark = result.status === "ok" ? "ok  " : result.status === "warn" ? "warn" : "FAIL";
    console.log(`  ${mark} ${result.name.padEnd(20)} ${result.detail}`);
  }
}

/** Runs every check and returns the process exit code (0 = no hard failures). */
export async function runDoctor(): Promise<number> {
  console.log(`THE-VEL doctor — v${version}`);
  console.log(`node ${process.versions.node} · ${process.platform} ${process.arch} · ${process.cwd()}`);
  console.log("");

  await checkNode();
  checkWorkspace();
  checkSqlite();
  checkCrypto();
  checkUiBundle();
  await checkPort();
  await checkRipgrep();
  await checkPlaywright();
  await checkKeyring();

  printSection("required", HARD);
  console.log("");
  printSection("optional", SOFT);
  console.log("");

  const failures = HARD.filter((entry) => entry.status === "fail").length;
  const warnings = SOFT.filter((entry) => entry.status === "warn").length;
  if (failures === 0) {
    console.log(
      warnings === 0
        ? "doctor: all checks passed"
        : `doctor: passed with ${warnings} warning${warnings === 1 ? "" : "s"}`,
    );
    return 0;
  }
  console.log(`doctor: ${failures} required check${failures === 1 ? "" : "s"} failed`);
  return 1;
}
