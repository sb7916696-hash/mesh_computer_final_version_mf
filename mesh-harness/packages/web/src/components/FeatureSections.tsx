/**
 * Settings for how the agent behaves: output style, its notes, keyboard shortcuts
 * and scheduled tasks. Also the status line and the crash screen.
 */
import { Component, useCallback, useEffect, useState, type ErrorInfo, type ReactNode } from "react";
import type { GlobalHomeResponse, MemoryResponse, OutputStylesResponse, ScheduleView } from "@harness-studio/shared";
import { api } from "../lib/api";
import { DEFAULT_SHORTCUTS, SHORTCUT_LABELS, comboFromEvent, currentShortcuts, setShortcuts, type ShortcutAction } from "../lib/keybindings";
import { errorText, pickDefaultModel, pickDefaultProvider, useApp } from "../store/app";
import { useSession } from "../store/session";
import { Badge, Divider } from "./primitives";

const INPUT =
  "h-6 w-full min-w-0 rounded-sm border border-line bg-surface px-1.5 font-mono text-[11px] text-fg outline-none focus:border-accent";
const BUTTON =
  "h-6 shrink-0 rounded-sm border border-line bg-surface-2 px-2 text-[11px] text-muted hover:text-fg disabled:opacity-40";
const ROW = "rounded-sm border border-line bg-surface-2/50 p-1.5";
const LINK = "font-mono text-[10px] text-muted hover:text-fg";

export function OutputStyleField() {
  const toastNow = useApp((s) => s.toastNow);
  const [data, setData] = useState<OutputStylesResponse | null>(null);

  useEffect(() => {
    api.outputStyles().then(setData).catch((error: unknown) => toastNow(errorText(error), "error"));
  }, [toastNow]);

  const choose = (id: string): void => {
    api
      .saveUserSettings({ outputStyle: id })
      .then(() => {
        setData((current) => (current !== null ? { ...current, selected: id } : current));
        toastNow("Output style applies to new sessions", "info");
      })
      .catch((error: unknown) => toastNow(errorText(error), "error"));
  };

  const selected = data?.styles.find((s) => s.id === data.selected);
  return (
    <div className="flex flex-col gap-1">
      <label className="flex items-center justify-between gap-2">
        <span className="text-[12px] text-muted">Output style</span>
        <select
          value={data?.selected ?? "default"}
          onChange={(event) => choose(event.target.value)}
          className={INPUT + " w-auto"}
          data-testid="output-style"
        >
          {(data?.styles ?? []).map((style) => (
            <option key={style.id} value={style.id}>{style.name}</option>
          ))}
        </select>
      </label>
      {selected !== undefined && selected.description !== "" && (
        <p className="text-[11px] leading-5 text-faint">{selected.description}</p>
      )}
    </div>
  );
}

/** Where everything global is kept, so the user can find it, back it up or edit it by hand. */
export function GlobalHomeField() {
  const [home, setHome] = useState<GlobalHomeResponse | null>(null);
  useEffect(() => {
    void api.globalHome().then(setHome).catch(() => setHome(null));
  }, []);
  if (home === null) return null;
  return (
    <div data-testid="global-home" className="flex flex-col gap-1">
      <span className="text-[12px] text-muted">Global folder</span>
      <p className="text-[11px] leading-5 text-faint">
        Used in every folder: settings, providers, MCP servers, skills, agents, commands, plugins and sessions. API keys stay in your system's secure key store.
      </p>
      <code className="break-all rounded-sm border border-line px-2 py-1 text-[11px] text-muted" data-testid="global-home-path">
        {home.home}
      </code>
    </div>
  );
}

export function MemoryField() {
  const toastNow = useApp((s) => s.toastNow);
  const [data, setData] = useState<MemoryResponse | null>(null);
  const [open, setOpen] = useState(false);

  const load = useCallback(() => {
    api.memory().then(setData).catch((error: unknown) => toastNow(errorText(error), "error"));
  }, [toastNow]);
  useEffect(load, [load]);

  const toggle = (): void => {
    const next = data?.enabled !== true;
    api
      .saveUserSettings({ autoMemory: next })
      .then(load)
      .catch((error: unknown) => toastNow(errorText(error), "error"));
  };

  const clear = (): void => {
    api
      .clearMemory()
      .then(() => {
        toastNow("Notes cleared", "info");
        load();
      })
      .catch((error: unknown) => toastNow(errorText(error), "error"));
  };

  const count = data?.notes.length ?? 0;
  return (
    <div className="flex flex-col gap-1" data-testid="memory-field">
      <div className="flex items-center justify-between gap-2">
        <span className="text-[12px] text-muted">Agent&apos;s notes</span>
        <span className="flex items-center gap-2">
          {count > 0 && (
            <button type="button" className={LINK} onClick={() => setOpen(!open)} aria-expanded={open}>
              {open ? "hide" : "show " + count}
            </button>
          )}
          <button
            type="button"
            role="switch"
            aria-checked={data?.enabled === true}
            disabled={data === null}
            onClick={toggle}
            className={"h-6 rounded-sm border px-2 text-[11px] " + (data?.enabled === true ? "border-accent/50 text-fg" : "border-line text-muted hover:text-fg")}
            data-testid="memory-toggle"
          >
            {data?.enabled === true ? "On" : "Off"}
          </button>
        </span>
      </div>
      <p className="text-[11px] leading-5 text-faint">
        Lets the agent save short notes about this project for its later sessions, on this PC only.
      </p>
      {open && (
        <div className={ROW}>
          {data?.notes.map((note, index) => (
            <div key={index} className="break-words text-[11px] leading-5 text-muted">{note}</div>
          ))}
          <button type="button" className="mt-1 font-mono text-[10px] text-muted hover:text-danger" onClick={clear}>
            clear all
          </button>
        </div>
      )}
    </div>
  );
}

export function ShortcutsField() {
  const toastNow = useApp((s) => s.toastNow);
  const [shortcuts, setLocal] = useState(currentShortcuts());
  const [recording, setRecording] = useState<ShortcutAction | null>(null);

  const save = (next: Record<ShortcutAction, string>): void => {
    setLocal(next);
    setShortcuts(next);
    api.saveUserSettings({ keybindings: next }).catch((error: unknown) => toastNow(errorText(error), "error"));
  };

  return (
    <div className="flex flex-col gap-1" data-testid="shortcuts-field">
      <div className="text-[12px] text-muted">Keyboard shortcuts</div>
      {(Object.keys(SHORTCUT_LABELS) as ShortcutAction[]).map((action) => (
        <div key={action} className="flex items-center justify-between gap-2">
          <span className="text-[11px] text-faint">{SHORTCUT_LABELS[action]}</span>
          <button
            type="button"
            className={"h-6 min-w-[86px] rounded-sm border px-1.5 font-mono text-[10px] " + (recording === action ? "border-accent text-fg" : "border-line text-muted hover:text-fg")}
            onClick={() => setRecording(action)}
            onBlur={() => setRecording(null)}
            onKeyDown={(event) => {
              if (recording !== action) return;
              event.preventDefault();
              event.stopPropagation();
              if (event.key === "Escape") {
                setRecording(null);
                return;
              }
              const combo = comboFromEvent(event.nativeEvent);
              if (combo === null) return;
              if (!combo.includes("ctrl") && !combo.includes("alt")) {
                toastNow("A shortcut needs Ctrl or Alt, so it can't get in the way of typing", "warn");
                return;
              }
              save({ ...shortcuts, [action]: combo });
              setRecording(null);
            }}
            data-testid={"shortcut-" + action}
          >
            {recording === action ? "press keys…" : shortcuts[action]}
          </button>
        </div>
      ))}
      <button type="button" className={"self-start " + LINK} onClick={() => save({ ...DEFAULT_SHORTCUTS })}>
        reset to defaults
      </button>
    </div>
  );
}

function when(at: number | null): string {
  return at === null ? "never" : new Date(at).toLocaleString();
}

export function SchedulesSection() {
  const toastNow = useApp((s) => s.toastNow);
  const providers = useApp((s) => s.providers);
  const selectSession = useApp((s) => s.selectSession);
  const refreshSessions = useApp((s) => s.refreshSessions);
  const [tasks, setTasks] = useState<ScheduleView[] | null>(null);
  const [name, setName] = useState("");
  const [prompt, setPrompt] = useState("");
  const [schedule, setSchedule] = useState("daily 09:00");

  const load = useCallback(() => {
    api.schedules().then((res) => setTasks(res.tasks)).catch((error: unknown) => toastNow(errorText(error), "error"));
  }, [toastNow]);
  useEffect(load, [load]);

  const run = (work: Promise<unknown>, done?: string): void => {
    work
      .then(() => {
        if (done !== undefined) toastNow(done, "info");
        load();
      })
      .catch((error: unknown) => toastNow(errorText(error), "error"));
  };

  const add = (): void => {
    const provider = pickDefaultProvider(providers);
    run(
      api
        .addSchedule({
          name: name.trim(),
          prompt: prompt.trim(),
          schedule: schedule.trim(),
          providerId: provider?.id ?? null,
          modelId: provider !== null ? pickDefaultModel(provider) : null,
        })
        .then(() => {
          setName("");
          setPrompt("");
        }),
      "Scheduled",
    );
  };

  return (
    <div className="flex flex-col gap-2" data-testid="schedules-section">
      <p className="text-[11px] leading-5 text-faint">
        Runs a prompt on a schedule in this folder, as a new session. It only runs while THE-VEL is open. If a run needs
        your approval, it waits for you.
      </p>
      {tasks?.length === 0 && <div className="text-[11px] text-faint">Nothing scheduled.</div>}
      {tasks?.map((task) => (
        <div key={task.id} className={ROW} data-testid={"schedule-" + task.id}>
          <div className="flex items-center gap-1.5">
            <span className="min-w-0 truncate text-[12px] text-fg">{task.name}</span>
            <Badge tone={task.enabled ? "ok" : "neutral"}>{task.enabled ? task.schedule : "paused"}</Badge>
            <button
              type="button"
              className={"ml-auto " + LINK}
              onClick={() =>
                run(
                  api.runSchedule(task.id).then(async (updated) => {
                    await refreshSessions();
                    if (updated.lastSessionId !== null) selectSession(updated.lastSessionId);
                  }),
                )
              }
            >
              run now
            </button>
            <button type="button" className={LINK} onClick={() => run(api.setScheduleEnabled(task.id, !task.enabled))}>
              {task.enabled ? "pause" : "resume"}
            </button>
            <button type="button" className="font-mono text-[10px] text-muted hover:text-danger" onClick={() => run(api.deleteSchedule(task.id))}>
              remove
            </button>
          </div>
          <div className="mt-0.5 line-clamp-2 text-[10px] leading-4 text-faint">{task.prompt}</div>
          <div className="mt-0.5 font-mono text-[10px] text-faint">
            {task.enabled ? "next " + when(task.nextRunAt) + " · " : ""}last {when(task.lastRunAt)}
          </div>
        </div>
      ))}

      <Divider />
      <div className="text-[12px] text-muted">Add a task</div>
      <input value={name} onChange={(event) => setName(event.target.value)} placeholder="Name" aria-label="Task name" className={INPUT} data-testid="schedule-name" />
      <textarea
        value={prompt}
        onChange={(event) => setPrompt(event.target.value)}
        placeholder="What should the agent do?"
        aria-label="What the agent should do"
        rows={3}
        className="hs-scroll w-full resize-y rounded-sm border border-line bg-surface p-1.5 font-mono text-[11px] text-fg outline-none focus:border-accent"
        data-testid="schedule-prompt"
      />
      <input
        value={schedule}
        onChange={(event) => setSchedule(event.target.value)}
        placeholder="every 30m, daily 09:00, or a cron line"
        aria-label="Schedule"
        className={INPUT}
        data-testid="schedule-when"
      />
      <button type="button" className={BUTTON} disabled={name.trim() === "" || prompt.trim() === "" || schedule.trim() === ""} onClick={add} data-testid="schedule-add">
        Schedule it
      </button>
    </div>
  );
}

/** The user's own status line, refreshed when a turn ends. Renders nothing without one. */
export function StatusLine() {
  const sessionId = useApp((s) => s.activeSessionId);
  const busy = useSession((s) => s.busy);
  const [text, setText] = useState<string | null>(null);

  useEffect(() => {
    if (sessionId === null || busy) return;
    let live = true;
    api
      .statusLine(sessionId)
      .then((res) => {
        if (live) setText(res.text);
      })
      .catch(() => {
        if (live) setText(null);
      });
    return () => {
      live = false;
    };
  }, [sessionId, busy]);

  if (text === null) return null;
  return (
    <div className="mx-auto w-full max-w-[860px] truncate px-4 pt-1 font-mono text-[11px] text-faint" data-testid="status-line">
      {text}
    </div>
  );
}

/** Keeps a rendering bug from leaving a blank page: says what happened and offers a reload. */
export class ErrorBoundary extends Component<{ children: ReactNode }, { failed: string | null }> {
  override state = { failed: null as string | null };

  static getDerivedStateFromError(error: unknown): { failed: string } {
    return { failed: error instanceof Error ? error.message : String(error) };
  }

  override componentDidCatch(error: unknown, info: ErrorInfo): void {
    console.error("THE-VEL UI crashed", error, info.componentStack);
  }

  override render(): ReactNode {
    if (this.state.failed === null) return this.props.children;
    return (
      <div role="alert" className="flex h-full flex-col items-center justify-center gap-2 p-6 text-center" data-testid="crash-screen">
        <div className="text-[13px] text-danger">Something went wrong on this screen.</div>
        <div className="max-w-md break-words font-mono text-[11px] text-faint">{this.state.failed}</div>
        <div className="text-[11px] text-muted">Your sessions and files are safe. Reloading usually fixes it.</div>
        <button type="button" onClick={() => window.location.reload()} className="mt-1 rounded-sm border border-line bg-surface-2 px-2 py-1 text-[11px] text-muted hover:text-fg">
          Reload
        </button>
      </div>
    );
  }
}
