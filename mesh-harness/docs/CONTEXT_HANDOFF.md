# Context management and handoff (Phase 2)

What is implemented and tested, what is partial, and what is not done. Code is in
`packages/harness/src/context/` and `packages/server/src/router/models.ts`.

## 1. Two budgets, kept apart

| Budget | Question | Where |
|---|---|---|
| **Context** | How much can go in *this request*? | `context/budget.ts` `checkBudget`, threshold = window × `budgetFraction` (server: 0.8) |
| **Usage** | How much quota, tokens or money may the account spend? | the invocation ledger (`invocations` table) records spend; limits and cooldowns are Phase 3 |

A model's context window says nothing about how many tokens the account is allowed. Nothing in
the context code reads quota, and nothing in the quota code reads the window.

Not done: the master prompt suggests a 65–75% context target; the default is still 80%.

## 2. Token estimate, calibrated

The estimate is still characters ÷ 4, now multiplied by `tokensPerEstimate`. After a request whose
provider reported its input tokens, `calibrationFrom(reported, estimated)` gives the ratio, clamped
to 0.5–2, and the next budget check uses it (`AgentLoop.tokenRatio`). A request with no reported
count leaves the ratio as it was. There is no per-model tokenizer.

## 3. Old tool output is aged in the request (`context/aging.ts`)

Each step re-sends the conversation, and most of it is old tool output. Results older than the
newest 4 assistant steps are cut to an excerpt (600 characters for a success, 1 500 for an error)
with a note that the full text is kept.

- Only the request changes. The stored history keeps every result whole.
- Every `tool_use` still has its `tool_result`: the block stays, only its text is shorter.
- Applying it twice changes nothing more (a trimmed result is recognised).
- Compaction and the context meter now measure what is actually sent (`requestMessages()`).

Trade-off: when a result crosses the age line, a provider's prompt cache restarts from that message.

**Measured** (simulation in `phase2-context.test.ts`): a 30-step job whose results are 1 500 lines
each is requested at under 20% of the unaged size. The test asserts the bound; see §8 for the
summed-over-the-job figure.

## 4. Task handoff (`context/handoff.ts`)

Built from the real record, never from a model's own summary:

- **objective:** the user's latest own message, not a harness note;
- **modifiedFiles:** every `Write` / `Edit` / `NotebookEdit` with its result (`written`, `edited`,
  `failed`) and a content hash of the file on disk;
- **tests:** `Bash` commands that look like a test, build or lint run, with passed or failed;
- **toolLedger:** every tool call of the task with an input hash and whether a result came back;
- **completedSideEffects:** what succeeded, so the next model does not repeat it;
- **plan:** the session's todo list (done / in progress / pending);
- **knownIssues:** shell commands that may have changed files not listed, calls with no result,
  failed changes, failing tests.

`renderHandoff` turns it into an explicit note: "You are continuing an existing task… Do not repeat
completed work… check the workspace first".

**When it happens** — only when the task has already made a tool call:

1. *In the agent loop* (`AgentLoop.switchAfterFault`, for providers that fall back through
   `onModelLimit`): the handoff is saved (`handoffs` table) and the note is added to the history.
2. *In the Universal Router* (`ModelRouter.noteHandoff`, when a model fails and the next takes the
   step): the handoff is saved through the session store and appended to the prompt message for the
   rest of that prompt.

Read saved handoffs with `GET /api/handoffs?sessionId=…`.

**Tests:** the loop test has two models; the first writes a file and then hits a 429; the second's
first request contains the handoff, the file was written once, and every tool call still has a result.
The router test does the same through a session and checks the saved record.

## 5. Not done, stated plainly

- **Git state** (branch, base commit) is not collected; the record says so by leaving it out.
- **Acceptance criteria** are not invented: the field is empty and the objective is the user's words.
- **Shell side effects** are not tracked; the record says to check the folder.
- **Non-idempotent replay protection** is advisory: the note lists what was done, and the history keeps
  the results, but nothing blocks a model from repeating a call.
- **Incremental sending for stateless CLIs** is unchanged: CLI-HEADLESS still re-sends the transcript.
  Live ACP sessions already send only new results.
- **Persistent OpenCode session** (one session per conversation) is Phase 5.
- **Model-specific tokenizers and provider token-count endpoints** are not used.
- **Handoff is not shown in the UI** yet (API only).

## 8. Measured

A simulated 30-step job: each step reads a file and gets a 6 000-character result back, and the
request is rebuilt each step. Estimated input tokens summed over all 30 requests (characters ÷ 4,
no provider involved, so this measures THE-VEL's own request size, not a provider's bill):

| | Input tokens over the job |
|---|---|
| Without ageing | 611 345 |
| With ageing | 218 288 (35.7%) |

Larger results age better and smaller ones less; short jobs (under 5 steps) are unchanged. This is a
synthetic job, not a measurement of real sessions. The effect on real provider usage should be read
from the invocation ledger (`GET /api/invocations`) over a real session before and after.
