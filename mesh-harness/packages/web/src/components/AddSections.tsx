/**
 * The one-click directories: add a model provider or a connector without editing
 * any file. Keys go straight to the vault; connectors sign in on the service's page.
 */
import { useCallback, useEffect, useMemo, useState } from "react";
import type { ConnectorsResponse, ProviderDirectoryResponse } from "@harness-studio/shared";
import { api } from "../lib/api";
import { errorText, useApp } from "../store/app";
import { Badge, Divider } from "./primitives";

const INPUT =
  "h-6 w-full min-w-0 rounded-sm border border-line bg-surface px-1.5 font-mono text-[11px] text-fg outline-none focus:border-accent";
const BUTTON =
  "h-6 shrink-0 rounded-sm border border-line bg-surface-2 px-2 text-[11px] text-muted hover:text-fg disabled:opacity-40";
const ROW = "rounded-sm border border-line bg-surface-2/50 p-1.5";
const LINK = "font-mono text-[10px] text-muted hover:text-fg";

const PROVIDER_GROUPS: Record<string, string> = {
  "ai-lab": "AI labs",
  hosting: "Model hosting",
  gateway: "Gateways",
  regional: "Regional",
  cloud: "Big clouds",
  local: "On your machine",
};

const CONNECTOR_GROUPS: Record<string, string> = {
  code: "Code and deployment",
  work: "Work and projects",
  data: "Data",
  business: "Business",
  design: "Design",
  docs: "Documentation",
};

function slug(text: string): string {
  return text.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "");
}

type DirectoryProvider = ProviderDirectoryResponse["providers"][number];

/** Saves the provider, its key if any, then checks that the service accepts them. */
async function connectProvider(
  provider: { id: string; displayName: string; baseUrl: string; modelIds?: string[] },
  key: string,
  toast: (text: string, tone?: "info" | "warn" | "error") => void,
): Promise<boolean> {
  await api.addProvider(provider);
  if (key !== "") await api.writeVaultKey({ keyId: "provider:" + provider.id, secret: key });
  const result = await api.testProvider(provider.id, {});
  if (result.ok) toast(provider.displayName + " connected", "info");
  // Added either way, so the user can correct the key instead of starting again.
  else toast(provider.displayName + " added, but it didn't answer: " + (result.error ?? "unknown error"), "warn");
  return result.ok;
}

function DirectoryProviderRow({ provider, onChanged }: { provider: DirectoryProvider; onChanged: () => void }) {
  const toastNow = useApp((s) => s.toastNow);
  const [open, setOpen] = useState(false);
  const [key, setKey] = useState("");
  const [parts, setParts] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState(false);

  const ready = (provider.local === true || key.trim() !== "") && provider.placeholders.every((p) => (parts[p] ?? "").trim() !== "");

  const add = (): void => {
    let baseUrl = provider.baseUrl;
    for (const part of provider.placeholders) baseUrl = baseUrl.replace("{" + part + "}", (parts[part] ?? "").trim());
    setBusy(true);
    connectProvider({ id: provider.id, displayName: provider.name, baseUrl }, key.trim(), toastNow)
      .then(() => {
        setOpen(false);
        setKey("");
        onChanged();
      })
      .catch((error: unknown) => toastNow(errorText(error), "error"))
      .finally(() => setBusy(false));
  };

  return (
    <div className={ROW} data-testid={"directory-provider-" + provider.id}>
      <div className="flex items-center gap-1.5">
        <span className="min-w-0 truncate text-[12px] text-fg">{provider.name}</span>
        {provider.added ? (
          <span className="ml-auto"><Badge tone="ok">added</Badge></span>
        ) : (
          <button type="button" className={"ml-auto " + LINK} onClick={() => setOpen(!open)} aria-expanded={open}>
            {open ? "cancel" : "add"}
          </button>
        )}
      </div>
      {open && (
        <div className="mt-1 flex flex-col gap-1">
          {provider.placeholders.map((part) => (
            <input
              key={part}
              value={parts[part] ?? ""}
              onChange={(event) => setParts({ ...parts, [part]: event.target.value })}
              placeholder={part.replace(/_/g, " ").toLowerCase() + " (part of your address)"}
              aria-label={part}
              className={INPUT}
            />
          ))}
          {provider.local !== true && (
            <input
              type="password"
              value={key}
              onChange={(event) => setKey(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter" && ready) add();
              }}
              placeholder="API key…"
              aria-label={provider.name + " API key"}
              className={INPUT}
              data-testid={"directory-key-" + provider.id}
            />
          )}
          <div className="flex items-center gap-2">
            <button type="button" className={BUTTON} disabled={busy || !ready} onClick={add} data-testid={"directory-add-" + provider.id}>
              {busy ? "Connecting…" : "Connect"}
            </button>
            {provider.keyUrl !== undefined && (
              <a href={provider.keyUrl} target="_blank" rel="noreferrer" className={LINK}>get a key</a>
            )}
            {provider.local === true && <span className="text-[10px] text-faint">Start it first. No key needed.</span>}
          </div>
        </div>
      )}
    </div>
  );
}

export function ProviderDirectorySection({ onChanged }: { onChanged: () => void }) {
  const toastNow = useApp((s) => s.toastNow);
  const [data, setData] = useState<ProviderDirectoryResponse | null>(null);
  const [filter, setFilter] = useState("");
  const [name, setName] = useState("");
  const [url, setUrl] = useState("");
  const [key, setKey] = useState("");
  const [modelIds, setModelIds] = useState("");
  const [busy, setBusy] = useState(false);

  const load = useCallback(() => {
    api.providerDirectory().then(setData).catch((error: unknown) => toastNow(errorText(error), "error"));
  }, [toastNow]);
  useEffect(load, [load]);

  const changed = (): void => {
    load();
    onChanged();
  };

  const groups = useMemo(() => {
    const needle = filter.trim().toLowerCase();
    const matching = (data?.providers ?? []).filter((p) => (p.name + " " + p.id).toLowerCase().includes(needle));
    return Object.entries(PROVIDER_GROUPS)
      .map(([id, label]) => ({ label, rows: matching.filter((p) => p.category === id) }))
      .filter((group) => group.rows.length > 0);
  }, [data, filter]);

  const addCustom = (): void => {
    const models = modelIds.split(/[\s,]+/).filter((m) => m !== "");
    setBusy(true);
    connectProvider(
      { id: slug(name), displayName: name.trim(), baseUrl: url.trim(), ...(models.length > 0 ? { modelIds: models } : {}) },
      key.trim(),
      toastNow,
    )
      .then(() => {
        setName("");
        setUrl("");
        setKey("");
        setModelIds("");
        changed();
      })
      .catch((error: unknown) => toastNow(errorText(error), "error"))
      .finally(() => setBusy(false));
  };

  return (
    <div className="flex flex-col gap-1.5" data-testid="provider-directory">
      <Divider />
      <div className="text-[12px] text-muted">Add a provider</div>
      <input
        value={filter}
        onChange={(event) => setFilter(event.target.value)}
        placeholder={"Search " + (data?.providers.length ?? 0) + " providers…"}
        aria-label="Search providers"
        className={INPUT}
        data-testid="provider-directory-filter"
      />
      {groups.map((group) => (
        <div key={group.label} className="flex flex-col gap-1">
          <div className="mt-1 font-mono text-[10px] uppercase tracking-wide text-faint">{group.label}</div>
          {group.rows.map((provider) => (
            <DirectoryProviderRow key={provider.id} provider={provider} onChanged={changed} />
          ))}
        </div>
      ))}

      <Divider />
      <div className="text-[12px] text-muted">Any other service</div>
      <p className="text-[11px] leading-5 text-faint">
        Works with anything that speaks the OpenAI chat format, which most providers do.
      </p>
      <input value={name} onChange={(event) => setName(event.target.value)} placeholder="Name" aria-label="Provider name" className={INPUT} data-testid="custom-provider-name" />
      <input value={url} onChange={(event) => setUrl(event.target.value)} placeholder="Address, such as https://api.example.com/v1" aria-label="Provider address" className={INPUT} data-testid="custom-provider-url" />
      <input type="password" value={key} onChange={(event) => setKey(event.target.value)} placeholder="API key (leave empty if it needs none)" aria-label="Provider API key" className={INPUT} data-testid="custom-provider-key" />
      <input value={modelIds} onChange={(event) => setModelIds(event.target.value)} placeholder="Model names, only if it can't list them" aria-label="Model names" className={INPUT} data-testid="custom-provider-models" />
      <button
        type="button"
        className={BUTTON}
        disabled={busy || slug(name) === "" || url.trim() === ""}
        onClick={addCustom}
        data-testid="custom-provider-add"
      >
        {busy ? "Connecting…" : "Connect"}
      </button>
    </div>
  );
}

type Connector = ConnectorsResponse["connectors"][number];

function ConnectorRow({ connector, onChanged }: { connector: Connector; onChanged: () => void }) {
  const toastNow = useApp((s) => s.toastNow);
  const [busy, setBusy] = useState(false);

  const connect = (): void => {
    setBusy(true);
    api
      .addConnector({ name: connector.id, url: connector.url, transport: connector.transport as "streamable-http" | "sse" })
      .then((server) => {
        if (server.authUrl !== undefined) {
          window.open(server.authUrl, "_blank", "noopener");
          toastNow("Sign in to " + connector.name + " in the new tab, then come back here.", "info");
        } else if (server.status === "connected") {
          toastNow(connector.name + " connected", "info");
        } else if (server.status === "needs_auth") {
          toastNow(
            connector.name + " needs you to sign in. Open MCP to sign in, or connect it again with an access token.",
            "warn",
          );
        } else if (server.error !== undefined) {
          toastNow(connector.name + ": " + server.error, "warn");
        }
        onChanged();
      })
      .catch((error: unknown) => toastNow(errorText(error), "error"))
      .finally(() => setBusy(false));
  };

  return (
    <div className={ROW} data-testid={"connector-" + connector.id}>
      <div className="flex items-center gap-1.5">
        <span className="min-w-0 truncate text-[12px] text-fg">{connector.name}</span>
        {connector.added ? (
          <span className="ml-auto flex shrink-0 items-center gap-1.5">
            <Badge
              tone={
                connector.status === "connected"
                  ? "ok"
                  : connector.status === "error"
                    ? "danger"
                    : "warn"
              }
              testId={"connector-status-" + connector.id}
            >
              {connector.status === "needs_auth"
                ? "needs sign-in"
                : connector.status === undefined
                  ? "added"
                  : connector.status}
            </Badge>
            {connector.authUrl !== undefined && (
              <a
                href={connector.authUrl}
                target="_blank"
                rel="noreferrer"
                className="font-mono text-[10px] text-accent hover:underline"
                data-testid={"connector-sign-in-" + connector.id}
              >
                sign in
              </a>
            )}
            <button
              type="button"
              className={LINK}
              disabled={busy}
              onClick={connect}
              title="Connect again (for example after signing in)"
              data-testid={"connector-retry-" + connector.id}
            >
              {busy ? "…" : "retry"}
            </button>
          </span>
        ) : (
          <button type="button" className={"ml-auto " + LINK} disabled={busy} onClick={connect} data-testid={"connector-add-" + connector.id}>
            {busy ? "connecting…" : "connect"}
          </button>
        )}
      </div>
      <div className="mt-0.5 text-[10px] leading-4 text-faint">{connector.description}</div>
      {connector.error !== undefined && connector.error !== "" && (
        <div className="mt-0.5 break-words font-mono text-[10px] leading-4 text-danger" data-testid={"connector-error-" + connector.id}>
          {connector.error}
        </div>
      )}
    </div>
  );
}

export function ConnectorsSection({ onChanged }: { onChanged: () => void }) {
  const toastNow = useApp((s) => s.toastNow);
  const refreshMcp = useApp((s) => s.refreshMcp);
  const [data, setData] = useState<ConnectorsResponse | null>(null);
  const [filter, setFilter] = useState("");
  const [name, setName] = useState("");
  const [url, setUrl] = useState("");
  const [token, setToken] = useState("");
  const [busy, setBusy] = useState(false);

  const load = useCallback(() => {
    api.connectors().then(setData).catch((error: unknown) => toastNow(errorText(error), "error"));
  }, [toastNow]);
  useEffect(load, [load]);

  const changed = (): void => {
    load();
    void refreshMcp();
    onChanged();
  };

  const groups = useMemo(() => {
    const needle = filter.trim().toLowerCase();
    const matching = (data?.connectors ?? []).filter((c) => (c.name + " " + c.description).toLowerCase().includes(needle));
    return Object.entries(CONNECTOR_GROUPS)
      .map(([id, label]) => ({ label, rows: matching.filter((c) => c.category === id) }))
      .filter((group) => group.rows.length > 0);
  }, [data, filter]);

  const addCustom = (): void => {
    setBusy(true);
    api
      .addConnector({ name: slug(name), url: url.trim(), ...(token.trim() !== "" ? { token: token.trim() } : {}) })
      .then((server) => {
        if (server.authUrl !== undefined) window.open(server.authUrl, "_blank", "noopener");
        else if (server.status === "connected") toastNow(name.trim() + " connected", "info");
        else if (server.error !== undefined) toastNow(name.trim() + ": " + server.error, "warn");
        setName("");
        setUrl("");
        setToken("");
        changed();
      })
      .catch((error: unknown) => toastNow(errorText(error), "error"))
      .finally(() => setBusy(false));
  };

  return (
    <div className="flex flex-col gap-1.5" data-testid="connectors-section">
      <p className="text-[11px] leading-5 text-faint">
        Connectors give the agent access to the services you use. You sign in on each service&apos;s own page, and the
        agent still asks before using them.
      </p>
      <input
        value={filter}
        onChange={(event) => setFilter(event.target.value)}
        placeholder={"Search " + (data?.connectors.length ?? 0) + " connectors…"}
        aria-label="Search connectors"
        className={INPUT}
        data-testid="connector-filter"
      />
      {groups.map((group) => (
        <div key={group.label} className="flex flex-col gap-1">
          <div className="mt-1 font-mono text-[10px] uppercase tracking-wide text-faint">{group.label}</div>
          {group.rows.map((connector) => (
            <ConnectorRow key={connector.id} connector={connector} onChanged={changed} />
          ))}
        </div>
      ))}

      <Divider />
      <div className="text-[12px] text-muted">Any other service</div>
      <input value={name} onChange={(event) => setName(event.target.value)} placeholder="Name" aria-label="Connector name" className={INPUT} data-testid="connector-name" />
      <input value={url} onChange={(event) => setUrl(event.target.value)} placeholder="Its MCP address, https://…" aria-label="Connector address" className={INPUT} data-testid="connector-url" />
      <input type="password" value={token} onChange={(event) => setToken(event.target.value)} placeholder="Access token, only if it can't sign in" aria-label="Access token" className={INPUT} data-testid="connector-token" />
      <button type="button" className={BUTTON} disabled={busy || slug(name) === "" || url.trim() === ""} onClick={addCustom} data-testid="connector-add">
        {busy ? "Connecting…" : "Connect"}
      </button>
      <p className="text-[11px] leading-5 text-faint">Connected ones are managed under MCP. They apply to new sessions.</p>
    </div>
  );
}
