#!/usr/bin/env node
/**
 * Asks every hosted provider and connector in the directories whether its address
 * answers. It sends no key or credential, so "needs sign-in" counts as alive; only
 * no answer at all, or "not found", means an entry has gone stale.
 *
 * Run after `npm run build`. Exits 1 if anything looks dead.
 */
import { PROVIDER_DIRECTORY, urlPlaceholders } from "../packages/providers/dist/directory.js";
import { CONNECTOR_DIRECTORY } from "../packages/harness/dist/mcp/directory.js";

const TIMEOUT_MS = 15_000;

async function probe(url, init = {}) {
  try {
    const res = await fetch(url, { ...init, redirect: "manual", signal: AbortSignal.timeout(TIMEOUT_MS) });
    await res.body?.cancel().catch(() => undefined);
    return { status: res.status, auth: res.headers.get("www-authenticate") ?? "" };
  } catch (e) {
    return { status: 0, auth: "", error: e.cause?.code ?? e.name };
  }
}

const initialize = JSON.stringify({
  jsonrpc: "2.0",
  id: 1,
  method: "initialize",
  params: { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "the-vel-directory-check", version: "0.1.0" } },
});

async function inBatches(items, work, size = 8) {
  const out = [];
  for (let i = 0; i < items.length; i += size) out.push(...(await Promise.all(items.slice(i, i + size).map(work))));
  return out;
}

const hosted = PROVIDER_DIRECTORY.filter((p) => p.local !== true && urlPlaceholders(p.baseUrl).length === 0);
const providers = await inBatches(hosted, async (p) => {
  const base = await probe(p.baseUrl + "/models");
  return { id: p.id, ...base, ok: base.status > 0 && base.status !== 404 && base.status !== 410 && base.status < 500 };
});

const connectors = await inBatches(CONNECTOR_DIRECTORY, async (c) => {
  const res = c.transport === "sse"
    ? await probe(c.url, { headers: { accept: "text/event-stream" } })
    : await probe(c.url, { method: "POST", headers: { "content-type": "application/json", accept: "application/json, text/event-stream" }, body: initialize });
  return { id: c.id, ...res, ok: res.status > 0 && res.status !== 404 && res.status !== 410 && res.status < 500 };
});

let dead = 0;
for (const [label, rows] of [["providers", providers], ["connectors", connectors]]) {
  console.log("\n" + label + " (" + rows.filter((r) => r.ok).length + "/" + rows.length + " answer)");
  for (const r of rows) {
    if (!r.ok) dead++;
    console.log((r.ok ? "  ok   " : "  DEAD ") + r.id.padEnd(24) + String(r.status).padEnd(5) + (r.error ?? "") + (r.auth !== "" ? " sign-in" : ""));
  }
}
console.log("\n" + (dead === 0 ? "All entries answer." : dead + " entries look dead."));
process.exit(dead === 0 ? 0 : 1);
