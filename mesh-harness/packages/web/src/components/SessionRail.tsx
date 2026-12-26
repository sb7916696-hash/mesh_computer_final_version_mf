/**
 * Left rail: workspace switcher, `+ New Session`, grouped history with running
 * spinner + fork/delete actions, and the Settings / MCP footer (master §11.1).
 */
import { useMemo, useState } from "react";
import { api } from "../lib/api";
import { basename, dayBucket, relativeTime } from "../lib/format";
import { errorText, useApp, type SessionSummary } from "../store/app";
import { useSession } from "../store/session";
import { Icon } from "./icons";
import { Badge, IconButton, Spinner } from "./primitives";

const GROUPS = ["Today", "Yesterday", "Older"] as const;

/** Starts a session in its own git worktree, so its changes stay on a separate branch. */
function WorktreeButton() {
  const newSession = useApp((s) => s.newSession);
  const [name, setName] = useState<string | null>(null);

  if (name === null) {
    return (
      <button type="button" onClick={() => setName("")} className="text-left font-mono text-[10px] text-faint hover:text-fg" data-testid="new-worktree">
        + in a new git worktree
      </button>
    );
  }
  const clean = name.trim();
  return (
    <input
      autoFocus
      value={name}
      onChange={(event) => setName(event.target.value)}
      onBlur={() => setName(null)}
      onKeyDown={(event) => {
        if (event.key === "Escape") setName(null);
        if (event.key === "Enter" && clean !== "") {
          void newSession(clean);
          setName(null);
        }
      }}
      placeholder="Branch name, then Enter"
      aria-label="Worktree name"
      className="h-6 w-full rounded-sm border border-line bg-surface px-1.5 font-mono text-[11px] text-fg outline-none focus:border-accent"
      data-testid="new-worktree-name"
    />
  );
}

export function SessionRail() {
  const sessions = useApp((s) => s.sessions);
  const activeSessionId = useApp((s) => s.activeSessionId);
  const workspace = useApp((s) => s.workspace);
  const mcpServers = useApp((s) => s.mcpServers);
  const selectSession = useApp((s) => s.selectSession);
  const newSession = useApp((s) => s.newSession);
  const deleteSession = useApp((s) => s.deleteSession);
  const setSettingsOpen = useApp((s) => s.setSettingsOpen);
  const setWorkspaceDialogOpen = useApp((s) => s.setWorkspaceDialogOpen);
  const refreshSessions = useApp((s) => s.refreshSessions);
  const toastNow = useApp((s) => s.toastNow);

  const busyId = useSession((s) => (s.busy ? s.id : null));

  const grouped = useMemo(() => {
    const buckets: Record<string, SessionSummary[]> = { Today: [], Yesterday: [], Older: [] };
    for (const session of sessions) buckets[dayBucket(session.updatedAt)]?.push(session);
    return buckets;
  }, [sessions]);

  const forkLast = async (session: SessionSummary): Promise<void> => {
    try {
      const detail = await api.session(session.id);
      const target = [...detail.messages].reverse().find((m) => m.role === "user");
      if (target === undefined) {
        toastNow("Nothing to fork yet", "warn");
        return;
      }
      const created = await api.fork(session.id, target.id);
      await refreshSessions();
      selectSession(created.id);
    } catch (error) {
      toastNow(errorText(error), "error");
    }
  };

  const runningMcp = mcpServers.filter((s) => s.status === "connected").length;
  const failedMcp = mcpServers.filter((s) => s.status === "error").length;

  return (
    <aside
      className="flex h-full w-[260px] shrink-0 flex-col border-r border-line bg-surface"
      data-testid="session-rail"
    >
      <div className="flex flex-col gap-1 border-b border-line p-2">
        <button
          type="button"
          onClick={() => setWorkspaceDialogOpen(true)}
          className="group flex w-full items-start gap-2 rounded-sm px-1.5 py-1 text-left hover:bg-surface-2"
          data-testid="workspace-switcher"
          title={workspace?.path ?? "Choose workspace"}
        >
          <span className="mt-0.5 text-faint group-hover:text-muted">
            <Icon name="folder" size={14} />
          </span>
          <span className="min-w-0 flex-1">
            <span className="block truncate text-[13px] font-medium text-fg" data-testid="workspace-name">
              {workspace === null ? "…" : basename(workspace.path)}
            </span>
            <span className="flex items-center gap-1.5 text-[11px] text-faint">
              {workspace?.gitBranch !== null && workspace?.gitBranch !== undefined ? (
                <span className="inline-flex items-center gap-0.5">
                  <Icon name="fork" size={10} />
                  {workspace.gitBranch}
                </span>
              ) : (
                <span>no git</span>
              )}
              {workspace?.agentsMd === true && <span>AGENTS.md</span>}
            </span>
          </span>
          <span className="mt-0.5 text-faint">
            <Icon name="chevrons-up-down" size={12} />
          </span>
        </button>

        <button
          type="button"
          onClick={() => void newSession()}
          className="flex h-7 items-center justify-center gap-1.5 rounded-sm border border-line bg-surface-2 text-[12px] text-fg transition-colors hover:border-line-strong hover:bg-surface-3"
          data-testid="new-session"
        >
          <Icon name="plus" size={13} />
          New Session
          <span className="ml-1 text-[10px] text-faint">Ctrl+N</span>
        </button>
        <WorktreeButton />
      </div>

      <div className="hs-scroll min-h-0 flex-1 overflow-y-auto px-1.5 py-1.5">
        {sessions.length === 0 && (
          <div className="px-2 py-3 text-[12px] text-faint">No sessions in this workspace yet.</div>
        )}
        {GROUPS.map((group) => {
          const items = grouped[group] ?? [];
          if (items.length === 0) return null;
          return (
            <section key={group} className="mb-2">
              <h2 className="px-1.5 pb-1 pt-1 font-mono text-[10px] uppercase tracking-wider text-faint">
                {group}
              </h2>
              <ul className="flex flex-col gap-0.5">
                {items.map((session) => {
                  const active = session.id === activeSessionId;
                  const running = session.id === busyId;
                  return (
                    <li key={session.id} className="group/row relative">
                      <button
                        type="button"
                        onClick={() => selectSession(session.id)}
                        data-testid="session-row"
                        data-session-id={session.id}
                        data-active={active ? "true" : "false"}
                        className={
                          "flex w-full items-center gap-1.5 rounded-sm px-1.5 py-1 text-left transition-colors " +
                          (active ? "bg-surface-3 text-fg" : "text-muted hover:bg-surface-2 hover:text-fg")
                        }
                      >
                        <span className="flex h-4 w-4 shrink-0 items-center justify-center text-faint">
                          {running ? <Spinner size={11} /> : <Icon name="code" size={12} />}
                        </span>
                        <span className="min-w-0 flex-1">
                          <span className="block truncate text-[12px]">
                            {session.title ?? "Untitled session"}
                          </span>
                          <span className="block truncate font-mono text-[10px] text-faint">
                            {relativeTime(session.updatedAt)}
                            {session.costUsd !== null && session.costUsd > 0
                              ? " · $" + session.costUsd.toFixed(3)
                              : ""}
                          </span>
                        </span>
                      </button>
                      <span className="absolute right-1 top-1 hidden items-center gap-0.5 rounded-sm bg-surface-3 px-0.5 group-hover/row:flex">
                        <IconButton
                          icon="fork"
                          label="Fork session from its last turn"
                          size={12}
                          className="h-5 w-5"
                          onClick={() => void forkLast(session)}
                          data-testid="rail-fork"
                        />
                        <IconButton
                          icon="trash"
                          label="Delete session"
                          size={12}
                          className="h-5 w-5 hover:text-danger"
                          onClick={() => void deleteSession(session.id)}
                          data-testid="rail-delete"
                        />
                      </span>
                    </li>
                  );
                })}
              </ul>
            </section>
          );
        })}
      </div>

      <div className="flex flex-col gap-1 border-t border-line p-2">
        <button
          type="button"
          onClick={() => setSettingsOpen(true)}
          className="flex h-7 items-center gap-2 rounded-sm px-1.5 text-[12px] text-muted hover:bg-surface-2 hover:text-fg"
          data-testid="open-settings"
        >
          <Icon name="settings" size={13} />
          Settings
        </button>
        <button
          type="button"
          onClick={() => setSettingsOpen(true)}
          className="flex h-7 items-center gap-2 rounded-sm px-1.5 text-[12px] text-muted hover:bg-surface-2 hover:text-fg"
          data-testid="mcp-status"
        >
          <Icon name="shield" size={13} />
          <span className="flex-1 text-left">MCP</span>
          {failedMcp > 0 ? (
            <Badge tone="danger">{failedMcp} error</Badge>
          ) : (
            <Badge tone={runningMcp > 0 ? "ok" : "neutral"}>
              {runningMcp}/{mcpServers.length}
            </Badge>
          )}
        </button>
      </div>
    </aside>
  );
}
