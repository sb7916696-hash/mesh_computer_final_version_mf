/**
 * Settings tabs for what a user can add: skills, plugins, hooks, and a one-time
 * import of an existing Claude Code setup. Changes apply to new sessions.
 */
import { useCallback, useEffect, useMemo, useState } from "react";
import type { ClaudeImportPreviewView, ExtensionsResponse, MarketplacesResponse, PluginView } from "@harness-studio/shared";
import { api } from "../lib/api";
import { errorText, useApp } from "../store/app";
import { Icon } from "./icons";
import { Badge, Divider } from "./primitives";

const INPUT =
  "h-6 w-full min-w-0 rounded-sm border border-line bg-surface px-1.5 font-mono text-[11px] text-fg outline-none focus:border-accent";
const BUTTON =
  "h-6 rounded-sm border border-line bg-surface-2 px-2 text-[11px] text-muted hover:text-fg disabled:opacity-40";
const ROW = "rounded-sm border border-line bg-surface-2/50 p-1.5";
const LINK = "font-mono text-[10px] text-muted hover:text-fg";
const DANGER_LINK = "font-mono text-[10px] text-muted hover:text-danger";

function useExtensions(): { data: ExtensionsResponse | null; reload: () => void } {
  const [data, setData] = useState<ExtensionsResponse | null>(null);
  const toastNow = useApp((s) => s.toastNow);
  const reload = useCallback(() => {
    api.extensions().then(setData).catch((error: unknown) => toastNow(errorText(error), "error"));
  }, [toastNow]);
  useEffect(reload, [reload]);
  return { data, reload };
}

function NextSessionNote() {
  return <p className="text-[11px] leading-5 text-faint">Changes apply to new sessions.</p>;
}

export function SkillsSection() {
  const { data, reload } = useExtensions();
  const toastNow = useApp((s) => s.toastNow);
  const [filter, setFilter] = useState("");
  const [fromPath, setFromPath] = useState("");
  const [name, setName] = useState("");
  const [description, setDescription] = useState("");
  const [body, setBody] = useState("");

  const skills = useMemo(() => {
    const needle = filter.trim().toLowerCase();
    const all = data?.skills ?? [];
    return needle === ""
      ? all
      : all.filter((s) => (s.id + " " + s.description).toLowerCase().includes(needle));
  }, [data, filter]);

  const run = (work: Promise<unknown>, done: string, after?: () => void): void => {
    work
      .then(() => {
        toastNow(done, "info");
        after?.();
        reload();
      })
      .catch((error: unknown) => toastNow(errorText(error), "error"));
  };

  return (
    <div className="flex flex-col gap-2" data-testid="skills-section">
      <input
        value={filter}
        onChange={(event) => setFilter(event.target.value)}
        placeholder={"Search " + (data?.skills.length ?? 0) + " skills…"}
        className={INPUT}
        data-testid="skills-filter"
      />
      <div className="flex flex-col gap-1">
        {skills.slice(0, 80).map((skill) => (
          <div key={skill.id} className={ROW} data-testid={"skill-row-" + skill.id}>
            <div className="flex items-center gap-1.5">
              <span className="min-w-0 truncate font-mono text-[11px] text-fg">{skill.id}</span>
              <Badge>{skill.source}</Badge>
              {skill.removable && (
                <button
                  type="button"
                  className={"ml-auto " + DANGER_LINK}
                  onClick={() => run(api.deleteSkill(skill.id), skill.id + " removed")}
                >
                  remove
                </button>
              )}
            </div>
            {skill.description !== "" && (
              <div className="mt-0.5 line-clamp-2 text-[10px] leading-4 text-faint">{skill.description}</div>
            )}
          </div>
        ))}
        {skills.length > 80 && (
          <div className="px-1 font-mono text-[10px] text-faint">{skills.length - 80} more; search to narrow.</div>
        )}
      </div>

      <Divider />
      <div className="text-[12px] text-muted">Add from a folder or a git address</div>
      <div className="flex gap-1">
        <input
          value={fromPath}
          onChange={(event) => setFromPath(event.target.value)}
          placeholder="Folder with SKILL.md, or https://github.com/…"
          aria-label="Skill folder or git address"
          className={INPUT}
          data-testid="skill-path"
        />
        <button
          type="button"
          className={BUTTON}
          disabled={fromPath.trim() === ""}
          onClick={() => {
            const source = fromPath.trim();
            run(api.addSkill(/^https?:\/\//i.test(source) ? { fromUrl: source } : { fromPath: source }), "Skill added", () => setFromPath(""));
          }}
          data-testid="skill-add-path"
        >
          Add
        </button>
      </div>

      <div className="text-[12px] text-muted">Write a new skill</div>
      <input
        value={name}
        onChange={(event) => setName(event.target.value)}
        placeholder="name (lowercase-with-hyphens)"
        className={INPUT}
        data-testid="skill-name"
      />
      <input
        value={description}
        onChange={(event) => setDescription(event.target.value)}
        placeholder="When should the agent use this?"
        className={INPUT}
        data-testid="skill-description"
      />
      <textarea
        value={body}
        onChange={(event) => setBody(event.target.value)}
        placeholder="Instructions, in Markdown"
        rows={4}
        className="hs-scroll w-full resize-y rounded-sm border border-line bg-surface p-1.5 font-mono text-[11px] text-fg outline-none focus:border-accent"
        data-testid="skill-body"
      />
      <button
        type="button"
        className={BUTTON}
        disabled={name.trim() === "" || description.trim() === "" || body.trim() === ""}
        onClick={() =>
          run(api.addSkill({ name: name.trim(), description: description.trim(), body }), "Skill created", () => {
            setName("");
            setDescription("");
            setBody("");
          })
        }
        data-testid="skill-create"
      >
        Create skill
      </button>
      <NextSessionNote />
    </div>
  );
}

export function PluginsSection() {
  const { data, reload } = useExtensions();
  const toastNow = useApp((s) => s.toastNow);
  const [source, setSource] = useState("");
  const [busy, setBusy] = useState(false);

  const install = (): void => {
    setBusy(true);
    api
      .installPlugin(source.trim())
      .then((plugin) => {
        toastNow(plugin.name + " installed", "info");
        setSource("");
        reload();
      })
      .catch((error: unknown) => toastNow(errorText(error), "error"))
      .finally(() => setBusy(false));
  };

  return (
    <div className="flex flex-col gap-2" data-testid="plugins-section">
      {data?.plugins.length === 0 && (
        <div className="text-[11px] text-faint">No plugins installed.</div>
      )}
      {data?.plugins.map((plugin) => (
        <div key={plugin.name} className={ROW} data-testid={"plugin-row-" + plugin.name}>
          <div className="flex items-center gap-1.5">
            <span className="font-mono text-[12px] text-fg">{plugin.name}</span>
            {plugin.version !== null && <span className="font-mono text-[10px] text-faint">{plugin.version}</span>}
            <Badge tone={plugin.enabled ? "ok" : "neutral"}>{plugin.enabled ? "enabled" : "disabled"}</Badge>
            <button
              type="button"
              className={"ml-auto " + LINK}
              onClick={() => {
                api
                  .setPluginEnabled(plugin.name, !plugin.enabled)
                  .then(reload)
                  .catch((error: unknown) => toastNow(errorText(error), "error"));
              }}
            >
              {plugin.enabled ? "disable" : "enable"}
            </button>
            <button
              type="button"
              className={DANGER_LINK}
              onClick={() => {
                api
                  .removePlugin(plugin.name)
                  .then(reload)
                  .catch((error: unknown) => toastNow(errorText(error), "error"));
              }}
            >
              remove
            </button>
          </div>
          {plugin.description !== "" && (
            <div className="mt-0.5 text-[10px] leading-4 text-faint">{plugin.description}</div>
          )}
          <div className="mt-0.5 font-mono text-[10px] text-faint">
            {plugin.skills} skills · {plugin.commands} commands · {plugin.agents} agents · {plugin.hooks} hooks ·{" "}
            {plugin.mcpServers.length} MCP
          </div>
          {plugin.warnings.map((warning) => (
            <div key={warning} className="mt-0.5 font-mono text-[10px] text-warn">{warning}</div>
          ))}
          {plugin.options.length > 0 && <PluginOptionsForm plugin={plugin} onSaved={reload} />}
        </div>
      ))}

      <Divider />
      <div className="text-[12px] text-muted">Install</div>
      <div className="flex gap-1">
        <input
          value={source}
          onChange={(event) => setSource(event.target.value)}
          placeholder="Plugin folder, or https:// git URL"
          className={INPUT}
          data-testid="plugin-source"
        />
        <button
          type="button"
          className={BUTTON}
          disabled={busy || source.trim() === ""}
          onClick={install}
          data-testid="plugin-install"
        >
          {busy ? "Installing…" : "Install"}
        </button>
      </div>
      <p className="text-[11px] leading-5 text-faint">
        Plugins can run commands through their hooks and MCP servers. Only install ones you trust.
      </p>
      <NextSessionNote />

      <Divider />
      <Marketplaces onInstalled={reload} />
    </div>
  );
}

/** The settings a plugin asks for. Sensitive ones go to the vault and are never shown again. */
function PluginOptionsForm({ plugin, onSaved }: { plugin: PluginView; onSaved: () => void }) {
  const toastNow = useApp((s) => s.toastNow);
  const [values, setValues] = useState<Record<string, string>>({});
  const missing = plugin.options.some((o) => o.required && !o.set);

  const save = (): void => {
    api
      .setPluginOptions(plugin.name, values)
      .then(() => {
        toastNow(plugin.name + " settings saved", "info");
        setValues({});
        onSaved();
      })
      .catch((error: unknown) => toastNow(errorText(error), "error"));
  };

  return (
    <div className="mt-1 flex flex-col gap-1 border-t border-line pt-1" data-testid={"plugin-options-" + plugin.name}>
      {missing && <div className="font-mono text-[10px] text-warn">Needs setting up before it can work fully.</div>}
      {plugin.options.map((option) => (
        <label key={option.key} className="flex flex-col gap-0.5">
          <span className="text-[11px] text-muted">
            {option.title}
            {option.required ? " (required)" : ""}
            {option.set ? " · saved" : ""}
          </span>
          <input
            type={option.sensitive ? "password" : "text"}
            value={values[option.key] ?? ""}
            onChange={(event) => setValues({ ...values, [option.key]: event.target.value })}
            placeholder={option.set ? "Leave empty to keep it" : option.description}
            className={INPUT}
          />
        </label>
      ))}
      <button type="button" className={BUTTON + " self-start"} disabled={Object.values(values).every((v) => v === "")} onClick={save}>
        Save settings
      </button>
    </div>
  );
}

function Marketplaces({ onInstalled }: { onInstalled: () => void }) {
  const toastNow = useApp((s) => s.toastNow);
  const [data, setData] = useState<MarketplacesResponse | null>(null);
  const [filter, setFilter] = useState("");
  const [source, setSource] = useState("");
  const [busy, setBusy] = useState<string | null>(null);

  const load = useCallback(() => {
    api.marketplaces().then(setData).catch((error: unknown) => toastNow(errorText(error), "error"));
  }, [toastNow]);
  useEffect(load, [load]);

  const add = (): void => {
    setBusy("add");
    api
      .addMarketplace(source.trim())
      .then(() => {
        setSource("");
        load();
      })
      .catch((error: unknown) => toastNow(errorText(error), "error"))
      .finally(() => setBusy(null));
  };

  const install = (id: string): void => {
    setBusy(id);
    api
      .installFromMarketplace(id)
      .then((plugin) => {
        toastNow(plugin.name + " installed", "info");
        onInstalled();
      })
      .catch((error: unknown) => toastNow(errorText(error), "error"))
      .finally(() => setBusy(null));
  };

  const needle = filter.trim().toLowerCase();
  const plugins = (data?.plugins ?? []).filter((p) => (p.name + " " + p.description).toLowerCase().includes(needle));

  return (
    <div className="flex flex-col gap-1.5" data-testid="marketplaces">
      <div className="text-[12px] text-muted">Marketplaces</div>
      <div className="flex gap-1">
        <input
          value={source}
          onChange={(event) => setSource(event.target.value)}
          placeholder="Folder, https:// URL or owner/repo"
          className={INPUT}
          data-testid="marketplace-source"
        />
        <button type="button" className={BUTTON} disabled={busy !== null || source.trim() === ""} onClick={add} data-testid="marketplace-add">
          {busy === "add" ? "Adding…" : "Add"}
        </button>
      </div>
      {(data?.plugins.length ?? 0) > 0 && (
        <input
          value={filter}
          onChange={(event) => setFilter(event.target.value)}
          placeholder={"Search " + (data?.plugins.length ?? 0) + " plugins…"}
          className={INPUT}
          data-testid="marketplace-filter"
        />
      )}
      {plugins.slice(0, 40).map((plugin) => (
        <div key={plugin.id} className={ROW} data-testid={"marketplace-plugin-" + plugin.id}>
          <div className="flex items-center gap-1.5">
            <span className="min-w-0 truncate font-mono text-[11px] text-fg">{plugin.name}</span>
            <Badge>{plugin.marketplace}</Badge>
            <button type="button" className={"ml-auto " + LINK} disabled={busy !== null} onClick={() => install(plugin.id)}>
              {busy === plugin.id ? "installing…" : "install"}
            </button>
          </div>
          {plugin.description !== "" && (
            <div className="mt-0.5 line-clamp-2 text-[10px] leading-4 text-faint">{plugin.description}</div>
          )}
        </div>
      ))}
      {plugins.length > 40 && <div className="font-mono text-[10px] text-faint">{plugins.length - 40} more; search to narrow.</div>}
    </div>
  );
}

type HookKind = "command" | "http" | "prompt" | "agent";

const HOOK_KINDS: Record<HookKind, { label: string; placeholder: string; help: string }> = {
  command: {
    label: "Run a command",
    placeholder: "Command to run (receives JSON on stdin)",
    help: "Exit code 2 blocks the action and sends stderr to the agent. Hooks run with your account's access.",
  },
  http: {
    label: "Call a web address",
    placeholder: "https://example.com/hook",
    help: "Sends the event as JSON. Answer with JSON to block or add context.",
  },
  prompt: {
    label: "Ask the model",
    placeholder: "Question for the model, such as: does this command delete anything?",
    help: "The model answers yes or no, and a no blocks the action. This uses tokens each time it runs.",
  },
  agent: {
    label: "Ask an agent that can read files",
    placeholder: "What should it check, such as: do the tests cover this change?",
    help: "Like asking the model, but it can read your files first and can't change them. It uses more tokens.",
  },
};

/** Common starting points, so nobody has to know the format to get a useful hook. */
const HOOK_TEMPLATES: Array<{ label: string; event: string; matcher: string; kind: HookKind; command: string }> = [
  { label: "Format code after edits", event: "PostToolUse", matcher: "Edit|Write", kind: "command", command: "npx prettier --write ." },
  { label: "Run tests before finishing", event: "Stop", matcher: "", kind: "command", command: "npm test" },
  { label: "Check shell commands for danger", event: "PreToolUse", matcher: "Bash", kind: "prompt", command: "Could this shell command delete data or change something outside this project? Answer ok: false if so. $ARGUMENTS" },
  { label: "Notify a web address when it needs you", event: "Notification", matcher: "", kind: "http", command: "https://example.com/notify" },
];

export function HooksSection() {
  const { data, reload } = useExtensions();
  const toastNow = useApp((s) => s.toastNow);
  const [event, setEvent] = useState("PreToolUse");
  const [matcher, setMatcher] = useState("");
  const [command, setCommand] = useState("");
  const [kind, setKind] = useState<HookKind>("command");

  const add = (): void => {
    api
      .addHook({ event, type: kind, ...(matcher.trim() !== "" ? { matcher: matcher.trim() } : {}), command: command.trim() })
      .then(() => {
        toastNow("Hook added", "info");
        setMatcher("");
        setCommand("");
        reload();
      })
      .catch((error: unknown) => toastNow(errorText(error), "error"));
  };

  return (
    <div className="flex flex-col gap-2" data-testid="hooks-section">
      {data?.hooks.length === 0 && <div className="text-[11px] text-faint">No hooks configured.</div>}
      {data?.hooks.map((hook, position) => (
        <div key={position} className={ROW}>
          <div className="flex items-center gap-1.5">
            <span className="font-mono text-[11px] text-fg">{hook.event}</span>
            {hook.matcher !== null && <span className="font-mono text-[10px] text-muted">{hook.matcher}</span>}
            <Badge>{hook.scope}</Badge>
            {hook.index !== null && (
              <button
                type="button"
                className={"ml-auto " + DANGER_LINK}
                onClick={() => {
                  api
                    .deleteHook(hook.index as number)
                    .then(reload)
                    .catch((error: unknown) => toastNow(errorText(error), "error"));
                }}
              >
                remove
              </button>
            )}
          </div>
          <div className="mt-0.5 break-all font-mono text-[10px] text-faint">{hook.command}</div>
        </div>
      ))}

      <Divider />
      <div className="text-[12px] text-muted">Add a hook</div>
      <div className="flex flex-wrap gap-1" data-testid="hook-templates">
        {HOOK_TEMPLATES.map((template) => (
          <button
            key={template.label}
            type="button"
            className="rounded-sm border border-line px-1.5 py-0.5 text-[10px] text-muted hover:text-fg"
            onClick={() => {
              setEvent(template.event);
              setMatcher(template.matcher);
              setKind(template.kind);
              setCommand(template.command);
            }}
          >
            {template.label}
          </button>
        ))}
      </div>
      <select
        value={kind}
        onChange={(change) => setKind(change.target.value as HookKind)}
        aria-label="What the hook does"
        className={INPUT}
        data-testid="hook-kind"
      >
        {(Object.keys(HOOK_KINDS) as HookKind[]).map((name) => (
          <option key={name} value={name}>{HOOK_KINDS[name].label}</option>
        ))}
      </select>
      <div className="flex gap-1">
        <select
          value={event}
          onChange={(change) => setEvent(change.target.value)}
          aria-label="When the hook runs"
          className={INPUT + " w-auto"}
          data-testid="hook-event"
        >
          {(data?.hookEvents ?? []).map((name) => (
            <option key={name} value={name}>{name}</option>
          ))}
        </select>
        <input
          value={matcher}
          onChange={(change) => setMatcher(change.target.value)}
          placeholder="Tool matcher, e.g. Edit|Write"
          className={INPUT}
          data-testid="hook-matcher"
        />
      </div>
      <input
        value={command}
        onChange={(change) => setCommand(change.target.value)}
        placeholder={HOOK_KINDS[kind].placeholder}
        aria-label="Hook details"
        className={INPUT}
        data-testid="hook-command"
      />
      <button type="button" className={BUTTON} disabled={command.trim() === ""} onClick={add} data-testid="hook-add">
        Add hook
      </button>
      <p className="text-[11px] leading-5 text-faint">{HOOK_KINDS[kind].help}</p>
      <NextSessionNote />
    </div>
  );
}

/** Desktop control lives in the user's own settings, so a project can't turn it on. */
export function DesktopControlField() {
  const toastNow = useApp((s) => s.toastNow);
  const [enabled, setEnabled] = useState<boolean | null>(null);

  useEffect(() => {
    api
      .userSettings()
      .then((res) => setEnabled(res.settings.desktopControl === true))
      .catch((error: unknown) => toastNow(errorText(error), "error"));
  }, [toastNow]);

  const toggle = (): void => {
    const next = enabled !== true;
    api
      .saveUserSettings({ desktopControl: next })
      .then(() => {
        setEnabled(next);
        toastNow(next ? "Desktop control on for new sessions" : "Desktop control off for new sessions", "info");
      })
      .catch((error: unknown) => toastNow(errorText(error), "error"));
  };

  return (
    <div className="flex flex-col gap-1" data-testid="desktop-control">
      <div className="flex items-center justify-between gap-2">
        <span className="text-[12px] text-muted">Desktop control</span>
        <button
          type="button"
          role="switch"
          aria-checked={enabled === true}
          disabled={enabled === null}
          onClick={toggle}
          className={
            "h-6 rounded-sm border px-2 text-[11px] " +
            (enabled === true ? "border-warn/50 text-warn" : "border-line text-muted hover:text-fg")
          }
          data-testid="desktop-control-toggle"
        >
          {enabled === true ? "On" : "Off"}
        </button>
      </div>
      <p className="text-[11px] leading-5 text-faint">
        Lets the agent see your screen and use your mouse and keyboard on Windows. It asks before each kind of
        action, in every mode. Screenshots are sent to your model provider, so close anything private first.
      </p>
    </div>
  );
}

export function ImportSection({ onImported }: { onImported: () => void }) {
  const toastNow = useApp((s) => s.toastNow);
  const [preview, setPreview] = useState<ClaudeImportPreviewView | null>(null);
  const [servers, setServers] = useState<Set<string>>(new Set());
  const [plugins, setPlugins] = useState<Set<string>>(new Set());
  const [hooks, setHooks] = useState(false);
  const [permissions, setPermissions] = useState(false);
  const [memory, setMemory] = useState(false);
  const [notes, setNotes] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    api.claudeImportPreview().then(setPreview).catch((error: unknown) => toastNow(errorText(error), "error"));
  }, [toastNow]);

  const toggle = (set: Set<string>, value: string, write: (next: Set<string>) => void): void => {
    const next = new Set(set);
    if (next.has(value)) next.delete(value);
    else next.add(value);
    write(next);
  };

  const apply = (): void => {
    setBusy(true);
    api
      .claudeImport({ mcpServers: [...servers], plugins: [...plugins], hooks, permissions, memory })
      .then((report) => {
        setNotes([
          "Imported " + report.mcpServers.length + " MCP servers, " + report.hooks + " hooks, " + report.permissions +
            " permission rules, " + report.plugins.length + " plugins" + (report.memory ? ", and global memory" : "") + ".",
          ...(report.secretsMoved > 0 ? [report.secretsMoved + " credentials moved to the vault."] : []),
          ...report.notes,
        ]);
        onImported();
      })
      .catch((error: unknown) => toastNow(errorText(error), "error"))
      .finally(() => setBusy(false));
  };

  if (preview === null) return <div className="text-[11px] text-faint">Reading your setup…</div>;
  if (!preview.found) return <div className="text-[11px] text-faint">No Claude Code setup found.</div>;

  const liveParts = [
    preview.live.skills ? "skills" : null,
    preview.live.commands ? "commands" : null,
    preview.live.agents ? "agents" : null,
  ].filter((part): part is string => part !== null);
  const nothingToImport =
    preview.mcpServers.length === 0 && preview.hooks.length === 0 && preview.plugins.length === 0 &&
    !preview.memory && preview.permissions.allow + preview.permissions.deny === 0;
  const selected =
    servers.size + plugins.size > 0 || hooks || permissions || memory;

  const Check = ({ checked, onChange, label }: { checked: boolean; onChange: () => void; label: string }) => (
    <label className="flex items-center gap-1.5 text-[11px] text-muted">
      <input type="checkbox" checked={checked} onChange={onChange} />
      <span className="min-w-0 break-all">{label}</span>
    </label>
  );

  return (
    <div className="flex flex-col gap-2" data-testid="import-section">
      {liveParts.length > 0 && (
        <div className="flex items-start gap-1.5 text-[11px] leading-5 text-muted">
          <span className="mt-0.5 text-ok"><Icon name="check" size={11} /></span>
          Your Claude Code {liveParts.join(", ")} are already available, read directly from ~/.claude.
        </div>
      )}
      {nothingToImport && <div className="text-[11px] text-faint">Nothing else needs importing.</div>}

      {preview.mcpServers.length > 0 && (
        <div className="flex flex-col gap-1">
          <div className="text-[12px] text-muted">MCP servers</div>
          {preview.mcpServers.map((server) => (
            <div key={server.name}>
              <Check
                checked={servers.has(server.name)}
                onChange={() => toggle(servers, server.name, setServers)}
                label={server.name + " (" + server.scope + ")"}
              />
              {server.secretFields.length > 0 && (
                <div className="ml-5 font-mono text-[10px] text-faint">
                  moves to vault: {server.secretFields.join(", ")}
                </div>
              )}
              {server.problem !== undefined && (
                <div className="ml-5 font-mono text-[10px] text-warn">{server.problem}</div>
              )}
            </div>
          ))}
        </div>
      )}

      {preview.hooks.length > 0 && (
        <div className="flex flex-col gap-1">
          <Check checked={hooks} onChange={() => setHooks(!hooks)} label={"Hooks (" + preview.hooks.length + ")"} />
          {preview.hooks.map((hook, index) => (
            <div key={index} className="ml-5 break-all font-mono text-[10px] text-faint">
              {hook.event}{hook.matcher !== null ? " [" + hook.matcher + "]" : ""}: {hook.command}
            </div>
          ))}
          {preview.skippedHooks.map((note) => (
            <div key={note} className="ml-5 font-mono text-[10px] text-warn">{note}</div>
          ))}
        </div>
      )}

      {preview.permissions.allow + preview.permissions.deny > 0 && (
        <Check
          checked={permissions}
          onChange={() => setPermissions(!permissions)}
          label={"Permission rules (" + preview.permissions.allow + " allow, " + preview.permissions.deny + " deny)"}
        />
      )}

      {preview.memory && (
        <Check checked={memory} onChange={() => setMemory(!memory)} label="Global memory (~/.claude/CLAUDE.md)" />
      )}

      {preview.plugins.length > 0 && (
        <div className="flex flex-col gap-1">
          <div className="text-[12px] text-muted">Plugins</div>
          {preview.plugins.map((plugin) => (
            <Check
              key={plugin.id}
              checked={plugins.has(plugin.id)}
              onChange={() => toggle(plugins, plugin.id, setPlugins)}
              label={plugin.id + (plugin.available ? "" : " (files not found)")}
            />
          ))}
        </div>
      )}

      {!nothingToImport && (
        <button
          type="button"
          className={BUTTON}
          disabled={busy || !selected}
          onClick={apply}
          data-testid="import-apply"
        >
          {busy ? "Importing…" : "Import selected"}
        </button>
      )}
      {notes.map((note) => (
        <div key={note} className="text-[11px] leading-5 text-muted" data-testid="import-note">{note}</div>
      ))}
      <p className="text-[11px] leading-5 text-faint">
        Your Claude Code sign-in is never read or copied. Add a provider key under Providers.
      </p>
    </div>
  );
}
