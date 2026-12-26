/**
 * SSE transport (master §10.2). `EventSource` handles reconnection and sends
 * `Last-Event-ID` automatically; the server replays from the durable log and
 * emits `resync` when the gap is unrecoverable, at which point the store
 * re-hydrates through the REST snapshot.
 */
export type ConnectionState = "connecting" | "open" | "reconnecting";

export const SSE_EVENTS = [
  "turn.started",
  "message.started",
  "message.delta",
  "message.completed",
  "thinking.delta",
  "tool.started",
  "tool.input_delta",
  "tool.running",
  "tool.completed",
  "tool.output_delta",
  "usage.updated",
  "session.updated",
  "permission.requested",
  "permission.resolved",
  "todos.updated",
  "checkpoint.created",
  "compaction.started",
  "compaction.completed",
  "subagent.event",
  "question.requested",
  "plan.requested",
  "turn.completed",
  "turn.aborted",
  "turn.error",
  "resync",
] as const;

export type SessionEventName = (typeof SSE_EVENTS)[number];

export interface SessionEventHandlers {
  onEvent: (event: SessionEventName, data: Record<string, unknown>) => void;
  onStatus: (status: ConnectionState) => void;
}

export function connectSessionEvents(
  sessionId: string,
  handlers: SessionEventHandlers,
): () => void {
  const source = new EventSource(
    "/api/sessions/" + encodeURIComponent(sessionId) + "/events",
  );
  let disposed = false;

  for (const name of SSE_EVENTS) {
    source.addEventListener(name, (raw) => {
      if (disposed) return;
      const message = raw as MessageEvent<string>;
      let data: Record<string, unknown> = {};
      if (typeof message.data === "string" && message.data.length > 0) {
        try {
          const parsed = JSON.parse(message.data) as unknown;
          if (parsed !== null && typeof parsed === "object") {
            data = parsed as Record<string, unknown>;
          }
        } catch {
          data = {};
        }
      }
      handlers.onEvent(name, data);
    });
  }

  handlers.onStatus("connecting");
  source.onopen = () => {
    if (!disposed) handlers.onStatus("open");
  };
  source.onerror = () => {
    if (!disposed) handlers.onStatus("reconnecting");
  };

  return () => {
    disposed = true;
    source.close();
  };
}
