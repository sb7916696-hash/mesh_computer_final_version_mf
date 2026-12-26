/**
 * Runs scheduled tasks while the server is up: each due task starts a new session,
 * visible in the list like any other. It never bypasses permissions, so a run that
 * needs approval waits for the user. A task whose last run is still busy is skipped.
 */
import { ScheduleStore, nextRunAfter, type ScheduledTask } from "@harness-studio/harness";
import type { RuntimeManager } from "./session/manager.js";

const TICK_MS = 30_000;

export class Scheduler {
  readonly store: ScheduleStore;
  private timer: ReturnType<typeof setInterval> | null = null;

  constructor(
    home: string,
    private readonly sessions: RuntimeManager,
    private readonly log: (level: "warn" | "error", message: string) => void,
  ) {
    this.store = new ScheduleStore(home);
  }

  start(): void {
    if (this.timer !== null) return;
    this.timer = setInterval(() => void this.tick(), TICK_MS);
    this.timer.unref();
  }

  stop(): void {
    if (this.timer !== null) clearInterval(this.timer);
    this.timer = null;
  }

  async tick(now = Date.now()): Promise<void> {
    for (const task of this.store.due(now)) {
      const previous = task.lastSessionId !== null ? this.sessions.peek(task.lastSessionId) : undefined;
      if (previous?.isBusy === true) {
        this.store.update(task.id, { nextRunAt: nextRunAfter(task.schedule, new Date(now)).getTime() });
        continue;
      }
      await this.run(task, now);
    }
  }

  /** Starts one run now. Moves the schedule on first, so a failure can't repeat every tick. */
  async run(task: ScheduledTask, now = Date.now()): Promise<string | null> {
    this.store.update(task.id, { lastRunAt: now, nextRunAt: nextRunAfter(task.schedule, new Date(now)).getTime() });
    try {
      const row = this.sessions.create({
        workspacePath: task.workspace,
        title: "Scheduled: " + task.name,
        mode: task.mode,
        ...(task.providerId !== null ? { providerId: task.providerId } : {}),
        ...(task.modelId !== null ? { modelId: task.modelId } : {}),
      });
      this.store.update(task.id, { lastSessionId: row.id });
      await this.sessions.require(row.id).submit({ content: task.prompt });
      return row.id;
    } catch (e) {
      this.log("error", "scheduled task " + task.name + " failed to start: " + (e as Error).message);
      return null;
    }
  }
}
