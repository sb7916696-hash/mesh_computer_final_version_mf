/**
 * OpenCode-style status line, docked just above the composer: the agent, the
 * exact model and provider handling this chat, and how long the run took.
 * Clicking it opens the model picker, so the current model is one click away.
 */
import { useEffect, useState } from "react";
import { formatDuration } from "../lib/format";
import { useApp } from "../store/app";
import { useSession } from "../store/session";

export function ChatStatusLine() {
  const providers = useApp((s) => s.providers);
  const setModelPickerOpen = useApp((s) => s.setModelPickerOpen);
  const detail = useSession((s) => s.detail);
  const busy = useSession((s) => s.busy);
  const turnStartedAt = useSession((s) => s.turnStartedAt);
  const lastTurnMs = useSession((s) => s.lastTurnMs);
  const [now, setNow] = useState(() => Date.now());

  useEffect(() => {
    if (!busy) return;
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [busy]);

  if (detail === null) return null;

  const provider = providers.find((p) => p.id === detail.providerId);
  const model = provider?.models.find((m) => m.id === detail.modelId);

  const agentLabel =
    detail.agentName === "plan" ? "Plan" : detail.agentName === "explore" ? "Explore" : "Build";
  const modelLabel = model?.displayName ?? model?.id ?? detail.modelId ?? "no model";
  const providerLabel = provider?.displayName ?? detail.providerId ?? "no provider";
  const elapsed = busy
    ? turnStartedAt === null
      ? 0
      : Math.max(0, now - turnStartedAt)
    : (lastTurnMs ?? 0);

  return (
    <div
      className="mx-auto flex w-full max-w-[860px] items-center gap-2 px-4 pb-1 font-mono text-[11px] text-faint"
      data-testid="chat-status-line"
      data-provider={detail.providerId ?? ""}
      data-model={detail.modelId ?? ""}
    >
      {/*
        The model and provider are the answer to "what is running this chat", so
        they wrap onto a second line in a narrow column instead of being cut off.
      */}
      <button
        type="button"
        onClick={() => setModelPickerOpen(true)}
        title={
          "This chat is running on " + modelLabel + " from " + providerLabel +
          "\nprovider: " + detail.providerId +
          "\nmodel: " + detail.modelId +
          "\nClick to switch (Ctrl+M)"
        }
        className="group inline-flex min-w-0 flex-wrap items-center gap-x-1.5 gap-y-0.5 rounded-sm px-0.5 py-0.5 text-left hover:bg-surface-2"
        data-testid="chat-status-model"
      >
        <span className="inline-flex min-w-0 items-center gap-1.5 whitespace-nowrap">
          <span
            className={
              "h-1.5 w-1.5 shrink-0 rounded-full " + (busy ? "animate-pulse bg-accent" : "bg-ok/70")
            }
            aria-hidden
          />
          <span className="text-fg">{agentLabel}</span>
        </span>
        <span className="inline-flex min-w-0 items-center gap-1.5">
          <span className="shrink-0 text-line-strong">{"\u00b7"}</span>
          <span className="break-words text-fg">{modelLabel}</span>
        </span>
        <span className="inline-flex min-w-0 items-center gap-1.5">
          <span className="shrink-0 text-line-strong">{"\u00b7"}</span>
          <span className="break-words text-muted">{providerLabel}</span>
        </span>
      </button>
      <span className="ml-auto shrink-0 tabular-nums" data-testid="chat-status-elapsed">
        {busy ? "working" + (elapsed >= 1000 ? " \u00b7 " + formatDuration(elapsed) : "") : formatDuration(elapsed)}
      </span>
    </div>
  );
}
