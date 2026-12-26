/**
 * Live status above the composer: an animated glyph for the current work, what it is
 * touching, elapsed time and tokens. Click it to see every step behind it, and any
 * programs left running in the background. After a run it says plainly what was done,
 * so "no files changed" can't be mistaken for finished work.
 */
import { useEffect, useMemo, useState } from "react";
import type { BackgroundProcessesResponse } from "@harness-studio/shared";
import { deriveActivity, thinkingLabel } from "../lib/activity";
import { api } from "../lib/api";
import { formatDuration, formatTokens } from "../lib/format";
import type { ToolPart, TranscriptPart } from "../lib/parts";
import { primaryTarget, targetFromPartialArgs } from "../lib/tool-meta";
import { useApp } from "../store/app";
import { useSession } from "../store/session";
import { ActivityGlyph } from "./ActivityGlyph";
import { Spinner } from "./primitives";

const CHANGES_FILES = new Set(["Write", "Edit", "MultiEdit", "NotebookEdit"]);

/** The tool steps since the user last spoke. */
function stepsOfLastRun(parts: TranscriptPart[]): ToolPart[] {
  const steps: ToolPart[] = [];
  for (let i = parts.length - 1; i >= 0; i--) {
    const part = parts[i];
    if (part?.kind === "user") break;
    if (part?.kind === "tool") steps.unshift(part);
  }
  return steps;
}

function plural(count: number, one: string): string {
  return count + " " + one + (count === 1 ? "" : "s");
}

function summarize(steps: ToolPart[], workspace: string | null): string {
  const done = steps.filter((s) => s.state === "done");
  const files = new Set(done.filter((s) => CHANGES_FILES.has(s.name)).map((s) => primaryTarget(s.name, s.input, workspace)));
  const commands = done.filter((s) => s.name === "Bash").length;
  const failed = steps.filter((s) => s.state === "failed" || s.state === "denied").length;
  return [
    files.size > 0 ? plural(files.size, "file") + " changed" : "no files changed",
    ...(commands > 0 ? [plural(commands, "command") + " run"] : []),
    ...(failed > 0 ? [failed + " failed"] : []),
  ].join(" · ");
}

function StepIcon({ step }: { step: ToolPart }) {
  if (step.state === "running" || step.state === "streaming") return <Spinner size={10} />;
  if (step.state === "waiting") return <span className="text-warn">{"⏸"}</span>;
  if (step.state === "done") return <span className="text-ok">{"✓"}</span>;
  if (step.state === "cancelled") return <span className="text-faint">{"–"}</span>;
  return <span className="text-danger">{"✗"}</span>;
}

function stepStatus(step: ToolPart): string {
  if (step.state === "waiting") return "waiting for your approval";
  if (step.state === "denied") return "denied";
  if (step.state === "cancelled") return "stopped";
  if (step.startedAt === undefined) return "";
  return formatDuration(Math.max(0, (step.finishedAt ?? Date.now()) - step.startedAt));
}

function StepRow({ step, workspace }: { step: ToolPart; workspace: string | null }) {
  const [open, setOpen] = useState(false);
  const target = primaryTarget(step.name, step.input, workspace) || targetFromPartialArgs(step.rawArgs, workspace);
  const hasOutput = step.output.trim() !== "";
  return (
    <div data-testid="process-row" data-state={step.state}>
      <button
        type="button"
        onClick={() => setOpen(!open)}
        disabled={!hasOutput}
        aria-expanded={open}
        className="flex w-full items-center gap-1.5 rounded-sm px-1 py-0.5 text-left hover:bg-surface-2 disabled:hover:bg-transparent"
      >
        <span className="w-3 shrink-0 text-center"><StepIcon step={step} /></span>
        <span className="shrink-0 text-fg">{step.name}</span>
        <span className="min-w-0 flex-1 truncate text-muted">{target}</span>
        <span className="shrink-0 text-faint">{stepStatus(step)}</span>
      </button>
      {open && hasOutput && (
        <pre className="hs-scroll ml-5 max-h-40 overflow-auto whitespace-pre-wrap break-words rounded-sm bg-surface-2 p-1.5 text-[10px] leading-4 text-muted">
          {step.output.slice(-6000)}
        </pre>
      )}
    </div>
  );
}

type BackgroundProcess = BackgroundProcessesResponse["processes"][number];

function useBackgroundProcesses(): BackgroundProcess[] {
  const [processes, setProcesses] = useState<BackgroundProcess[]>([]);

  useEffect(() => {
    let live = true;
    const load = (): void => {
      void api.processes().then((res) => {
        if (live) setProcesses(res.processes);
      }).catch(() => undefined);
    };
    load();
    const timer = window.setInterval(load, 2000);
    return () => {
      live = false;
      window.clearInterval(timer);
    };
  }, []);

  return processes;
}

function BackgroundProcesses({ processes }: { processes: BackgroundProcess[] }) {
  const toastNow = useApp((s) => s.toastNow);

  if (processes.length === 0) return null;
  return (
    <div className="mt-1 border-t border-line pt-1" data-testid="background-processes">
      <div className="px-1 pb-0.5 text-faint">Running in the background</div>
      {processes.map((process) => (
        <div key={process.id} className="flex items-center gap-1.5 px-1 py-0.5" data-testid="background-process" title={process.tail}>
          <span className="w-3 shrink-0 text-center">{process.running ? <Spinner size={10} /> : <span className="text-faint">{"–"}</span>}</span>
          <span className="min-w-0 flex-1 truncate text-muted">{process.command}</span>
          {process.running ? (
            <button
              type="button"
              className="shrink-0 text-muted hover:text-danger"
              onClick={() => {
                void api.stopProcess(process.id).catch((error: unknown) => toastNow((error as Error).message, "error"));
              }}
              data-testid="background-process-stop"
            >
              stop
            </button>
          ) : (
            <span className="shrink-0 text-faint">exited {process.exitCode ?? ""}</span>
          )}
        </div>
      ))}
    </div>
  );
}

export function ActivityBar() {
  const parts = useSession((s) => s.parts);
  const busy = useSession((s) => s.busy);
  const approvals = useSession((s) => s.approvals.length);
  const questions = useSession((s) => s.questions.length);
  const plans = useSession((s) => s.plans.length);
  const usage = useSession((s) => s.usage);
  const turnStartedAt = useSession((s) => s.turnStartedAt);
  const loading = useSession((s) => s.loading);
  const sessionId = useSession((s) => s.id);
  const workspace = useApp((s) => s.workspace?.path ?? null);
  const [now, setNow] = useState(() => Date.now());
  const [open, setOpen] = useState(false);

  useEffect(() => {
    if (!busy) return;
    setNow(Date.now());
    const timer = window.setInterval(() => setNow(Date.now()), 500);
    return () => window.clearInterval(timer);
  }, [busy]);

  const activity = useMemo(
    () => deriveActivity({ parts, busy, approvals, questions, plans, workspace }),
    [parts, busy, approvals, questions, plans, workspace],
  );
  const steps = useMemo(() => stepsOfLastRun(parts), [parts]);
  const processes = useBackgroundProcesses();
  const running = processes.filter((process) => process.running).length;
  // Tokens for this run only, so the number next to its timer doesn't carry earlier runs.
  const total = usage.inputTokens + usage.outputTokens;
  const [base, setBase] = useState({ at: turnStartedAt, tokens: total, session: sessionId });
  // Opening a session mid-run: count from what it had when it loaded, not from 0.
  useEffect(() => {
    if (!loading) setBase({ at: turnStartedAt, tokens: total, session: sessionId });
  }, [loading, sessionId]);
  useEffect(() => {
    // Only a new run moves the baseline.
    setBase((current) => (current.at === turnStartedAt ? current : { at: turnStartedAt, tokens: total, session: sessionId }));
  }, [turnStartedAt]);

  // Something still running stays reachable, or there would be nowhere to stop it from.
  if (activity === null && steps.length === 0 && running === 0) return null;

  const elapsed = turnStartedAt !== null ? Math.max(0, now - turnStartedAt) : 0;
  const label = activity === null ? "" : activity.kind === "thinking" ? thinkingLabel(elapsed) : activity.label;
  const tokens = base.at === turnStartedAt && base.session === sessionId ? Math.max(0, total - base.tokens) : 0;

  return (
    <div className="mx-auto w-full max-w-[860px] px-4 pt-1.5 font-mono text-[11px]">
      <button
        type="button"
        onClick={() => setOpen(!open)}
        aria-expanded={open}
        className="flex w-full items-center gap-2 rounded-sm text-left hover:bg-surface-2"
        title={open ? "Hide the steps" : "Show every step"}
        data-testid="activity-toggle"
      >
        {activity !== null ? (
          <span className="contents" data-testid="activity-bar" data-activity={activity.kind} role="status" aria-live="off">
            <span className="text-accent">
              <ActivityGlyph kind={activity.kind} size={17} />
            </span>
            <span className="vel-shimmer shrink-0">{label}</span>
            {activity.target !== "" && (
              <span className="min-w-0 truncate text-muted" data-testid="activity-target">
                {activity.target}
              </span>
            )}
          </span>
        ) : steps.length > 0 ? (
          <span className="min-w-0 truncate text-muted" data-testid="run-summary">
            Last run: {summarize(steps, workspace)}
          </span>
        ) : (
          <span className="min-w-0 truncate text-muted" data-testid="background-summary">
            {plural(running, "program")} running in the background
          </span>
        )}
        <span className="ml-auto flex shrink-0 items-center gap-2 text-faint">
          {steps.length > 0 && <span data-testid="activity-steps">{plural(steps.length, "step")}</span>}
          {activity !== null && turnStartedAt !== null && <span data-testid="activity-elapsed">{formatDuration(elapsed)}</span>}
          {activity !== null && tokens > 0 && <span>{formatTokens(tokens)} tokens</span>}
          <span aria-hidden>{open ? "▾" : "▸"}</span>
        </span>
      </button>
      {open && (
        <div className="hs-scroll mt-1 max-h-[40vh] overflow-y-auto rounded-sm border border-line bg-surface p-1" data-testid="process-panel">
          {steps.length === 0 && activity !== null && <div className="px-1 py-0.5 text-faint">No steps yet: the model is still deciding what to do.</div>}
          {steps.map((step) => (
            <StepRow key={step.toolCallId} step={step} workspace={workspace} />
          ))}
          <BackgroundProcesses processes={processes} />
        </div>
      )}
    </div>
  );
}
