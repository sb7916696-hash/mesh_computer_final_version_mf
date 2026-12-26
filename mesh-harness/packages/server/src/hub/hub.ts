/**
 * SSE hub (spec 14 / master §10.2): per-session monotonic ids, a 10k
 * in-memory ring for fast replay, SQLite as the durable event log, explicit
 * `resync` when the requested id predates the log, and snapshot-then-live
 * attach semantics that never drop events published mid-handshake.
 *
 * Every payload is scrubbed by the global redactor before it is persisted or
 * written to a socket (spec 15 §S3).
 */
import type { SessionStore } from "@harness-studio/harness";
import { globalRedactor, type Redactor } from "../vault/redactor.js";

export const DEFAULT_RING_SIZE = 10_000;
export const DEFAULT_HEARTBEAT_MS = 15_000;

export interface SseSink {
  /** Writes one `id:`/`event:`/`data:` frame. */
  send(event: string, data: unknown, id: number): void;
}

export interface SnapshotEvent {
  event: string;
  data: unknown;
}

export interface SubscribeOptions {
  /** `Last-Event-ID` (or `?lastEventId=`) — replay everything after it. */
  lastEventId?: number | null;
  /** Fresh connection: current-state events, then live tail. */
  snapshot?: () => Promise<SnapshotEvent[]> | SnapshotEvent[];
}

interface StoredEvent {
  id: number;
  event: string;
  data: unknown;
}

interface ClientState {
  ready: boolean;
  lastSent: number;
  queue: StoredEvent[];
  push(ev: StoredEvent): void;
}

interface SessionState {
  seq: number;
  ring: StoredEvent[];
  clients: Set<ClientState>;
}

export interface SseHubOptions {
  store: SessionStore;
  redactor?: Redactor;
  ringSize?: number;
  /** 0 disables the heartbeat timer (tests). */
  heartbeatMs?: number;
  log?: (level: "warn" | "error", message: string) => void;
}

export class SseHub {
  private readonly store: SessionStore;
  private readonly redactor: Redactor;
  private readonly ringSize: number;
  private readonly log: (level: "warn" | "error", message: string) => void;
  private readonly sessions = new Map<string, SessionState>();
  private readonly timer: NodeJS.Timeout | null;

  constructor(opts: SseHubOptions) {
    this.store = opts.store;
    this.redactor = opts.redactor ?? globalRedactor;
    this.ringSize = opts.ringSize ?? DEFAULT_RING_SIZE;
    this.log = opts.log ?? ((level, message) => console.warn(`[sse:${level}] ${message}`));
    const heartbeatMs = opts.heartbeatMs ?? DEFAULT_HEARTBEAT_MS;
    if (heartbeatMs > 0) {
      this.timer = setInterval(() => this.beat(), heartbeatMs);
      this.timer.unref();
    } else {
      this.timer = null;
    }
  }

  /** Publishes a durable event (persisted + replayed). */
  publish(sessionId: string, event: string, data: unknown): number {
    const state = this.state(sessionId);
    const id = ++state.seq;
    const scrubbed = this.redactor.redactObject(data ?? {});
    const stored: StoredEvent = { id, event, data: scrubbed };
    try {
      this.store.appendEvent(sessionId, id, event, this.stringify(scrubbed));
    } catch (e) {
      // The live stream must survive a locked DB; replay is best-effort.
      this.log("error", `failed to persist event ${event}: ${(e as Error).message}`);
    }
    this.remember(state, stored);
    for (const client of state.clients) client.push(stored);
    return id;
  }

  /** Publishes a non-durable event (heartbeat/snapshot). Not replayable. */
  private publishTransient(state: SessionState, event: string, data: unknown): StoredEvent {
    const stored: StoredEvent = {
      id: ++state.seq,
      event,
      data: this.redactor.redactObject(data ?? {}),
    };
    for (const client of state.clients) client.push(stored);
    return stored;
  }

  /**
   * Attaches a subscriber. Events published while replay/snapshot is being
   * produced are queued and flushed afterwards in id order, so no token can
   * slip between the replay boundary and the live tail.
   */
  async attach(sessionId: string, sink: SseSink, opts: SubscribeOptions = {}): Promise<() => void> {
    const state = this.state(sessionId);
    // eslint-disable-next-line prefer-const -- flush closes over it before it is assigned
    let client: ClientState;
    const flush = (ev: StoredEvent): void => {
      if (ev.id <= client.lastSent) return;
      client.lastSent = ev.id;
      try {
        sink.send(ev.event, ev.data, ev.id);
      } catch {
        /* socket closed mid-write; detach happens on request close */
      }
    };
    client = {
      ready: false,
      lastSent: opts.lastEventId ?? 0,
      queue: [],
      push: (ev) => {
        if (client.ready) flush(ev);
        else client.queue.push(ev);
      },
    };
    state.clients.add(client);

    // Snapshot frames describe state at the log position the subscriber joined
    // at, so they all carry that id. Anything published while the snapshot is
    // being built gets a strictly higher id and is flushed after it — the
    // frontier stays monotonic even though the handshake is async.
    const boundary = state.seq;

    try {
      if (opts.lastEventId !== undefined && opts.lastEventId !== null) {
        this.replay(state, sessionId, opts.lastEventId, flush);
      } else if (opts.snapshot !== undefined) {
        const snapshot = await opts.snapshot();
        for (const ev of snapshot) {
          try {
            sink.send(ev.event, this.redactor.redactObject(ev.data ?? {}), boundary);
          } catch {
            /* socket closed mid-write; detach happens on request close */
          }
        }
        if (boundary > client.lastSent) client.lastSent = boundary;
      }
    } catch (e) {
      this.log("error", `snapshot failed for ${sessionId}: ${(e as Error).message}`);
    } finally {
      client.ready = true;
      const pending = client.queue.sort((a, b) => a.id - b.id);
      client.queue = [];
      for (const ev of pending) flush(ev);
    }

    return () => {
      state.clients.delete(client);
    };
  }

  /** Drops per-session state (session deleted). */
  closeSession(sessionId: string): void {
    const state = this.sessions.get(sessionId);
    if (state === undefined) return;
    state.clients.clear();
    this.sessions.delete(sessionId);
  }

  stats(): { sessions: number; subscribers: number; buffered: number } {
    let subscribers = 0;
    let buffered = 0;
    for (const state of this.sessions.values()) {
      subscribers += state.clients.size;
      buffered += state.ring.length;
    }
    return { sessions: this.sessions.size, subscribers, buffered };
  }

  shutdown(): void {
    if (this.timer !== null) clearInterval(this.timer);
    for (const state of this.sessions.values()) state.clients.clear();
    this.sessions.clear();
  }

  private replay(state: SessionState, sessionId: string, afterId: number, flush: (ev: StoredEvent) => void): void {
    // Fast path: the whole requested range is still in the in-memory ring.
    const first = state.ring[0];
    if (first !== undefined && afterId >= first.id - 1) {
      for (const ev of state.ring) if (ev.id > afterId) flush(ev);
      return;
    }

    // The durable log is authoritative. Ids older than it are gone → resync.
    const oldest = this.store.oldestEventId(sessionId);
    if (oldest !== null && afterId < oldest - 1) {
      flush({
        id: ++state.seq,
        event: "resync",
        data: {
          sessionId,
          reason: "replay_gap",
          requestedEventId: afterId,
          oldestEventId: oldest,
          hint: "/api/sessions/" + sessionId,
        },
      });
      return;
    }

    let cursor = afterId;
    for (;;) {
      const rows = this.store.listEventsAfter(sessionId, cursor, 1000);
      for (const row of rows) {
        let data: unknown = {};
        try {
          data = JSON.parse(row.payload_json) as unknown;
        } catch {
          data = { raw: row.payload_json };
        }
        flush({ id: row.id, event: row.event_type, data });
        cursor = row.id;
      }
      if (rows.length < 1000) break;
    }
  }

  private remember(state: SessionState, ev: StoredEvent): void {
    state.ring.push(ev);
    if (state.ring.length > this.ringSize) {
      state.ring.splice(0, state.ring.length - this.ringSize);
    }
  }

  private state(sessionId: string): SessionState {
    let state = this.sessions.get(sessionId);
    if (state === undefined) {
      let seq = 0;
      try {
        seq = this.store.latestEventId(sessionId);
      } catch {
        seq = 0;
      }
      state = { seq, ring: [], clients: new Set() };
      this.sessions.set(sessionId, state);
    }
    return state;
  }

  private beat(): void {
    for (const state of this.sessions.values()) {
      if (state.clients.size === 0) continue;
      this.publishTransient(state, "heartbeat", { ts: Date.now() });
    }
  }

  private stringify(data: unknown): string {
    try {
      return JSON.stringify(data);
    } catch {
      return JSON.stringify({ unserializable: true });
    }
  }
}
