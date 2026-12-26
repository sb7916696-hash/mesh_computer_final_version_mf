/**
 * The signature one-line tool card (master §11.1): icon + tool name + primary
 * target + diff stats + duration + status badge, expanding into a per-tool body.
 */
import { useMemo, useState } from "react";
import { activityKindForTool } from "../lib/activity";
import { formatDuration, formatTokens } from "../lib/format";
import { isDiffTool } from "../lib/diff";
import { primaryTarget, targetFromPartialArgs, toolKind, toolMeta, type ToolKind } from "../lib/tool-meta";
import type { ToolPart, TranscriptPart } from "../lib/parts";
import { useSession } from "../store/session";
import { ActivityGlyph } from "./ActivityGlyph";
import { DiffView } from "./DiffView";
import { Icon, type IconName } from "./icons";
import { Spinner } from "./primitives";

const KIND_ICON: Record<ToolKind, IconName> = {
  file: "file",
  terminal: "terminal",
  search: "search",
  globe: "globe",
  task: "task",
  todo: "list",
  question: "help",
  step: "sparkle",
  generic: "code",
};

function statusTone(state: ToolPart["state"]): {
  label: string;
  className: string;
} {
  switch (state) {
    case "streaming":
      return { label: "input", className: "text-faint" };
    case "waiting":
      return { label: "approval", className: "text-warn" };
    case "running":
      return { label: "running", className: "text-accent" };
    case "done":
      return { label: "done", className: "text-ok" };
    case "failed":
      return { label: "error", className: "text-danger" };
    case "cancelled":
      return { label: "stopped", className: "text-faint" };
    case "denied":
      return { label: "denied", className: "text-danger" };
    default:
      return { label: state, className: "text-faint" };
  }
}

export function ToolCard({ part, workspace }: { part: ToolPart; workspace: string | null }) {
  const busy = useSession((s) => s.busy);
  const abort = useSession((s) => s.abort);
  const kind = toolKind(part.name);
  const target = primaryTarget(part.name, part.input, workspace) || targetFromPartialArgs(part.rawArgs, workspace);
  const meta = toolMeta(part.name, part.input);
  const status = statusTone(part.state);
  const duration =
    part.startedAt !== undefined && part.finishedAt !== undefined
      ? part.finishedAt - part.startedAt
      : undefined;

  // Per spec 16: running Bash/Task open by default, finished cards stay collapsed
  // unless they errored. A manual toggle always wins afterwards.
  const [manual, setManual] = useState<boolean | null>(null);
  const autoOpen =
    part.state === "failed" ||
    part.state === "denied" ||
    ((part.state === "running" || part.state === "waiting") &&
      (kind === "terminal" || kind === "task"));
  const open = manual ?? autoOpen;

  const headerMeta = useMemo(() => {
    const out: string[] = [];
    if (part.diff !== null && (part.diff.added > 0 || part.diff.removed > 0)) {
      out.push("+" + part.diff.added + " −" + part.diff.removed);
    }
    if (duration !== undefined) out.push(formatDuration(duration));
    out.push(...meta);
    return out;
  }, [part.diff, duration, meta]);

  return (
    <div
      className={
        "group/tool overflow-hidden rounded-md border bg-surface transition-colors " +
        (part.state === "failed" || part.state === "denied"
          ? "border-danger/40"
          : part.state === "waiting"
            ? "border-warn/40"
            : "border-line hover:border-line-strong")
      }
      data-testid="tool-card"
      data-hs-part="tool"
      data-hs-tool={part.name}
      data-hs-state={part.state}
    >
      <button
        type="button"
        onClick={() => setManual(!open)}
        aria-expanded={open}
        className="flex w-full items-center gap-1.5 px-2 py-1 text-left"
        title={open ? "Collapse tool output" : "Expand tool output"}
      >
        {part.state === "running" || part.state === "streaming" ? (
          <span className="text-accent" data-testid="tool-activity">
            <ActivityGlyph kind={activityKindForTool(part.name)} size={14} />
          </span>
        ) : (
          <span className="text-faint">
            <Icon name={KIND_ICON[kind]} size={13} />
          </span>
        )}
        <span className="shrink-0 font-mono text-[12px] text-fg">{part.name}</span>
        <span className="min-w-0 truncate font-mono text-[11px] text-muted" data-testid="tool-target">
          {target === "" ? <span className="text-faint">…</span> : target}
        </span>
        <span className="ml-auto flex shrink-0 items-center gap-2 font-mono text-[10px] text-faint">
          {headerMeta.map((item) => (
            <span key={item} className={item.startsWith("+") ? "text-add-fg" : ""}>
              {item}
            </span>
          ))}
          <span className={"flex items-center gap-1 " + status.className} data-testid="tool-status">
            {part.state === "running" && <Spinner size={10} />}
            {status.label}
          </span>
          <span className="text-faint opacity-60 group-hover/tool:opacity-100">
            <Icon name={open ? "chevron-up" : "chevron-down"} size={12} />
          </span>
        </span>
      </button>

      {open && (
        <div className="border-t border-line" data-testid="tool-body">
          {part.state === "streaming" && (
            <div className="px-2 py-1.5 font-mono text-[11px] text-faint">
              assembling input<span className="hs-pulse">…</span>
              {part.rawArgs !== "" && (
                <pre className="hs-pre mt-1 max-h-24 overflow-hidden text-[11px] text-muted">
                  {part.rawArgs.slice(0, 400)}
                </pre>
              )}
            </div>
          )}

          {part.state === "waiting" && (
            <div className="flex items-center gap-1.5 px-2 py-1.5 text-[11px] text-warn">
              <Icon name="shield" size={12} />
              waiting for approval
            </div>
          )}

          {part.diff !== null && part.diff.rows.length > 0 && part.state !== "streaming" && (
            <DiffView diff={part.diff} />
          )}

          {kind === "task" && (
            <SubagentTimeline part={part} workspace={workspace} />
          )}

          {kind === "terminal" ? (
            <div className="px-2 py-1.5">
              <div className="flex items-center gap-2 font-mono text-[11px] text-muted">
                <span className="text-faint">$</span>
                <span className="truncate">{String((part.input as { command?: unknown } | null)?.command ?? "")}</span>
                {part.state === "running" && busy && (
                  <button
                    type="button"
                    onClick={() => void abort()}
                    className="ml-auto inline-flex items-center gap-1 rounded-sm border border-line px-1 text-[10px] text-danger hover:bg-surface-2"
                    data-testid="tool-stop"
                  >
                    <Icon name="stop" size={9} /> Stop
                  </button>
                )}
              </div>
              <pre
                className="hs-code hs-pre mt-1 max-h-72 overflow-auto whitespace-pre-wrap text-[11px] text-fg/90"
                data-testid="tool-output"
              >
                {part.output === "" ? (
                  part.state === "running" ? (
                    <span className="text-faint hs-pulse">running…</span>
                  ) : (
                    <span className="text-faint">(no output)</span>
                  )
                ) : (
                  part.output
                )}
              </pre>
            </div>
          ) : (
            <ToolTextBody part={part} />
          )}
        </div>
      )}
    </div>
  );
}

function ToolTextBody({ part }: { part: ToolPart }) {
  if (isDiffTool(part.name) && part.diff === null) return null;
  if (part.output === "") {
    if (part.state === "running") {
      return (
        <div className="px-2 py-1.5 font-mono text-[11px] text-faint hs-pulse">running…</div>
      );
    }
    if (part.state === "done") {
      return <div className="px-2 py-1.5 font-mono text-[11px] text-faint">(no output)</div>;
    }
    return null;
  }
  const lines = part.output.split("\n").length;
  return (
    <div className="px-2 py-1.5">
      <pre
        className={
          "hs-code hs-pre max-h-80 overflow-auto whitespace-pre-wrap " +
          (part.isError ? "text-danger" : "text-fg/90")
        }
        data-testid="tool-output"
      >
        {part.output}
      </pre>
      {lines > 12 && (
        <div className="mt-1 font-mono text-[10px] text-faint">
          {lines} lines · {formatTokens(part.output.length)} chars
        </div>
      )}
    </div>
  );
}

/** Nested live timeline for `Task` cards (spec 16 §Tool card UX). */
function SubagentTimeline({ part, workspace }: { part: ToolPart; workspace: string | null }) {
  const [open, setOpen] = useState(true);
  if (part.childParts.length === 0) {
    return (
      <div className="px-2 py-1.5 font-mono text-[11px] text-faint">
        subagent did not report nested events in this session
      </div>
    );
  }
  return (
    <div className="border-b border-line/60 bg-surface-2/40" data-testid="subagent-timeline">
      <button
        type="button"
        onClick={() => setOpen(!open)}
        className="flex w-full items-center gap-1 px-2 py-1 text-left font-mono text-[10px] uppercase tracking-wide text-faint hover:text-muted"
      >
        <Icon name={open ? "chevron-down" : "chevron-right"} size={11} />
        subagent steps · {part.childParts.length}
      </button>
      {open && (
        <div className="flex flex-col gap-1 border-l border-line px-2 pb-1.5 ml-2">
          {part.childParts.slice(-24).map((child, index) => (
            <ChildRow key={child.id + "-" + index} part={child} workspace={workspace} />
          ))}
        </div>
      )}
    </div>
  );
}

function ChildRow({ part, workspace }: { part: TranscriptPart; workspace: string | null }) {
  if (part.kind === "thinking") {
    return (
      <div className="truncate font-mono text-[10px] italic text-faint">
        {part.text.slice(0, 160)}
      </div>
    );
  }
  if (part.kind === "text") {
    return (
      <div className="whitespace-pre-wrap text-[11px] text-muted">
        {part.text.length > 400 ? part.text.slice(0, 400) + "…" : part.text}
      </div>
    );
  }
  if (part.kind === "tool") {
    const target = primaryTarget(part.name, part.input, workspace);
    return (
      <div className="flex items-center gap-1 font-mono text-[10px] text-muted">
        <Icon name={KIND_ICON[toolKind(part.name)]} size={10} />
        <span className="text-fg">{part.name}</span>
        <span className="truncate text-faint">{target}</span>
        <span className="ml-auto text-faint">{part.state}</span>
      </div>
    );
  }
  return null;
}
