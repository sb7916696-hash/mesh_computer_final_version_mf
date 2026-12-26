/**
 * Status line: a short line the user's own command prints, shown under the
 * conversation. Set with `statusLine: { type: "command", command }` in user
 * settings only, since it runs a command on every update.
 */
import { spawn } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { sanitizeChildEnv } from "./env.js";

export interface StatusLineInput {
  session_id: string;
  cwd: string;
  model: { id: string; provider: string };
  usage: { input_tokens: number; output_tokens: number };
}

export function statusLineCommand(home = os.homedir()): string | null {
  try {
    const doc = JSON.parse(fs.readFileSync(path.join(home, ".harness", "settings.json"), "utf-8")) as { statusLine?: { command?: unknown } };
    const command = doc.statusLine?.command;
    return typeof command === "string" && command.trim() !== "" ? command : null;
  } catch {
    return null;
  }
}

/** First line of the command's output, or null if it fails or takes over 3 seconds. */
export function runStatusLine(command: string, input: StatusLineInput): Promise<string | null> {
  return new Promise((resolve) => {
    const child = spawn(command, { shell: true, windowsHide: true, cwd: input.cwd, env: sanitizeChildEnv({}), stdio: ["pipe", "pipe", "ignore"] });
    let out = "";
    const timer = setTimeout(() => {
      child.kill();
      resolve(null);
    }, 3_000);
    child.stdout?.on("data", (c: Buffer) => (out += c.toString("utf-8")));
    child.stdin?.on("error", () => undefined);
    child.stdin?.end(JSON.stringify(input));
    child.on("error", () => {
      clearTimeout(timer);
      resolve(null);
    });
    child.on("close", (code) => {
      clearTimeout(timer);
      const line = out.split(/\r?\n/).find((l) => l.trim() !== "");
      resolve(code === 0 && line !== undefined ? line.trim().slice(0, 300) : null);
    });
  });
}
