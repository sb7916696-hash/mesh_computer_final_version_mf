/**
 * The last rung: an agent that only runs interactively (no one-shot flag, no ACP, no server, no MCP
 * mode: Freebuff) driven through a hidden pseudo-terminal, the way tmux- and PTY-based harnesses
 * drive them (68 of the 238 harnesses in the awesome-cli-coding-agents list do this).
 *
 * THE-VEL starts the agent in a PTY, waits until its screen is quiet (ready), pastes the prompt in
 * the terminal's bracketed-paste mode and presses Enter, then reads what it prints until the screen
 * is quiet again, with the terminal's colour and cursor codes stripped, and takes THE-VEL commands
 * from it. The agent keeps its own tools here (nothing can switch them off), so this way is used
 * only for an agent the user gave direct file access, between a folder snapshot and a diff.
 */
import crypto from "node:crypto";
import type { HarnessModelRequest, ProviderEvent } from "@harness-studio/providers";
import { parseReply, textModePrompt } from "./cli-text.js";

interface Pty {
  onData(cb: (d: string) => void): void;
  onExit(cb: () => void): void;
  write(d: string): void;
  kill(): void;
}
interface PtyModule {
  spawn(file: string, args: string[], opts: Record<string, unknown>): Pty;
}

/** Terminal colour, cursor and title codes, and lone carriage returns. */
const ANSI = /\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[PX^_][^\x1b]*\x1b\\|\x1b[@-Z\\-_]|\r(?!\n)/g;

export function stripTerminal(text: string): string {
  return text.replace(/\r\n/g, "\n").replace(ANSI, "").replace(/[─-╿▀-▟]+/g, " ").replace(/[ \t]+\n/g, "\n");
}

/** Words of a screen that asks the user to set the agent up, sign in or choose something. */
export const SETUP_SCREEN = /\b(?:sign[ -]?in|log[ -]?in|login|authenticate|api key|choose (?:a|an|your)|select (?:a|an|your)|pick (?:a|an|your)|which provider|get started|set ?up|onboarding|trust (?:this|the) folder|do you trust)\b/i;

/** Times (tests shorten them). */
export const ptyTiming = { readyQuietMs: 4_000, readyMaxMs: 60_000, answerQuietMs: 10_000, answerMaxMs: 15 * 60_000 };

async function loadPty(): Promise<PtyModule> {
  const mod = (await import("node-pty")) as unknown as PtyModule & { default?: PtyModule };
  return mod.default ?? mod;
}

/** Waits until nothing new has been printed for `quietMs` (or `maxMs` in all). */
function quiet(last: () => number, quietMs: number, maxMs: number, signal: AbortSignal): Promise<void> {
  const started = Date.now();
  return new Promise((resolve) => {
    const tick = setInterval(() => {
      if (signal.aborted || Date.now() - last() >= quietMs || Date.now() - started >= maxMs) {
        clearInterval(tick);
        resolve();
      }
    }, 250);
  });
}

/** One step of an interactive-only agent through a hidden terminal. */
export async function* ptyAgentStream(agentId: string, command: { file: string; args: string[] }, env: NodeJS.ProcessEnv, req: HarnessModelRequest, cwd: string, signal: AbortSignal, load: () => Promise<PtyModule> = loadPty): AsyncGenerator<ProviderEvent> {
  let pty: Pty;
  try {
    pty = (await load()).spawn(command.file, command.args, { name: "xterm-256color", cols: 220, rows: 60, cwd, env: { ...env, TERM: "xterm-256color" }, useConpty: true });
  } catch (e) {
    yield { type: "error", error: { kind: "network", detail: "Could not start " + agentId + " in a terminal: " + (e as Error).message } };
    return;
  }
  let screen = "";
  let lastOutput = Date.now();
  let exited = false;
  pty.onData((d) => {
    screen += d;
    lastOutput = Date.now();
  });
  pty.onExit(() => {
    exited = true;
  });
  try {
    yield { type: "answered-by", appId: agentId, modelId: null, transport: "PTY", modelSource: "requested" };
    yield { type: "thinking-delta", text: "Driving " + agentId + " through a hidden terminal (it has no other way in)…\n" };
    await quiet(() => lastOutput, ptyTiming.readyQuietMs, ptyTiming.readyMaxMs, signal);
    if (exited) {
      yield { type: "error", error: { kind: "network", detail: agentId + " exited in the terminal: " + stripTerminal(screen).trim().slice(-200) } };
      return;
    }
    // A first-run, sign-in or provider-picker screen is the user's to answer, never THE-VEL's:
    // pressing Enter there picks an option or opens a web page (cline opened openrouter.ai/models).
    const ready = stripTerminal(screen);
    if (SETUP_SCREEN.test(ready)) {
      yield { type: "error", error: { kind: "auth", detail: agentId + " is showing its own setup or sign-in screen; open it once in a terminal and finish its setup: " + ready.trim().replace(/\s+/g, " ").slice(-200) } };
      return;
    }
    const before = screen.length;
    // Bracketed paste keeps a multi-line prompt as one message; Enter sends it.
    const prompt = textModePrompt(req).replace(/\r?\n/g, "\n");
    pty.write("\x1b[200~" + prompt + "\x1b[201~");
    await new Promise((r) => setTimeout(r, 800));
    pty.write("\r");
    lastOutput = Date.now();
    // Some TUIs take a paste as text in the box and need Enter again; some ignore bracketed paste.
    // If the screen hasn't moved on (still idle at its input), press Enter again, then type it.
    const working = () => /thinking|working|running|generating|⠋|⠙|⠹|⠸|⠼|⠴|⠦|⠧|⠇|⠏|tool_call/i.test(stripTerminal(screen.slice(before)));
    await new Promise((r) => setTimeout(r, 4_000));
    if (!working()) {
      pty.write("\r");
      await new Promise((r) => setTimeout(r, 4_000));
    }
    if (!working()) {
      // One line, typed: newlines would send it early.
      pty.write(prompt.replace(/\n+/g, " ") + "\r");
    }
    lastOutput = Date.now();
    await quiet(() => lastOutput, ptyTiming.answerQuietMs, ptyTiming.answerMaxMs, signal);
    if (signal.aborted) return;
    const answer = stripTerminal(screen.slice(before));
    const { text, calls } = parseReply(answer);
    if (calls.length === 0 && text.trim() === "") {
      yield { type: "error", error: { kind: "network", detail: "no answer in " + agentId + "'s terminal" } };
      return;
    }
    // Only the commands are trusted from a terminal screen; the text is shown as the agent's words.
    if (calls.length === 0) yield { type: "text-delta", text: text.trim().slice(-4_000) };
    for (const call of calls) yield { type: "tool-call", id: "pty_" + crypto.randomUUID().slice(0, 12), name: call.name, argsDelta: JSON.stringify(call.args) };
    yield { type: "finish", reason: calls.length > 0 ? "tool_use" : "stop" };
  } finally {
    try {
      pty.kill();
    } catch { /* gone */ }
  }
}
