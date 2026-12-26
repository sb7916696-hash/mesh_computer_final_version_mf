# Spec 12 — Plan Mode & ExitPlanMode Approval Flow

Status: draft (Phase 1) | Master prompt: §7.2 (ExitPlanMode), §7.3 (plan mode), §11 (mode pill) | Owner: `packages/harness/src/permissions/modes.ts` + `packages/harness/src/tools/exit-plan.ts`

## Purpose

Make `plan` a genuine research-only operating mode: the agent may investigate the
codebase freely but cannot mutate anything; the turn ends by submitting a structured
Markdown plan through `ExitPlanMode`, which suspends the turn for explicit user
approval in the UI. Approval parameters how the implementation begins; rejection
returns feedback to the model inside the still-active planning session.

## Mode semantics (inherits engine rules from spec 3)

| Aspect | plan mode behavior |
|---|---|
| Read tools (`Read`, `Glob`, `Grep`, `Skill`, `TodoWrite`, `Task`→plan/explore agents) | allow (same path-guard applies) |
| `Write` / `Edit` / `MultiEdit` / `NotebookEdit` | **deny** — structured `tool_result` error telling the model it is in plan mode |
| `Bash` | allow **only** commands matching the read-only allowlist (git status/diff/log/show, rg, ls/dir equivalents, package listing); anything else → deny with reason |
| WebFetch / WebSearch | ask (same as `default`) |
| MCP tools | only those annotated `readOnlyHint: true`; others denied |
| `ExitPlanMode` | the mode's terminal action |
| Mode pill | UI shows `Plan` pill (master §11); slash command `/plan` toggles; `--permission-mode plan` sets it at CLI launch |

## Data Shapes

```ts
type PlanState = "planning" | "awaiting_approval" | "approved" | "rejected_discard";
interface PlanSession {
  sessionId: string;
  state: PlanState;
  planMarkdown: string;          // latest submitted version
  version: number;               // bumps on every resubmission
  approvedAs: "default" | "acceptEdits" | null;  // mode to use for execution
}
// ExitPlanMode input (zod)
const ExitPlanModeInput = z.object({
  plan: z.string().min(1).max(50_000),  // structured Markdown implementation plan
});
// Suspension payload (resolved via REST, spec 14)
interface PlanApprovalRequest {
  requestId: string; sessionId: string; toolCallId: string;
  planMarkdown: string; version: number;
}
type PlanDecision =
  | { kind: "approve"; proceedMode: "default" | "acceptEdits"; editedPlan?: string }
  | { kind: "reject"; feedback: string }
  | { kind: "keep_planning" };   // close card without deciding; turn resumes in plan mode
```

## State Machine / Execution Flow

```
plan.entered ──► planning ⟲ (read-only turns; ExitPlanMode NOT called)
                   │ ExitPlanMode tool_use
                   ▼
            awaiting_approval ──(approve w/ mode)──► approved ──► mode set, execution turn starts
                   │                 │ rejection w/ feedback
                   │                 ▼
                   │           rejected_discard ──► planning (feedback injected as tool_result)
                   └──(keep_planning)──► planning (turn resumes; state kept)
```

1. **Enter** — via `/plan`, UI pill, or CLI flag; a `mode.changed` runtime event notifies
   all clients; approval card state cleared.
2. **Research turn(s)** — normal agent loop (spec 1) with the plan-mode tool filter
   applied during *context assembly* (tool schemas filtered, not just gated at
   execution) so the model sees the restricted surface.
3. **ExitPlanMode call** — validated; then **turn suspends** (same suspension machinery
   as permission-ask, spec 1 §6): `plan.approval_requested` event → UI approval card.
4. **Approve** — plan persisted to `PlanSession` (SQLite, spec 11 `meta_json`), session
   mode set to `proceedMode`, and a NEW turn starts with the approved plan injected as
   the first system-reminder-style context block. The approving user's edit (if any)
   is what gets persisted and injected.
5. **Reject** — the `ExitPlanMode` tool_result returns `"Plan rejected. Feedback: …"` and
   the turn **resumes in plan mode** (the model revises). The rejection feedback is also
   stored in `PlanSession` history for UI traceability.
6. **keep_planning** — card dismissed without decision; the pending tool_use resolves to
   a `tool_result` of `"approval card closed; continue planning or resubmit"`; turn resumes.

## Edge Cases & Failure Modes

| Case | Behavior |
|---|---|
| `ExitPlanMode` emitted while mode ≠ `plan` | Structured error `tool_result`; tool not suspended; loop continues. |
| User flips mode while approval pending | Pending request marked stale; suspension resolves to `keep_planning` semantics with a notice. |
| Turn aborted mid-approval | Suspension dropped; plan markdown already captured in event stream; PlanSession stays `awaiting_approval` so UI can re-render the card after abort (persisted, not volatile). |
| Consecutive resubmissions | Same state machine; `version++`; every version retained in `PlanSession` meta (bounded to last 5, trimmed). |
| `plan` > 50,000 chars | Zod rejects at validation: structured `tool_result` error with size info (self-correction). |
| Bash allowlist bypass attempts (`git status && rm -rf …`) | Allowlist matches whole command string against conservative read-only command grammar; compound/piped commands containing any non-allowlisted segment → deny. |
| approvedAs execution turn fails mid-way | No special-casing: normal loop failure semantics (spec 1); plan remains approved in session meta. |
| Resumed session had `awaiting_approval` | Approval card re-offered on hydration; tool_use suspension rebuilt from persisted state (spec 11 recovery). |

## Authorized Sources

- Master prompt §7.2 (`ExitPlanMode` row: "submits structured Markdown implementation plan for user review/edit/approval in UI"), §7.3 (plan-mode denial rules), §11 (mode pill) — design requirements.
- Black-box CLI surface: `--permission-mode plan` flag documented in `claude --help` (captured in docs/spec/cli-observation.md) — allowed public observation.
- Public Claude Code docs on plan mode concept (code.claude.com) — allowed public docs.
