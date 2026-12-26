/**
 * Center transcript: user turns, collapsible reasoning, prose, and tool cards.
 * Auto-scroll only follows the tail while the reader is already near it.
 */
import { useEffect, useRef, useState } from "react";
import { formatDuration } from "../lib/format";
import { deriveActivity, thinkingLabel } from "../lib/activity";
import { groupWork, workAnchors, type ThinkingPart, type ToolPart, type TranscriptPart, type UserPart } from "../lib/parts";
import { useApp } from "../store/app";
import { useSession } from "../store/session";
import { ActivityGlyph } from "./ActivityGlyph";
import { ToolCard } from "./ToolCard";
import { Icon } from "./icons";
import { Badge, EmptyState } from "./primitives";

export function SessionStream() {
  const parts = useSession((s) => s.parts);
  const detail = useSession((s) => s.detail);
  const loading = useSession((s) => s.loading);
  const error = useSession((s) => s.error);
  const workspace = useApp((s) => s.workspace);
  const density = useApp((s) => s.density);
  const scroller = useRef<HTMLDivElement | null>(null);
  const pinned = useRef(true);
  /** Work lines the user opened, by their steps' lasting ids. */
  const [openWork, setOpenWork] = useState<ReadonlySet<string>>(() => new Set());

  const lastPart = parts[parts.length - 1];
  const tailKey =
    lastPart === undefined
      ? "empty"
      : lastPart.id +
        (lastPart.kind === "text" || lastPart.kind === "thinking" ? ":" + lastPart.text.length : "");

  useEffect(() => {
    const node = scroller.current;
    if (node === null) return;
    if (!pinned.current) return;
    node.scrollTop = node.scrollHeight;
  }, [tailKey, parts.length]);

  const onScroll = (): void => {
    const node = scroller.current;
    if (node === null) return;
    pinned.current = node.scrollHeight - node.scrollTop - node.clientHeight < 140;
  };

  return (
    <div
      ref={scroller}
      onScroll={onScroll}
      className="hs-scroll min-h-0 flex-1 overflow-y-auto"
      data-testid="session-stream"
      aria-live="polite"
      aria-relevant="additions text"
    >
      <div
        className={
          "mx-auto flex w-full max-w-[860px] flex-col gap-2 px-4 " +
          (density === "comfortable" ? "py-4" : "py-3")
        }
      >
        {loading && (
          <div className="py-8 text-center font-mono text-[11px] text-faint">loading session…</div>
        )}

        {error !== null && (
          <div className="rounded-md border border-danger/40 bg-surface px-2 py-1.5 text-[12px] text-danger">
            {error}
          </div>
        )}

        {!loading && parts.length === 0 && error === null && (
          <div className="py-10">
            <EmptyState
              text={detail?.title ?? "New session"}
              hint="Ask for a change, paste context, or type / for commands and @ for files."
            />
          </div>
        )}

        {(() => {
          const items = groupWork(parts);
          return items.map((item, index) =>
            item.kind === "part" ? (
              <PartView key={item.part.id} part={item.part} workspace={workspace?.path ?? null} />
            ) : (
              <WorkGroup
                key={item.id}
                parts={item.parts}
                live={index === items.length - 1}
                workspace={workspace?.path ?? null}
                open={workAnchors(item.parts).some((anchor) => openWork.has(anchor))}
                onToggle={(open) =>
                  setOpenWork((current) => {
                    const next = new Set(current);
                    for (const anchor of workAnchors(item.parts)) {
                      if (open) next.add(anchor);
                      else next.delete(anchor);
                    }
                    return next;
                  })
                }
              />
            ),
          );
        })()}

        <div className="h-2" />
      </div>
    </div>
  );
}

function PartView({ part, workspace }: { part: TranscriptPart; workspace: string | null }) {
  switch (part.kind) {
    case "user":
      return <UserTurn part={part} />;
    case "thinking":
      return <ThinkingBlock part={part} />;
    case "text":
      return (
        <div
          className="whitespace-pre-wrap break-words text-[13px] leading-6 text-fg"
          data-testid="assistant-text"
          data-hs-part="text"
        >
          {part.text}
          {part.live && <span className="hs-caret" />}
        </div>
      );
    case "tool":
      return <ToolCard part={part} workspace={workspace} />;
    case "notice":
      return (
        <div
          className={
            "rounded-sm border px-2 py-1 font-mono text-[11px] " +
            (part.tone === "error"
              ? "border-danger/30 bg-surface text-danger"
              : part.tone === "warn"
                ? "border-warn/30 bg-surface text-warn"
                : "border-line bg-surface text-muted")
          }
          data-hs-part="notice"
        >
          <span className="whitespace-pre-wrap">{part.text}</span>
        </div>
      );
    default:
      return null;
  }
}

/** How long a run of work took, from its first start to its last finish. */
function spanOf(parts: TranscriptPart[], now: number): number {
  let start = Infinity;
  let end = 0;
  for (const p of parts) {
    const s = p.kind === "tool" ? p.startedAt : p.kind === "thinking" ? p.startedAt : undefined;
    const e = p.kind === "tool" ? (p.finishedAt ?? (p.state === "running" ? now : p.startedAt)) : p.kind === "thinking" ? (p.endedAt ?? (p.live ? now : p.startedAt)) : undefined;
    if (s !== undefined) start = Math.min(start, s);
    if (e !== undefined) end = Math.max(end, e);
  }
  return Number.isFinite(start) && end > start ? end - start : 0;
}

/**
 * The work behind a reply, folded into one line: while it runs, what it is doing now with
 * its animation; after, how many steps and how long. Click for every step. Anything that
 * needs the user, such as an approval, opens it by itself.
 */
function WorkGroup({
  parts,
  live,
  workspace,
  open,
  onToggle,
}: {
  parts: TranscriptPart[];
  live: boolean;
  workspace: string | null;
  open: boolean;
  onToggle: (open: boolean) => void;
}) {
  const busy = useSession((s) => s.busy);
  const approvals = useSession((s) => s.approvals.length);
  const questions = useSession((s) => s.questions.length);
  const plans = useSession((s) => s.plans.length);
  const [now, setNow] = useState(() => Date.now());
  const running = live && busy;
  const needsUser = parts.some((p) => p.kind === "tool" && p.state === "waiting");
  useEffect(() => {
    if (!running) return;
    const timer = window.setInterval(() => setNow(Date.now()), 500);
    return () => window.clearInterval(timer);
  }, [running]);
  const tools = parts.filter((p): p is ToolPart => p.kind === "tool");
  const activity = running ? deriveActivity({ parts, busy: true, approvals, questions, plans, workspace }) : null;
  const elapsed = spanOf(parts, now);
  const failed = tools.filter((t) => t.state === "failed" || t.state === "denied").length;
  const steps = tools.length + parts.filter((p) => p.kind === "notice").length;
  const label = activity !== null
    ? (activity.kind === "thinking" ? thinkingLabel(elapsed) : activity.label) + (activity.target !== "" ? " " + activity.target : "")
    : tools.length > 0
      ? [...new Set(tools.map((t) => t.name))].slice(0, 4).join(", ")
      : parts.some((p) => p.kind === "thinking")
        ? "Thought"
        : "Notes";
  const expanded = open || needsUser;
  return (
    <div className="flex flex-col gap-1" data-testid="work-group" data-open={expanded} data-anchor={workAnchors(parts)[0]}>
      <button
        type="button"
        onClick={() => onToggle(!open)}
        aria-expanded={expanded}
        className="flex w-full items-center gap-2 rounded-sm py-0.5 text-left font-mono text-[12px] text-muted hover:text-fg"
        data-testid="work-group-toggle"
      >
        {activity !== null ? (
          <span className="text-accent"><ActivityGlyph kind={activity.kind} size={15} /></span>
        ) : (
          <span className="w-[15px] text-center text-faint">{failed > 0 ? "!" : "✓"}</span>
        )}
        <span className={"min-w-0 truncate " + (activity !== null ? "vel-shimmer" : "")}>{label}</span>
        <span className="shrink-0 text-faint">
          {steps > 0 ? steps + (steps === 1 ? " step" : " steps") : ""}
          {failed > 0 ? " · " + failed + " failed" : ""}
          {elapsed > 0 ? " · " + formatDuration(elapsed) : ""}
        </span>
        <span aria-hidden className="text-faint">{expanded ? "▾" : "▸"}</span>
      </button>
      {expanded && (
        <div className="flex flex-col gap-2 border-l border-line pl-3" data-testid="work-group-body">
          {parts.map((part) => <PartView key={part.id} part={part} workspace={workspace} />)}
        </div>
      )}
    </div>
  );
}

function UserTurn({ part }: { part: UserPart }) {
  const fork = useSession((s) => s.fork);
  const revert = useSession((s) => s.revert);
  const detail = useSession((s) => s.detail);
  const parts = useSession((s) => s.parts);
  const isLastUser = parts.filter((p) => p.kind === "user").at(-1)?.id === part.id;
  const newestCheckpoint = detail?.checkpoints.at(-1);

  return (
    <div className="group/turn relative mt-2" data-hs-part="user" data-testid="user-turn">
      <div className="rounded-md border border-line bg-surface-2/70 px-2.5 py-1.5">
        <div className="mb-1 flex items-center gap-1.5 font-mono text-[10px] uppercase tracking-wide text-faint">
          <Icon name="chevron-right" size={10} />
          you
        </div>
        <div className="whitespace-pre-wrap break-words text-[13px] leading-6 text-fg">
          {part.text}
        </div>
        {part.attachments.length > 0 && (
          <div className="mt-1.5 flex flex-wrap gap-1">
            {part.attachments.map((attachment) => (
              <span
                key={attachment.path + (attachment.lineRange?.join("-") ?? "")}
                className="inline-flex items-center gap-1 rounded-sm border border-line bg-surface px-1.5 py-0.5 font-mono text-[11px] text-muted"
                data-testid="attachment-pill"
              >
                <Icon name={attachment.type === "image" ? "paperclip" : "file"} size={10} />
                {attachment.path}
                {attachment.lineRange !== undefined && (
                  <span className="text-faint">:{attachment.lineRange[0]}-{attachment.lineRange[1]}</span>
                )}
              </span>
            ))}
          </div>
        )}
      </div>

      <div className="absolute -top-2 right-1 hidden items-center gap-1 rounded-sm border border-line bg-surface px-1 py-0.5 group-hover/turn:flex">
        {part.messageId !== null && (
          <button
            type="button"
            onClick={() => void fork(part.messageId as string)}
            className="inline-flex items-center gap-1 px-1 font-mono text-[10px] text-muted hover:text-fg"
            data-testid="fork-turn"
          >
            <Icon name="fork" size={10} />
            Fork from here
          </button>
        )}
        {isLastUser && newestCheckpoint !== undefined && (
          <button
            type="button"
            onClick={() => void revert(newestCheckpoint.ckptId)}
            className="inline-flex items-center gap-1 border-l border-line px-1 font-mono text-[10px] text-muted hover:text-warn"
            data-testid="revert-turn"
          >
            <Icon name="refresh" size={10} />
            Revert last turn
          </button>
        )}
      </div>
    </div>
  );
}

function ThinkingBlock({ part }: { part: ThinkingPart }) {
  const [open, setOpen] = useState(part.live);
  const duration =
    part.endedAt !== undefined && part.startedAt > 0 ? part.endedAt - part.startedAt : undefined;
  const label =
    part.live
      ? "Thinking"
      : duration !== undefined
        ? "Thought for " + formatDuration(duration)
        : "Thoughts";

  return (
    <div
      className="rounded-sm border border-line/70 bg-surface/60"
      data-testid="thinking-block"
      data-hs-part="thinking"
      data-state={part.live ? "live" : "done"}
    >
      <button
        type="button"
        onClick={() => setOpen(!open)}
        className="flex w-full items-center gap-1.5 px-2 py-1 text-left"
        aria-expanded={open}
      >
        {part.live ? (
          <span className="text-accent">
            <ActivityGlyph kind="thinking" size={13} />
          </span>
        ) : (
          <span className="text-faint">
            <Icon name="brain" size={12} />
          </span>
        )}
        <span className="font-mono text-[11px] text-muted">{label}</span>
        {part.live && <Badge tone="accent">live</Badge>}
        <span className="ml-auto text-faint">
          <Icon name={open ? "chevron-up" : "chevron-down"} size={11} />
        </span>
      </button>
      {open && (
        <div className="border-t border-line/60 px-2 py-1">
          <div className="whitespace-pre-wrap break-words text-[12px] italic leading-5 text-faint">
            {part.text}
            {part.live && <span className="hs-caret" />}
          </div>
        </div>
      )}
    </div>
  );
}
