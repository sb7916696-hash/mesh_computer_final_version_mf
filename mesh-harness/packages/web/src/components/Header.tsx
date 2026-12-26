/**
 * Top bar: inline-editable title, workspace + branch badge, context-window pill
 * (click to compact), running cost, and the checkpoint revert menu.
 */
import { useEffect, useRef, useState } from "react";
import { formatClock, formatCost, formatTokens, percent } from "../lib/format";
import { useApp } from "../store/app";
import { useSession } from "../store/session";
import { Icon } from "./icons";
import { Badge, IconButton } from "./primitives";

export function Header() {
  const railOpen = useApp((s) => s.railOpen);
  const toggleRail = useApp((s) => s.toggleRail);
  const inspectorOpen = useApp((s) => s.inspectorOpen);
  const toggleInspector = useApp((s) => s.toggleInspector);
  const theme = useApp((s) => s.theme);
  const toggleTheme = useApp((s) => s.toggleTheme);
  const providers = useApp((s) => s.providers);
  const workspace = useApp((s) => s.workspace);
  const workPanel = useApp((s) => s.workPanel);
  const setWorkPanel = useApp((s) => s.setWorkPanel);
  const trust = useApp((s) => s.trust);
  const setTrustDialogOpen = useApp((s) => s.setTrustDialogOpen);

  const detail = useSession((s) => s.detail);
  const usage = useSession((s) => s.usage);
  const contextBudget = useSession((s) => s.contextBudget);
  const connection = useSession((s) => s.connection);
  const compact = useSession((s) => s.compact);
  const revert = useSession((s) => s.revert);
  const setTitle = useSession((s) => s.setTitle);

  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState("");
  const [revertOpen, setRevertOpen] = useState(false);
  const revertRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!revertOpen) return;
    const onDown = (event: MouseEvent): void => {
      if (revertRef.current !== null && !revertRef.current.contains(event.target as Node)) {
        setRevertOpen(false);
      }
    };
    window.addEventListener("mousedown", onDown);
    return () => window.removeEventListener("mousedown", onDown);
  }, [revertOpen]);

  const provider = providers.find((p) => p.id === detail?.providerId);
  const model = provider?.models.find((m) => m.id === detail?.modelId);

  // A reading of 0 means the window is unknown, so the model's own window stands in.
  const contextWindow = contextBudget !== null && contextBudget.contextWindow > 0 ? contextBudget.contextWindow : model?.contextWindow ?? 0;
  // What the model holds now. The session's running token total is not that: it counts every request.
  const used = contextBudget?.estimatedTokens ?? 0;
  const pct = contextWindow > 0 ? percent(used, contextWindow) : 0;

  const commitTitle = (): void => {
    setEditing(false);
    const next = draft.trim();
    if (next !== "" && next !== detail?.title) void setTitle(next);
  };

  return (
    <header
      className="flex h-11 shrink-0 items-center gap-2 border-b border-line bg-surface px-2"
      data-testid="top-header"
    >
      {!railOpen && (
        <IconButton icon="panel-left" label="Show session rail" onClick={toggleRail} />
      )}

      <div className="min-w-0 flex-1">
        {editing ? (
          <input
            autoFocus
            value={draft}
            onChange={(event) => setDraft(event.target.value)}
            onBlur={commitTitle}
            onKeyDown={(event) => {
              if (event.key === "Enter") {
                event.preventDefault();
                commitTitle();
              } else if (event.key === "Escape") {
                event.preventDefault();
                setEditing(false);
              }
            }}
            className="w-full rounded-sm border border-line bg-surface-2 px-1.5 py-0.5 text-[13px] text-fg outline-none focus:border-accent"
            data-testid="title-input"
            aria-label="Session title"
          />
        ) : (
          <button
            type="button"
            onClick={() => {
              setDraft(detail?.title ?? "");
              setEditing(true);
            }}
            className="max-w-full truncate rounded-sm px-1 text-left text-[13px] font-medium text-fg hover:bg-surface-2"
            title="Rename session"
            data-testid="session-title"
          >
            {detail?.title ?? "Untitled session"}
          </button>
        )}
        <div className="flex items-center gap-1.5 truncate px-1 font-mono text-[10px] text-faint">
          <span className="truncate" title={workspace?.path}>
            {workspace?.path ?? ""}
          </span>
          {workspace?.gitBranch != null && (
            <span className="inline-flex items-center gap-0.5 text-muted">
              <Icon name="fork" size={9} />
              {workspace.gitBranch}
            </span>
          )}
          {workspace?.gitStatus !== null && workspace?.gitStatus !== undefined && (
            <span className="text-warn">±{workspace.gitStatus}</span>
          )}
        </div>
      </div>

      {(trust?.state === "untrusted" || trust?.state === "changed") && (
        <button
          type="button"
          onClick={() => setTrustDialogOpen(true)}
          className="inline-flex h-6 shrink-0 items-center gap-1 rounded-sm border border-warn/40 px-1.5 font-mono text-[10px] text-warn hover:bg-warn/10"
          title="This folder's hooks, MCP servers and rules are off. Click to review them."
          data-testid="trust-badge"
        >
          <Icon name="shield" size={10} />
          Restricted
        </button>
      )}

      {connection !== "open" && (
        <Badge tone="warn" testId="connection-badge">
          {connection === "connecting" ? "connecting" : "reconnecting"}
        </Badge>
      )}

      <button
        type="button"
        onClick={() => void compact()}
        title="Context window usage — click to compact"
        className="group flex items-center gap-1.5 rounded-sm border border-line bg-surface-2 px-1.5 py-0.5 font-mono text-[10px] text-muted hover:border-line-strong hover:text-fg"
        data-testid="usage-pill"
      >
        <span>
          {formatTokens(used)}
          {contextWindow > 0 ? " / " + formatTokens(contextWindow) : ""}
        </span>
        <span className="relative h-1 w-10 overflow-hidden rounded-full bg-surface-3">
          <span
            className={
              "absolute inset-y-0 left-0 rounded-full " +
              (pct > 85 ? "bg-danger" : pct > 65 ? "bg-warn" : "bg-accent")
            }
            style={{ width: Math.max(2, pct) + "%" }}
          />
        </span>
        <span>{pct}%</span>
      </button>

      <span
        className="rounded-sm border border-line bg-surface-2 px-1.5 py-0.5 font-mono text-[10px] text-muted"
        data-testid="session-cost"
        title="Running session cost"
      >
        {formatCost(usage.costUsd)}
      </span>

      <div className="relative" ref={revertRef}>
        <button
          type="button"
          onClick={() => setRevertOpen(!revertOpen)}
          disabled={(detail?.checkpoints.length ?? 0) === 0}
          className="inline-flex h-6 items-center gap-1 rounded-sm border border-line bg-surface-2 px-1.5 font-mono text-[10px] text-muted hover:text-fg disabled:opacity-40"
          data-testid="checkpoints-button"
          title="Revert to a checkpoint"
        >
          <Icon name="refresh" size={10} />
          Checkpoints
          <span className="text-faint">{detail?.checkpoints.length ?? 0}</span>
        </button>
        {revertOpen && (
          <div
            className="hs-scroll absolute right-0 top-7 z-30 max-h-72 w-64 overflow-y-auto rounded-md border border-line bg-surface p-1 shadow-lg"
            data-testid="checkpoints-menu"
          >
            {[...(detail?.checkpoints ?? [])].reverse().map((checkpoint) => (
              <button
                key={checkpoint.ckptId}
                type="button"
                onClick={() => {
                  setRevertOpen(false);
                  void revert(checkpoint.ckptId);
                }}
                className="flex w-full items-center gap-2 rounded-sm px-1.5 py-1 text-left hover:bg-surface-2"
              >
                <Icon name="clock" size={11} />
                <span className="flex-1 font-mono text-[11px] text-muted">
                  {formatClock(checkpoint.createdAt)}
                </span>
                <span className="font-mono text-[10px] text-faint">{checkpoint.files} files</span>
              </button>
            ))}
          </div>
        )}
      </div>

      <IconButton
        icon="terminal"
        label="Toggle terminal (Ctrl+`)"
        active={workPanel === "terminal"}
        onClick={() => setWorkPanel(workPanel === "terminal" ? null : "terminal")}
        data-testid="toggle-terminal"
      />
      <IconButton
        icon="globe"
        label="Toggle browser"
        active={workPanel === "browser"}
        onClick={() => setWorkPanel(workPanel === "browser" ? null : "browser")}
        data-testid="toggle-browser"
      />
      <IconButton
        icon={theme === "dark" ? "sun" : "moon"}
        label={theme === "dark" ? "Switch to light theme" : "Switch to dark theme"}
        onClick={toggleTheme}
        data-testid="theme-toggle"
      />
      <IconButton
        icon="panel-right"
        label="Toggle inspector"
        active={inspectorOpen}
        onClick={toggleInspector}
        data-testid="toggle-inspector"
      />
      {railOpen && (
        <IconButton icon="panel-left" label="Hide session rail" active onClick={toggleRail} />
      )}
    </header>
  );
}
