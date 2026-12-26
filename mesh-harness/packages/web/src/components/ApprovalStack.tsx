/**
 * Inline suspension stack, pinned above the composer (master §11.1):
 * permission banners, AskUser questions, and plan approval cards.
 */
import { useEffect, useState } from "react";
import { diffFromToolInput } from "../lib/diff";
import { primaryTarget } from "../lib/tool-meta";
import { useApp } from "../store/app";
import {
  useSession,
  type ApprovalView,
  type PlanView,
  type QuestionView,
} from "../store/session";
import { DiffView } from "./DiffView";
import { Markdown } from "./Markdown";
import { Icon } from "./icons";
import { Badge, Kbd } from "./primitives";

export function ApprovalStack() {
  const approvals = useSession((s) => s.approvals);
  const questions = useSession((s) => s.questions);
  const plans = useSession((s) => s.plans);
  const resolvePermission = useSession((s) => s.resolvePermission);

  const top = approvals[0];

  useEffect(() => {
    if (approvals.length === 0) return;
    const onKey = (event: KeyboardEvent): void => {
      if (event.metaKey || event.ctrlKey || event.altKey) return;
      const target = event.target as HTMLElement | null;
      if (
        target !== null &&
        (target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.isContentEditable)
      ) {
        return;
      }
      if (top === undefined) return;
      const key = event.key.toLowerCase();
      if (key === "y") {
        event.preventDefault();
        void resolvePermission(top.requestId, "allow_once");
      } else if (key === "a") {
        event.preventDefault();
        void resolvePermission(top.requestId, "allow_session");
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [approvals.length, top, resolvePermission]);

  if (approvals.length === 0 && questions.length === 0 && plans.length === 0) return null;

  return (
    <div
      className="hs-scroll mx-auto max-h-[70vh] w-full max-w-[860px] shrink-0 overflow-y-auto px-4 pb-1"
      data-testid="approval-stack"
      aria-live="assertive"
    >
      <div className="flex flex-col gap-1.5">
        {approvals.map((approval, index) => (
          <PermissionBanner key={approval.requestId} approval={approval} primary={index === 0} />
        ))}
        {questions.map((question) => (
          <QuestionCard key={question.questionId} question={question} />
        ))}
        {plans.map((plan) => (
          <PlanCard key={plan.requestId} plan={plan} />
        ))}
      </div>
    </div>
  );
}

function PermissionBanner({ approval, primary }: { approval: ApprovalView; primary: boolean }) {
  const workspace = useApp((s) => s.workspace);
  const resolvePermission = useSession((s) => s.resolvePermission);
  const [feedback, setFeedback] = useState("");
  const [denying, setDenying] = useState(false);

  const target = primaryTarget(approval.toolName, approval.input, workspace?.path ?? null);
  const diff = diffFromToolInput(approval.toolName, approval.input);

  return (
    <div
      className="overflow-hidden rounded-md border border-warn/50 bg-surface"
      data-testid="permission-banner"
      data-hs-tool={approval.toolName}
      role="dialog"
      aria-label={"Permission required for " + approval.toolName}
    >
      <div className="flex items-center gap-1.5 border-b border-line px-2 py-1">
        <span className="text-warn">
          <Icon name="shield" size={13} />
        </span>
        <span className="text-[12px] font-medium text-fg">Permission required</span>
        <span className="font-mono text-[11px] text-muted">{approval.toolName}</span>
        {target !== "" && (
          <span className="min-w-0 truncate font-mono text-[11px] text-faint">{target}</span>
        )}
        {!primary && <Badge className="ml-auto">queued</Badge>}
      </div>

      {diff !== null && diff.rows.length > 0 && (
        // A long file scrolls here, so the buttons below always stay in reach.
        <div className="hs-scroll max-h-[40vh] overflow-y-auto" data-testid="permission-diff-scroll">
          <DiffView diff={diff} testId="permission-diff" />
        </div>
      )}

      <div className="px-2 py-1.5">
        <div className="text-[12px] text-muted">{approval.reason}</div>
        <div className="mt-0.5 font-mono text-[10px] text-faint">
          suggested rule: <span className="text-muted">{approval.suggestedRule}</span>
        </div>

        {denying && (
          <input
            autoFocus
            value={feedback}
            onChange={(event) => setFeedback(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter") {
                void resolvePermission(approval.requestId, "deny", feedback);
              } else if (event.key === "Escape") {
                setDenying(false);
              }
            }}
            placeholder="Why deny? (optional feedback to the model)"
            className="mt-1.5 w-full rounded-sm border border-line bg-surface-2 px-1.5 py-1 text-[12px] text-fg outline-none focus:border-danger"
            data-testid="permission-feedback"
          />
        )}

        <div className="mt-1.5 flex flex-wrap items-center gap-1.5">
          <button
            type="button"
            onClick={() => void resolvePermission(approval.requestId, "allow_once")}
            className="inline-flex h-6 items-center gap-1 rounded-sm border border-ok/40 bg-surface-2 px-2 text-[11px] text-ok hover:bg-surface-3"
            data-testid="permission-allow-once"
          >
            <Icon name="check" size={11} /> Allow once <Kbd>Y</Kbd>
          </button>
          <button
            type="button"
            onClick={() => void resolvePermission(approval.requestId, "allow_session")}
            className="inline-flex h-6 items-center gap-1 rounded-sm border border-line bg-surface-2 px-2 text-[11px] text-muted hover:text-fg"
            data-testid="permission-allow-always"
            title={"Always allow " + approval.suggestedRule + " for this session"}
          >
            <Icon name="shield" size={11} /> Always allow <Kbd>A</Kbd>
          </button>
          <button
            type="button"
            onClick={() => {
              if (denying) void resolvePermission(approval.requestId, "deny", feedback);
              else setDenying(true);
            }}
            className="inline-flex h-6 items-center gap-1 rounded-sm border border-line bg-surface-2 px-2 text-[11px] text-danger hover:bg-surface-3"
            data-testid="permission-deny"
          >
            <Icon name="x" size={11} /> {denying ? "Confirm deny" : "Deny"} <Kbd>N</Kbd>
          </button>
          <span className="font-mono text-[10px] text-faint">Enter agrees with the focused button</span>
        </div>
      </div>
    </div>
  );
}

function QuestionCard({ question }: { question: QuestionView }) {
  const resolveQuestion = useSession((s) => s.resolveQuestion);
  const payload = question.payload;
  const [selected, setSelected] = useState<string[]>([]);
  const [freeText, setFreeText] = useState("");

  const submit = (): void => {
    if (selected.length > 0) {
      const answers: Record<string, string | string[]> = { answer: selected };
      if (freeText.trim() !== "") answers.notes = freeText.trim();
      void resolveQuestion(question.questionId, answers);
      return;
    }
    if (freeText.trim() !== "") {
      void resolveQuestion(question.questionId, { answer: freeText.trim() });
    }
  };

  return (
    <div
      className="rounded-md border border-accent/40 bg-surface"
      data-testid="question-card"
      role="dialog"
      aria-label="Question from the agent"
    >
      <div className="flex items-center gap-1.5 border-b border-line px-2 py-1">
        <span className="text-accent">
          <Icon name="help" size={13} />
        </span>
        <span className="text-[12px] font-medium text-fg">Agent question</span>
        {payload.multiple && <Badge>multi-select</Badge>}
      </div>
      <div className="px-2 py-1.5">
        <div className="whitespace-pre-wrap text-[12px] text-fg">{payload.question}</div>
        {payload.options.length > 0 && (
          <div className="mt-1.5 flex flex-col gap-1">
            {payload.options.map((option) => {
              const active = selected.includes(option);
              return (
                <button
                  key={option}
                  type="button"
                  onClick={() => {
                    if (!payload.multiple) {
                      void resolveQuestion(question.questionId, { answer: option });
                      return;
                    }
                    setSelected((current) =>
                      current.includes(option)
                        ? current.filter((item) => item !== option)
                        : [...current, option],
                    );
                  }}
                  className={
                    "flex items-center gap-1.5 rounded-sm border px-1.5 py-1 text-left text-[12px] " +
                    (active
                      ? "border-accent/60 bg-surface-2 text-fg"
                      : "border-line bg-surface-2 text-muted hover:text-fg")
                  }
                  data-testid="question-option"
                >
                  <span className="flex h-3 w-3 items-center justify-center border border-line-strong">
                    {active && <Icon name="check" size={9} />}
                  </span>
                  {option}
                </button>
              );
            })}
          </div>
        )}
        <div className="mt-1.5 flex items-center gap-1.5">
          <input
            value={freeText}
            onChange={(event) => setFreeText(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter") submit();
            }}
            placeholder={payload.freeText ?? "Type an answer…"}
            className="h-6 flex-1 rounded-sm border border-line bg-surface-2 px-1.5 text-[12px] text-fg outline-none focus:border-accent"
            data-testid="question-input"
          />
          <button
            type="button"
            onClick={submit}
            className="h-6 rounded-sm border border-line bg-surface-2 px-2 text-[11px] text-muted hover:text-fg"
            data-testid="question-submit"
          >
            Answer
          </button>
        </div>
      </div>
    </div>
  );
}

function PlanCard({ plan }: { plan: PlanView }) {
  const resolvePlan = useSession((s) => s.resolvePlan);
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState(plan.planMarkdown);

  useEffect(() => {
    setDraft(plan.planMarkdown);
  }, [plan.planMarkdown, plan.version]);

  return (
    <div
      className="overflow-hidden rounded-md border border-accent/50 bg-surface"
      data-testid="plan-card"
      role="dialog"
      aria-label="Plan approval"
    >
      <div className="flex items-center gap-1.5 border-b border-line px-2 py-1">
        <span className="text-accent">
          <Icon name="sparkle" size={13} />
        </span>
        <span className="text-[12px] font-medium text-fg">Plan ready for review</span>
        <Badge tone="accent">v{plan.version}</Badge>
        <button
          type="button"
          onClick={() => setEditing(!editing)}
          className="ml-auto inline-flex items-center gap-1 font-mono text-[10px] text-muted hover:text-fg"
          data-testid="plan-edit-toggle"
        >
          <Icon name="edit" size={10} />
          {editing ? "preview" : "edit"}
        </button>
      </div>

      <div className="hs-scroll max-h-72 overflow-y-auto px-2 py-1.5">
        {editing ? (
          <textarea
            value={draft}
            onChange={(event) => setDraft(event.target.value)}
            className="hs-code h-48 w-full resize-y rounded-sm border border-line bg-surface-2 p-1.5 text-[11px] text-fg outline-none focus:border-accent"
            data-testid="plan-editor"
            aria-label="Edit plan"
          />
        ) : (
          <Markdown text={draft} testId="plan-markdown" />
        )}
      </div>

      <div className="flex flex-wrap items-center gap-1.5 border-t border-line px-2 py-1.5">
        <button
          type="button"
          onClick={() =>
            void resolvePlan(plan, {
              approved: true,
              nextMode: "acceptEdits",
              ...(draft !== plan.planMarkdown ? { editedPlan: draft } : {}),
            })
          }
          className="inline-flex h-6 items-center gap-1 rounded-sm border border-ok/40 bg-surface-2 px-2 text-[11px] text-ok hover:bg-surface-3"
          data-testid="plan-approve-auto"
        >
          <Icon name="check" size={11} /> Approve & Auto-Edit
        </button>
        <button
          type="button"
          onClick={() =>
            void resolvePlan(plan, {
              approved: true,
              nextMode: "default",
              ...(draft !== plan.planMarkdown ? { editedPlan: draft } : {}),
            })
          }
          className="inline-flex h-6 items-center gap-1 rounded-sm border border-line bg-surface-2 px-2 text-[11px] text-muted hover:text-fg"
          data-testid="plan-approve-ask"
        >
          Approve & Ask
        </button>
        <button
          type="button"
          onClick={() => void resolvePlan(plan, { approved: false })}
          className="inline-flex h-6 items-center gap-1 rounded-sm border border-line bg-surface-2 px-2 text-[11px] text-warn hover:bg-surface-3"
          data-testid="plan-request-changes"
          title="Send the plan back for revision; type a follow-up message to guide it"
        >
          <Icon name="refresh" size={11} /> Request Changes
        </button>
        <span className="font-mono text-[10px] text-faint">
          changes are guided with a follow-up message
        </span>
      </div>
    </div>
  );
}
