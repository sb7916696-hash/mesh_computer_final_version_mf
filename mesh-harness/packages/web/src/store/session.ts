/**
 * Session state machine: REST hydration + live SSE, fused into one part list.
 *
 * Hydration and streaming both feed `lib/parts`; the only state that lives
 * outside the parts array is the suspension stack (approvals/questions/plans),
 * usage counters, and the connection badge.
 */
import { create } from "zustand";
import type { SessionDetailResponse } from "@harness-studio/shared";
import { api } from "../lib/api";
import { connectSessionEvents, type ConnectionState } from "../lib/events";
import { diffFromToolInput } from "../lib/diff";
import {
  appendText,
  appendThinking,
  applyChildEvent,
  closeText,
  closeThinking,
  keepLocalNotices,
  LOCAL_NOTICE_PREFIX,
  projectTranscript,
  splitAttachments,
  toolPartFrom,
  updateTool,
  type FileAttachment,
  type TranscriptPart,
} from "../lib/parts";
import { errorText, useApp } from "./app";

export type ApprovalView = SessionDetailResponse["pendingApprovals"][number];
export type QuestionView = SessionDetailResponse["pendingQuestions"][number];
export type PlanView = SessionDetailResponse["pendingPlans"][number];
export type TodoView = SessionDetailResponse["todos"][number];
export type UsageView = SessionDetailResponse["usage"];

export interface ContextBudget {
  estimatedTokens: number;
  contextWindow: number;
  threshold?: number;
  compacted?: boolean;
}

export type PermissionDecision = "allow_once" | "allow_session" | "allow_project" | "deny";

interface SessionState {
  id: string | null;
  detail: SessionDetailResponse | null;
  parts: TranscriptPart[];
  todos: TodoView[];
  approvals: ApprovalView[];
  questions: QuestionView[];
  plans: PlanView[];
  usage: UsageView;
  busy: boolean;
  loading: boolean;
  error: string | null;
  connection: ConnectionState;
  contextBudget: ContextBudget | null;
  liveThinkingId: string | null;
  /** when the current run began; spans every model turn until the run ends */
  turnStartedAt: number | null;
  /** how long the last run took, shown in the status line */
  lastTurnMs: number | null;
  /** messages sent during a run that the agent hasn't read yet */
  /** The thinking level the Universal Router set for this turn, if it set one. */
  thinkingLevel: string | null;
  queued: Array<{ id: string; text: string; kind: "message" | "command" }>;
  /** text handed back to the composer when a run was stopped */

  load: (id: string) => Promise<void>;
  unload: () => void;
  refresh: () => Promise<void>;
  handleEvent: (event: string, data: Record<string, unknown>) => void;
  clearError: () => void;
  send: (content: string, attachments: FileAttachment[]) => Promise<boolean>;
  cancelQueued: (queuedId: string) => Promise<void>;
  takeBackQueued: (draftEmpty: boolean) => Promise<string[]>;
  moveToBackground: () => Promise<void>;
  sendQueuedNow: () => Promise<void>;
  abort: () => Promise<void>;
  compact: (focus?: string) => Promise<void>;
  revert: (checkpointId: string) => Promise<void>;
  fork: (messageId: string) => Promise<void>;
  resolvePermission: (
    requestId: string,
    decision: PermissionDecision,
    feedback?: string,
  ) => Promise<void>;
  resolveQuestion: (
    questionId: string,
    answers: Record<string, string | string[]>,
  ) => Promise<void>;
  resolvePlan: (
    plan: PlanView,
    verdict: { approved: boolean; nextMode?: "default" | "acceptEdits"; editedPlan?: string },
  ) => Promise<void>;
  setMode: (mode: "default" | "auto" | "acceptEdits" | "plan" | "bypass") => Promise<void>;
  setModel: (providerId: string, modelId: string) => Promise<void>;
  setAgent: (agentName: string | null) => Promise<void>;
  setTitle: (title: string) => Promise<void>;
}

let closeEvents: (() => void) | null = null;
let thinkingSeq = 0;
let mergeTimer: ReturnType<typeof setTimeout> | null = null;
let noticeSeq = 0;

const EMPTY_USAGE: UsageView = { inputTokens: 0, outputTokens: 0, costUsd: null };

function str(value: unknown): string {
  return typeof value === "string" ? value : "";
}

function num(value: unknown): number | undefined {
  return typeof value === "number" && Number.isFinite(value) ? value : undefined;
}

function record(value: unknown): Record<string, unknown> {
  return value !== null && typeof value === "object" ? (value as Record<string, unknown>) : {};
}

function notice(text: string, tone: "info" | "warn" | "error" = "info"): TranscriptPart {
  return { kind: "notice", id: LOCAL_NOTICE_PREFIX + ++noticeSeq, text, tone };
}

export const useSession = create<SessionState>()((set, get) => {
  const toast = (text: string, tone: "info" | "warn" | "error" = "error"): void => {
    useApp.getState().toastNow(text, tone);
  };

  const refreshSessions = (): void => {
    void useApp.getState().refreshSessions();
  };

  const closeThinkingNow = (): void => {
    if (get().liveThinkingId === null) return;
    set((state) => ({ parts: closeThinking(state.parts), liveThinkingId: null }));
  };

  const mergeToolOutputs = (): void => {
    if (mergeTimer !== null) clearTimeout(mergeTimer);
    mergeTimer = setTimeout(() => {
      mergeTimer = null;
      const id = get().id;
      if (id === null) return;
      void api.session(id).then((detail) => {
        if (get().id !== id) return;
        const rows = new Map<string, Record<string, unknown>>();
        for (const row of detail.toolCalls) {
          const rowId = row["id"];
          if (typeof rowId === "string") rows.set(rowId, row);
        }
        set((state) => ({
          parts: state.parts.map((part) => {
            if (part.kind !== "tool") return part;
            const row = rows.get(part.toolCallId);
            if (row === undefined) return part;
            const parsed = (() => {
              const raw = row["output_json"];
              if (typeof raw !== "string") return { text: part.output, isError: part.isError };
              try {
                const value = JSON.parse(raw) as { text?: unknown; isError?: unknown };
                return {
                  text: typeof value.text === "string" ? value.text : part.output,
                  isError: value.isError === true,
                };
              } catch {
                return { text: part.output, isError: part.isError };
              }
            })();
            const rawState = str(row["state"]);
            const nextState =
              rawState === "failed"
                ? "failed"
                : rawState === "cancelled"
                  ? "cancelled"
                  : rawState === "running" || rawState === "ready" || rawState === "created"
                    ? "running"
                    : parsed.isError
                      ? "failed"
                      : "done";
            return {
              ...part,
              input: part.input ?? row["name_args_json"],
              state: nextState,
              output: parsed.text,
              isError: parsed.isError,
              ...(num(row["started_at"]) !== undefined ? { startedAt: num(row["started_at"]) } : {}),
              ...(num(row["finished_at"]) !== undefined ? { finishedAt: num(row["finished_at"]) } : {}),
            };
          }),
          busy: detail.busy,
        }));
      }).catch(() => {
        /* hydration is best effort; live state remains valid */
      });
    }, 60);
  };

  return {
    id: null,
    detail: null,
    parts: [],
    todos: [],
    approvals: [],
    questions: [],
    plans: [],
    usage: EMPTY_USAGE,
    busy: false,
    loading: false,
    error: null,
    connection: "connecting",
    contextBudget: null,
    liveThinkingId: null,
    turnStartedAt: null,
    lastTurnMs: null,
    thinkingLevel: null,
    queued: [],

    async load(id) {
      if (closeEvents !== null) {
        closeEvents();
        closeEvents = null;
      }
      if (mergeTimer !== null) {
        clearTimeout(mergeTimer);
        mergeTimer = null;
      }
      thinkingSeq = 0;
      set({
        id,
        loading: true,
        error: null,
        detail: null,
        parts: [],
        todos: [],
        approvals: [],
        questions: [],
        plans: [],
        usage: EMPTY_USAGE,
        busy: false,
        connection: "connecting",
        contextBudget: null,
        liveThinkingId: null,
        queued: [],
      });

      try {
        const detail = await api.session(id);
        if (get().id !== id) return;
        set({
          detail,
          parts: projectTranscript(detail),
          todos: detail.todos,
          approvals: detail.pendingApprovals,
          questions: detail.pendingQuestions,
          plans: detail.pendingPlans,
          usage: detail.usage,
          busy: detail.busy,
          queued: detail.queuedMessages ?? [],
          loading: false,
        });
        closeEvents = connectSessionEvents(id, {
          onEvent: (event, data) => {
            if (get().id === id) get().handleEvent(event, data);
          },
          onStatus: (status) => {
            if (get().id === id) set({ connection: status });
          },
        });
      } catch (error) {
        if (get().id !== id) return;
        set({ loading: false, error: errorText(error) });
      }
    },

    unload() {
      if (closeEvents !== null) {
        closeEvents();
        closeEvents = null;
      }
      set({ id: null, detail: null, parts: [], busy: false, connection: "connecting" });
    },

    async refresh() {
      const id = get().id;
      if (id === null) return;
      try {
        const detail = await api.session(id);
        if (get().id !== id) return;
        set((state) => ({
          detail,
          parts: keepLocalNotices(state.parts, projectTranscript(detail)),
          todos: detail.todos,
          approvals: detail.pendingApprovals,
          questions: detail.pendingQuestions,
          plans: detail.pendingPlans,
          usage: detail.usage,
          busy: detail.busy,
          queued: detail.queuedMessages ?? [],
        }));
        refreshSessions();
      } catch (error) {
        set({ error: errorText(error) });
      }
    },

    handleEvent(event, data) {
      switch (event) {
        case "turn.started": {
          closeThinkingNow();
          set((state) => ({ busy: true, error: null, turnStartedAt: state.turnStartedAt ?? Date.now(), lastTurnMs: null }));
          return;
        }

        case "message.started": {
          closeThinkingNow();
          const messageId = str(data.messageId);
          if (messageId === "") return;
          set((state) => {
            if (state.parts.some((p) => p.kind === "text" && p.id === messageId)) return state;
            return {
              parts: [
                ...state.parts,
                { kind: "text", id: messageId, messageId, text: "", live: true },
              ],
            };
          });
          return;
        }

        case "message.delta": {
          const messageId = str(data.messageId);
          if (messageId === "") return;
          set((state) => ({ parts: appendText(state.parts, messageId, str(data.text)) }));
          return;
        }

        case "message.completed": {
          const messageId = str(data.messageId);
          if (messageId === "") return;
          set((state) => ({ parts: closeText(state.parts, messageId) }));
          return;
        }

        case "thinking.delta": {
          const delta = str(data.text);
          if (delta === "") return;
          const state = get();
          const liveId = state.liveThinkingId ?? "think-" + ++thinkingSeq;
          const result = appendThinking(state.parts, liveId, delta);
          set({
            parts: result.parts,
            liveThinkingId: result.created ? liveId : state.liveThinkingId,
          });
          return;
        }

        case "tool.started": {
          closeThinkingNow();
          const toolCallId = str(data.toolCallId);
          if (toolCallId === "") return;
          set((state) => {
            if (state.parts.some((p) => p.kind === "tool" && p.toolCallId === toolCallId)) {
              return state;
            }
            return {
              parts: [
                ...state.parts,
                {
                  ...toolPartFrom(toolCallId, str(data.toolName), null, undefined),
                  state: "streaming",
                },
              ],
            };
          });
          return;
        }

        case "tool.input_delta": {
          const toolCallId = str(data.toolCallId);
          set((state) => ({
            parts: updateTool(state.parts, toolCallId, (part) => ({
              ...part,
              rawArgs: part.rawArgs + str(data.delta),
            })),
          }));
          return;
        }

        case "tool.running": {
          const toolCallId = str(data.toolCallId);
          set((state) => ({
            parts: updateTool(state.parts, toolCallId, (part) => ({
              ...part,
              input: data.input,
              state: part.state === "waiting" ? "waiting" : "running",
              startedAt: part.startedAt ?? Date.now(),
              diff: diffFromToolInput(part.name, data.input) ?? part.diff,
            })),
          }));
          return;
        }

        case "tool.output_delta": {
          const toolCallId = str(data.toolCallId);
          set((state) => ({
            parts: updateTool(state.parts, toolCallId, (part) => ({
              ...part,
              output: part.output + str(data.delta),
            })),
          }));
          return;
        }

        case "tool.completed": {
          const toolCallId = str(data.toolCallId);
          set((state) => ({
            parts: updateTool(state.parts, toolCallId, (part) => ({
              ...part,
              state: data.isError === true ? "failed" : "done",
              isError: data.isError === true,
              finishedAt: Date.now(),
            })),
          }));
          mergeToolOutputs();
          return;
        }

        case "permission.requested": {
          const request = data as unknown as ApprovalView;
          if (typeof request.requestId !== "string") return;
          set((state) => ({
            approvals: state.approvals.some((a) => a.requestId === request.requestId)
              ? state.approvals
              : [...state.approvals, request],
            parts: updateTool(state.parts, request.toolCallId, (part) => ({
              ...part,
              state: "waiting",
            })),
          }));
          return;
        }

        case "permission.resolved": {
          const requestId = str(data.requestId);
          const toolUseId = str(data.toolUseId);
          const denied = str(data.decision) === "deny";
          set((state) => ({
            approvals: state.approvals.filter((a) => a.requestId !== requestId),
            parts: toolUseId === ""
              ? state.parts
              : updateTool(state.parts, toolUseId, (part) => ({
                  ...part,
                  state: denied ? "denied" : part.state === "waiting" ? "running" : part.state,
                  isError: denied ? true : part.isError,
                })),
          }));
          return;
        }

        case "question.requested": {
          const question = data as unknown as QuestionView;
          if (typeof question.questionId !== "string") return;
          set((state) => ({
            questions: state.questions.some((q) => q.questionId === question.questionId)
              ? state.questions
              : [...state.questions, question],
          }));
          return;
        }

        case "plan.requested": {
          const plan = data as unknown as PlanView;
          if (typeof plan.requestId !== "string") return;
          set((state) => ({
            plans: [...state.plans.filter((p) => p.requestId !== plan.requestId), plan],
          }));
          return;
        }

        case "todos.updated": {
          const items = Array.isArray(data.items) ? (data.items as TodoView[]) : [];
          set({ todos: items });
          return;
        }

        case "usage.updated": {
          const cumulative = record(data.cumulative);
          set((state) => ({
            usage: {
              ...state.usage,
              inputTokens: num(cumulative.inputTokens) ?? state.usage.inputTokens,
              outputTokens: num(cumulative.outputTokens) ?? state.usage.outputTokens,
            },
          }));
          return;
        }

        case "session.updated": {
          const kind = str(data.kind);
          if (kind === "snapshot") {
            const snapshot = record(data.session);
            set((state) => ({
              busy: snapshot.busy === true,
              detail: state.detail === null
                ? state.detail
                : {
                    ...state.detail,
                    title: typeof snapshot.title === "string" ? snapshot.title : state.detail.title,
                    mode: typeof snapshot.mode === "string" ? snapshot.mode : state.detail.mode,
                    providerId:
                      typeof snapshot.providerId === "string"
                        ? snapshot.providerId
                        : state.detail.providerId,
                    modelId:
                      typeof snapshot.modelId === "string" ? snapshot.modelId : state.detail.modelId,
                    agentName:
                      typeof snapshot.agentName === "string" || snapshot.agentName === null
                        ? (snapshot.agentName as string | null)
                        : state.detail.agentName,
                  },
            }));
            return;
          }
          if (kind === "title.changed") {
            const title = typeof data.title === "string" ? data.title : null;
            set((state) => ({
              detail: state.detail === null ? state.detail : { ...state.detail, title },
            }));
            refreshSessions();
            return;
          }
          if (kind === "mode.changed") {
            const mode = str(data.mode);
            set((state) => ({
              detail: state.detail === null ? state.detail : { ...state.detail, mode },
            }));
            return;
          }
          if (kind === "model.changed") {
            const providerId = str(data.providerId);
            const modelId = typeof data.modelId === "string" ? data.modelId : null;
            set((state) => ({
              detail: state.detail === null
                ? state.detail
                : { ...state.detail, providerId, modelId },
            }));
            return;
          }
          if (kind === "agent.changed") {
            const agentName = typeof data.agentName === "string" ? data.agentName : null;
            set((state) => ({
              detail: state.detail === null ? state.detail : { ...state.detail, agentName },
            }));
            return;
          }
          if (kind === "question.resolved") {
            const questionId = str(data.questionId);
            set((state) => ({
              questions: state.questions.filter((q) => q.questionId !== questionId),
            }));
            return;
          }
          if (kind === "plan.resolved") {
            const requestId = str(data.requestId);
            set((state) => ({ plans: state.plans.filter((p) => p.requestId !== requestId) }));
            return;
          }
          if (kind === "context.budget") {
            set({
              contextBudget: {
                estimatedTokens: num(data.estimatedTokens) ?? 0,
                contextWindow: num(data.contextWindow) ?? 0,
                ...(num(data.threshold) !== undefined ? { threshold: num(data.threshold) } : {}),
                ...(data.compacted === true ? { compacted: true } : {}),
              },
            });
            return;
          }
          if (kind === "queue.changed") {
            set({ queued: Array.isArray(data.queued) ? (data.queued as SessionState["queued"]) : [] });
            return;
          }
          if (kind === "user.injected") {
            const split = splitAttachments(str(data.text));
            set((state) => ({
              parts: [
                ...state.parts,
                { kind: "user", id: "injected-" + str(data.id), messageId: null, text: split.body, attachments: split.attachments },
              ],
            }));
            return;
          }
          if (kind === "command.output") {
            set((state) => ({
              parts: [
                ...state.parts,
                notice(
                  str(data.output) === "" ? str(data.command) : str(data.command) + "\n" + str(data.output),
                ),
              ],
            }));
            return;
          }
          if (kind === "reverted") {
            void get().refresh();
            return;
          }
          if (kind === "thinking.changed") {
            set({ thinkingLevel: str(data.level) === "" ? null : str(data.level) });
            return;
          }
          if (kind === "model.switched") {
            const from = (data.from ?? {}) as { providerId?: string; modelId?: string };
            const to = (data.to ?? {}) as { providerId?: string; modelId?: string };
            const next = str(data.label) !== "" ? str(data.label) : (to.providerId ?? "") + "/" + (to.modelId ?? "");
            if (str(data.reason) === "routed") {
              set((state) => ({ parts: [...state.parts, notice("Subagent on " + next + ", picked by the Universal Router.")] }));
              return;
            }
            set((state) => ({
              parts: [
                ...state.parts,
                notice((from.providerId ?? "") + "/" + (from.modelId ?? "") + " hit its limit (" + str(data.reason) + "). Carrying on with " + next + ", with the whole conversation.", "warn"),
              ],
            }));
            return;
          }
          if (kind === "provider.retry") {
            const seconds = Math.ceil((num(data.delayMs) ?? 0) / 1000);
            set((state) => ({
              parts: [
                ...state.parts,
                notice(
                  "Provider busy; retry " + (num(data.attempt) ?? 1) + " of " + (num(data.maxAttempts) ?? 1) +
                    " in " + seconds + "s. " + str(data.reason),
                  "warn",
                ),
              ],
            }));
          }
          return;
        }

        case "checkpoint.created": {
          // Checkpoint manifests are listed by hydration; refresh at turn end.
          return;
        }

        case "compaction.started": {
          set((state) => ({
            parts: [...state.parts, notice("Compacting context…", "info")],
          }));
          return;
        }

        case "compaction.completed": {
          const before = num(data.beforeTokens) ?? 0;
          const after = num(data.afterTokens) ?? 0;
          set((state) => ({
            parts: [
              ...state.parts,
              notice(
                "Context compacted: " + before + " → " + after + " tokens (" +
                  (num(data.droppedMessages) ?? 0) + " messages dropped)",
                "warn",
              ),
            ],
          }));
          return;
        }

        case "subagent.event": {
          const parentId = str(data.parentToolCallId);
          const childEvent = str(data.event);
          const payload = record(data.data);
          set((state) => ({
            parts: updateTool(state.parts, parentId, (part) => ({
              ...part,
              childParts: applyChildEvent(part.childParts, childEvent, payload),
            })),
          }));
          return;
        }

        case "turn.completed":
        case "turn.aborted":
        case "turn.error": {
          closeThinkingNow();
          const startedAt = get().turnStartedAt;
          set({
            busy: false,
            turnStartedAt: null,
            lastTurnMs: startedAt === null ? get().lastTurnMs : Math.max(0, Date.now() - startedAt),
          });
          if (event === "turn.error") {
            const message = str(data.message);
            set((state) => ({
              parts: [...state.parts, notice(message !== "" ? message : "Turn failed. See the server log for details.", "error")],
            }));
          }
          if (event === "turn.aborted") {
            set((state) => ({ parts: [...state.parts, notice("Turn aborted.", "warn")] }));
          }
          void get().refresh();
          return;
        }

        case "resync": {
          void get().refresh();
          return;
        }

        default:
          return;
      }
    },

    clearError: () => set({ error: null }),

    async send(content, attachments) {
      const id = get().id;
      if (id === null) return false;
      const text = content.trim();
      if (text === "" && attachments.length === 0) return false;

      const isCommand = text.startsWith("/") || text.startsWith("!");
      // During a run the message joins the conversation when the agent reads it, not now.
      const wasBusy = get().busy;
      if (!isCommand && !wasBusy) {
        const optimistic: TranscriptPart = {
          kind: "user",
          id: "local-" + Date.now() + "-" + Math.random().toString(36).slice(2, 6),
          messageId: null,
          text,
          attachments,
        };
        set((state) => ({ parts: [...state.parts, optimistic], busy: true }));
      } else {
        set({ busy: true });
      }

      try {
        const sent = await api.sendMessage(id, {
          content: text === "" ? "(attachment)" : text,
          ...(attachments.length > 0 ? { attachments } : {}),
        });
        if (sent.queued === true && !wasBusy) {
          // The run started just before this reached the server.
          set((state) => ({ parts: state.parts.filter((p) => p.kind !== "user" || p.messageId !== null), busy: true }));
        }
        // A built-in command ran on the spot, with no run to end and clear this.
        if (isCommand && !wasBusy && sent.turnId.startsWith("cmd_")) set({ busy: false });
        refreshSessions();
        return true;
      } catch (error) {
        set((state) => ({
          // Only clear the flag if this send set it: an ongoing run is still going.
          busy: wasBusy,
          parts: wasBusy ? state.parts : state.parts.filter((p) => p.kind !== "user" || p.messageId !== null),
        }));
        toast(errorText(error));
        return false;
      }
    },

    async cancelQueued(queuedId) {
      const id = get().id;
      if (id === null) return;
      try {
        await api.cancelQueued(id, queuedId);
      } catch (error) {
        toast(errorText(error), "warn");
      }
    },

    async takeBackQueued(draftEmpty) {
      const { id, queued } = get();
      if (id === null) return [];
      // Sent on with other lines, a `!command` would run them all as the command: it stays queued unless it's alone.
      const alone = draftEmpty && queued.length === 1;
      const back: string[] = [];
      for (const item of queued.filter((entry) => alone || !entry.text.startsWith("!"))) {
        try {
          await api.cancelQueued(id, item.id);
          back.push(item.text);
        } catch { /* the agent read it first */ }
      }
      return back;
    },

    async moveToBackground() {
      const id = get().id;
      if (id === null) return;
      try {
        const { moved } = await api.moveToBackground(id);
        // A notice only when nothing moved: otherwise the command's own result says so.
        if (moved === 0) useApp.getState().toastNow("No command is running", "info");
      } catch (error) {
        toast(errorText(error));
      }
    },

    async sendQueuedNow() {
      const id = get().id;
      if (id === null) return;
      try {
        await api.sendNow(id);
      } catch (error) {
        toast(errorText(error));
      }
    },

    async abort() {
      const id = get().id;
      if (id === null) return;
      try {
        await api.abort(id);
        set({ busy: false });
        void get().refresh();
      } catch (error) {
        toast(errorText(error));
      }
    },

    async compact(focus) {
      const id = get().id;
      if (id === null) return;
      try {
        const result = await api.compact(id, focus === undefined ? {} : { focusInstructions: focus });
        useApp.getState().toastNow(
          "Compacted " + result.beforeTokens + " → " + result.afterTokens + " tokens",
          "info",
        );
        await get().refresh();
      } catch (error) {
        toast(errorText(error));
      }
    },

    async revert(checkpointId) {
      const id = get().id;
      if (id === null) return;
      // It deletes files, so it must never happen from a stray click.
      const confirmed = window.confirm(
        "Undo the agent's changes?\n\nFiles it created since this point are deleted, files it changed go back, and the messages after this point are removed from the conversation. This can't be undone.",
      );
      if (!confirmed) return;
      try {
        const result = await api.revert(id, { checkpointId });
        useApp.getState().toastNow(
          "Reverted: " + result.restored.length + " restored, " + result.deleted.length + " deleted",
          "info",
        );
        await get().refresh();
      } catch (error) {
        toast(errorText(error));
      }
    },

    async fork(messageId) {
      const id = get().id;
      if (id === null) return;
      try {
        const created = await api.fork(id, messageId);
        await useApp.getState().refreshSessions();
        useApp.getState().selectSession(created.id);
        useApp.getState().toastNow("Forked session created", "info");
      } catch (error) {
        toast(errorText(error));
      }
    },

    async resolvePermission(requestId, decision, feedback) {
      try {
        await api.resolvePermission(requestId, {
          decision,
          ...(feedback !== undefined && feedback.trim() !== "" ? { feedback } : {}),
        });
        set((state) => ({
          approvals: state.approvals.filter((a) => a.requestId !== requestId),
        }));
      } catch (error) {
        toast(errorText(error));
      }
    },

    async resolveQuestion(questionId, answers) {
      try {
        await api.resolveQuestion(questionId, { answers });
        set((state) => ({
          questions: state.questions.filter((q) => q.questionId !== questionId),
        }));
      } catch (error) {
        toast(errorText(error));
      }
    },

    async resolvePlan(plan, verdict) {
      try {
        await api.resolveQuestion(plan.requestId, {
          approved: verdict.approved,
          ...(verdict.nextMode !== undefined ? { nextMode: verdict.nextMode } : {}),
          ...(verdict.editedPlan !== undefined ? { editedPlan: verdict.editedPlan } : {}),
        });
        set((state) => ({ plans: state.plans.filter((p) => p.requestId !== plan.requestId) }));
      } catch (error) {
        toast(errorText(error));
      }
    },

    async setMode(mode) {
      const id = get().id;
      if (id === null) return;
      set((state) => ({
        detail: state.detail === null ? state.detail : { ...state.detail, mode },
      }));
      try {
        await api.patchSession(id, { mode });
      } catch (error) {
        toast(errorText(error));
      }
    },

    async setModel(providerId, modelId) {
      const id = get().id;
      if (id === null) return;
      set((state) => ({
        detail: state.detail === null ? state.detail : { ...state.detail, providerId, modelId },
      }));
      try {
        await api.patchSession(id, { providerId, modelId });
        refreshSessions();
      } catch (error) {
        toast(errorText(error));
      }
    },

    async setAgent(agentName) {
      const id = get().id;
      if (id === null) return;
      set((state) => ({
        detail: state.detail === null ? state.detail : { ...state.detail, agentName },
      }));
      try {
        await api.patchSession(id, { agentName: agentName ?? "" });
        refreshSessions();
      } catch (error) {
        toast(errorText(error));
      }
    },

    async setTitle(title) {
      const id = get().id;
      if (id === null) return;
      const trimmed = title.trim();
      set((state) => ({
        detail: state.detail === null ? state.detail : { ...state.detail, title: trimmed },
      }));
      try {
        await api.patchSession(id, { title: trimmed });
        refreshSessions();
      } catch (error) {
        toast(errorText(error));
      }
    },
  };
});
