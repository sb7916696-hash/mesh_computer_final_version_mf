/**
 * Redacting log sink (spec 15 §S3).
 *
 * Every harness/server log line goes through the global redactor before it is
 * written to stderr or appended to the optional log file, so a provider error
 * that echoes an API key cannot leak it. File logging is opt-in (`logFile`)
 * because tests and normal runs must not touch the real user data directory.
 *
 * The file sink is deliberately boring: append-only, best-effort, bounded at
 * 5 MB (truncated in place), and it can never throw into a request path.
 */
import fs from "node:fs";
import path from "node:path";
import { globalRedactor, type Redactor } from "./vault/redactor.js";

export type LogLevel = "info" | "warn" | "error";

export interface LoggerOptions {
  /** Append redacted lines to this file. Undefined = no file logging. */
  logFile?: string;
  /** Defaults to the process-wide redactor. */
  redactor?: Redactor;
  /** Defaults to console. */
  console?: Pick<Console, "info" | "warn" | "error">;
}

export type Logger = (level: LogLevel, message: string) => void;

/** Maximum log file size before it is truncated in place (bytes). */
export const LOG_FILE_MAX_BYTES = 5 * 1024 * 1024;

/** Redacts and formats one line; exported for tests. */
export function formatLogLine(level: LogLevel, message: string, redactor: Redactor = globalRedactor): string {
  return new Date().toISOString() + " [" + level + "] " + redactor.redact(String(message)) + "\n";
}

/** Appends one already-formatted line, truncating the file when it grows past the cap. */
function appendBounded(logFile: string, line: string): void {
  try {
    fs.mkdirSync(path.dirname(logFile), { recursive: true });
    try {
      if (fs.statSync(logFile).size + Buffer.byteLength(line) > LOG_FILE_MAX_BYTES) {
        fs.truncateSync(logFile, 0);
      }
    } catch {
      // file does not exist yet
    }
    fs.appendFileSync(logFile, line, { encoding: "utf8", mode: 0o600 });
  } catch {
    // Logging must never break the request/turn that produced the line.
  }
}

export function createLogger(opts: LoggerOptions = {}): Logger {
  const redactor = opts.redactor ?? globalRedactor;
  const sink = opts.console ?? console;
  return (level, message) => {
    const line = formatLogLine(level, message, redactor);
    if (level === "error") sink.error(line.trimEnd());
    else if (level === "warn") sink.warn(line.trimEnd());
    else sink.info(line.trimEnd());
    if (opts.logFile !== undefined && opts.logFile !== "") appendBounded(opts.logFile, line);
  };
}
