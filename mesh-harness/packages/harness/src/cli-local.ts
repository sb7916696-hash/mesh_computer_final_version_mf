/**
 * `thevel local` and `thevel local-auto`: point the harness at an LLM server
 * you run yourself (llama.cpp, Ollama, LM Studio, vLLM).
 *
 * The point of these commands is that no JSON has to be edited by hand and no
 * key is ever written to disk in clear text: the profile goes to
 * `~/.harness/settings.json` and the key goes to the OS keyring under
 * `HarnessStudio / provider:<name>`, which is exactly where the adapter looks.
 *
 *   thevel local --base-url http://127.0.0.1:11434/v1 \
 *                --model qwen3-4b --api-key KEY [--context-window 16384] [--json]
 *   thevel local --clear
 *   thevel local-auto            (reads a JSON descriptor from stdin)
 *
 * `local-auto` is what the mesh app calls when another device on the LAN
 * announces its model server, so connecting a phone's or laptop's model is a
 * single write to stdin.
 */
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const KEY_SERVICE = "HarnessStudio";

/** Where a profile named `name` keeps its key. Same convention as the adapter. */
export function keyAccount(name: string): string {
  return "provider:" + name;
}

export interface LocalResult {
  ok: true;
  provider: string;
  base_url: string;
  model: string;
  models: string[];
  key_stored: boolean;
  context_window: number;
}

interface LocalOptions {
  name: string;
  baseUrl: string;
  model?: string;
  apiKey?: string;
  contextWindow?: number;
  json: boolean;
}

function settingsFile(): string {
  return path.join(os.homedir(), ".harness", "settings.json");
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function readSettings(): Record<string, unknown> {
  try {
    // A BOM is what Windows editors and PowerShell's `-Encoding utf8` write.
    // JSON.parse rejects it, and the write path below would then replace a file
    // it read as empty, dropping every other profile.
    const text = fs.readFileSync(settingsFile(), "utf-8").replace(/^\uFEFF/, "");
    const parsed: unknown = JSON.parse(text);
    return isRecord(parsed) ? parsed : {};
  } catch {
    return {};
  }
}

/** Write through a temporary file so a crash can never leave half a settings file. */
function writeSettings(doc: Record<string, unknown>): void {
  const file = settingsFile();
  fs.mkdirSync(path.dirname(file), { recursive: true });
  const tmp = file + "." + process.pid + ".tmp";
  fs.writeFileSync(tmp, JSON.stringify(doc, null, 2) + "\n", "utf-8");
  fs.renameSync(tmp, file);
}

/** `http://host:11434/v1/` -> `http://host:11434/v1`, the form an OpenAI client expects. */
export function normalizeBaseUrl(raw: string): string {
  const trimmed = raw.trim().replace(/\/+$/, "");
  return /\/v1$/i.test(trimmed) ? trimmed : trimmed + "/v1";
}

function parseFlags(argv: string[]): LocalOptions & { clear: boolean } {
  // `local-auto` runs with the same parser, so shift the subcommand word off.
  const rest = argv[0] === "local" || argv[0] === "local-auto" ? argv.slice(1) : argv;
  const opts: LocalOptions & { clear: boolean } = {
    name: "local",
    baseUrl: "",
    json: false,
    clear: false,
  };
  let i = 0;
  while (i < rest.length) {
    const arg = rest[i];
    switch (arg) {
      case "--base-url":
      case "--baseUrl":
        opts.baseUrl = rest[i + 1] ?? "";
        i += 2;
        break;
      case "--model":
        opts.model = rest[i + 1] ?? "";
        i += 2;
        break;
      case "--api-key":
      case "--apiKey":
        opts.apiKey = rest[i + 1] ?? "";
        i += 2;
        break;
      case "--context-window":
      case "--contextWindow": {
        const n = Number(rest[i + 1]);
        if (!Number.isFinite(n) || n <= 0) throw new Error("--context-window must be a positive number");
        opts.contextWindow = Math.floor(n);
        i += 2;
        break;
      }
      case "--name":
        opts.name = rest[i + 1] ?? "local";
        i += 2;
        break;
      case "--json":
        opts.json = true;
        i += 1;
        break;
      case "--clear":
        opts.clear = true;
        i += 1;
        break;
      default:
        throw new Error("unknown option " + arg + " (see `thevel local --help`)");
    }
  }
  return opts;
}

async function readStdin(): Promise<string> {
  const chunks: Buffer[] = [];
  for await (const chunk of process.stdin) chunks.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(String(chunk)));
  return Buffer.concat(chunks).toString("utf-8");
}

/** GET {base}/models with the key, and report exactly what answered. */
async function fetchModelIds(
  baseUrl: string,
  apiKey: string | undefined,
): Promise<{ ok: boolean; status: number; ids: string[]; error: string }> {
  const headers: Record<string, string> = {};
  if (apiKey !== undefined && apiKey !== "") headers.authorization = "Bearer " + apiKey;
  try {
    const res = await fetch(baseUrl.replace(/\/+$/, "") + "/models", {
      headers,
      signal: AbortSignal.timeout(8_000),
    });
    if (!res.ok) {
      const body = (await res.text()).slice(0, 300);
      const hint =
        res.status === 401 || res.status === 403
          ? " — the server rejected the key; start it with `--api-key` matching the key you pass here, or omit --api-key"
          : "";
      return { ok: false, status: res.status, ids: [], error: `HTTP ${res.status} from ${baseUrl}/models${hint}: ${body}` };
    }
    const body = (await res.json()) as { data?: Array<{ id?: unknown }> };
    const ids = (body.data ?? [])
      .map((m) => (typeof m.id === "string" ? m.id : ""))
      .filter((id) => id !== "" && !id.endsWith("/*"));
    return { ok: true, status: res.status, ids, error: "" };
  } catch (err) {
    return {
      ok: false,
      status: 0,
      ids: [],
      error: `no LLM server at ${baseUrl}: ${String(err instanceof Error ? err.message : err).slice(0, 200)}`,
    };
  }
}

async function storeKey(account: string, key: string): Promise<void> {
  const { AsyncEntry } = await import("@napi-rs/keyring");
  await new AsyncEntry(KEY_SERVICE, account).setPassword(key);
}

async function deleteKey(account: string): Promise<void> {
  try {
    const { AsyncEntry } = await import("@napi-rs/keyring");
    await new AsyncEntry(KEY_SERVICE, account).deletePassword();
  } catch {
    // Nothing stored is the desired end state anyway.
  }
}

/** Validate, persist and key-store one local profile. */
async function configure(opts: LocalOptions): Promise<LocalResult> {
  if (opts.baseUrl.trim() === "") throw new Error("--base-url is required, e.g. http://127.0.0.1:11434/v1");
  const baseUrl = normalizeBaseUrl(opts.baseUrl);

  const probe = await fetchModelIds(baseUrl, opts.apiKey);
  if (!probe.ok) throw new Error(probe.error);
  if (probe.ids.length === 0) throw new Error(`${baseUrl} answered but lists no models; start a model first`);

  let model = opts.model?.trim() ?? "";
  if (model === "") {
    model = probe.ids[0] ?? "";
  } else {
    const exact = probe.ids.find((id) => id === model);
    const loose = probe.ids.find((id) => id.toLowerCase() === model.toLowerCase());
    const chosen = exact ?? loose;
    if (chosen === undefined) {
      throw new Error(
        `${baseUrl} does not serve "${model}". Available models: ${probe.ids.join(", ")}`,
      );
    }
    model = chosen;
  }

  const contextWindow = opts.contextWindow ?? 8192;
  const account = keyAccount(opts.name);

  const doc = readSettings();
  const providers: Record<string, unknown> = isRecord(doc.customProviders) ? { ...doc.customProviders } : {};
  const previous: Record<string, unknown> = isRecord(providers[opts.name])
    ? (providers[opts.name] as Record<string, unknown>)
    : {};
  providers[opts.name] = {
    ...previous,
    displayName: opts.name === "local" ? "Local LLM" : opts.name,
    baseUrl,
    apiKeyEnv: account,
    models: [
      {
        id: model,
        contextWindow,
        supportsTools: true,
        supportsVision: false,
        supportsThinking: false,
      },
    ],
    // Qwen3-style servers otherwise spend the whole answer on reasoning tokens.
    // Other servers ignore unknown body fields.
    extraBody: { chat_template_kwargs: { enable_thinking: false } },
  };
  doc.customProviders = providers;
  writeSettings(doc);

  let keyStored = false;
  if (opts.apiKey !== undefined && opts.apiKey !== "") {
    await storeKey(account, opts.apiKey);
    keyStored = true;
  }

  return {
    ok: true,
    provider: opts.name,
    base_url: baseUrl,
    model,
    models: probe.ids,
    key_stored: keyStored,
    context_window: contextWindow,
  };
}

function summarize(r: LocalResult): string {
  return [
    "Local LLM connected.",
    "  provider: " + r.provider,
    "  endpoint: " + r.base_url,
    "  model:    " + r.model + (r.models.length > 1 ? "  (" + r.models.join(", ") + ")" : ""),
    "  context:  " + r.context_window + " tokens",
    "  key:      " + (r.key_stored ? "stored in the OS keyring as " + keyAccount(r.provider) : "none"),
    "",
    'Run: thevel -p "Reply with exactly: OK" --provider ' + r.provider + " --model " + r.model,
  ].join("\n");
}

export async function runLocalCommand(argv: string[]): Promise<string> {
  const opts = parseFlags(argv);
  if (opts.clear) {
    const doc = readSettings();
    if (isRecord(doc.customProviders)) {
      const providers = { ...doc.customProviders };
      delete providers[opts.name];
      doc.customProviders = providers;
      writeSettings(doc);
    }
    await deleteKey(keyAccount(opts.name));
    return opts.json
      ? JSON.stringify({ ok: true, cleared: opts.name })
      : "Removed the " + opts.name + " provider and its key.";
  }
  const result = await configure(opts);
  return opts.json ? JSON.stringify(result) : summarize(result);
}

/** `local-auto`: the descriptor another device announced, read from stdin. */
export async function runLocalAutoCommand(argv: string[]): Promise<string> {
  const raw = await readStdin();
  let descriptor: Record<string, unknown>;
  try {
    const parsed: unknown = JSON.parse(raw);
    if (!isRecord(parsed)) throw new Error("descriptor must be a JSON object");
    descriptor = parsed;
  } catch (err) {
    throw new Error("local-auto expects a JSON descriptor on stdin: " + String(err instanceof Error ? err.message : err));
  }

  const baseUrl = [descriptor.base_url, descriptor.baseUrl].find((v): v is string => typeof v === "string" && v !== "");
  if (baseUrl === undefined) throw new Error("descriptor.base_url is required");

  const apiKey = [descriptor.api_key, descriptor.apiKey].find((v): v is string => typeof v === "string" && v !== "");
  const model = typeof descriptor.model === "string" ? descriptor.model : undefined;
  const name = typeof descriptor.provider === "string" && descriptor.provider !== "" ? descriptor.provider : "local";
  const contextRaw = descriptor.context_window ?? descriptor.contextWindow;
  const contextWindow = typeof contextRaw === "number" && contextRaw > 0 ? Math.floor(contextRaw) : undefined;

  const json = argv.includes("--json") || descriptor.json === true;
  const result = await configure({
    name,
    baseUrl,
    json,
    ...(model !== undefined ? { model } : {}),
    ...(apiKey !== undefined ? { apiKey } : {}),
    ...(contextWindow !== undefined ? { contextWindow } : {}),
  });
  return json ? JSON.stringify(result) : summarize(result);
}

/** `--help` for the two commands, printed by the main usage text. */
export const LOCAL_USAGE = [
  "  thevel local --base-url <url> --model <id> [--api-key <key>] [--context-window N] [--json]",
  "  thevel local --clear",
  "  thevel local-auto < descriptor.json      (same steps, descriptor on stdin)",
].join("\n");
