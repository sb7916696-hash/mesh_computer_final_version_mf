/**
 * Scheduled tasks: when to run a prompt, and the saved list. Schedules read as
 * `every 30m`, `every 2h`, `daily 09:00`, or a five-field cron line. They run while
 * THE-VEL is open; a task that came due while it was closed runs once on the next start.
 */
import { randomUUID } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const MINUTE = 60_000;

function cronField(field: string, min: number, max: number): Set<number> {
  const out = new Set<number>();
  for (const part of field.split(",")) {
    const m = /^(\*|\d+(?:-\d+)?)(?:\/(\d+))?$/.exec(part);
    if (m === null) throw new Error("Bad cron field: " + field);
    const step = m[2] !== undefined ? Number(m[2]) : 1;
    if (step < 1) throw new Error("Bad cron step: " + field);
    let low = min;
    let high = max;
    if (m[1] !== "*") {
      const [a, b] = (m[1] as string).split("-").map(Number) as [number, number | undefined];
      low = a;
      // `5/10` means from 5 to the end; a lone `5` means only 5.
      high = b ?? (m[2] !== undefined ? max : a);
    }
    if (low < min || high > max || low > high) throw new Error("Cron value out of range: " + field);
    for (let v = low; v <= high; v += step) out.add(v);
  }
  return out;
}

/** The next time a schedule fires after `from`. Throws if the schedule makes no sense. */
export function nextRunAfter(schedule: string, from: Date): Date {
  const text = schedule.trim().toLowerCase();
  const every = /^every\s+(\d+)\s*(m|min|mins|minutes?|h|hrs?|hours?)$/.exec(text);
  if (every !== null) {
    const minutes = Number(every[1]) * ((every[2] as string).startsWith("h") ? 60 : 1);
    if (minutes < 1) throw new Error("A schedule can't run more often than once a minute");
    return new Date(from.getTime() + minutes * MINUTE);
  }
  const daily = /^daily\s+(\d{1,2}):(\d{2})$/.exec(text);
  if (daily !== null) {
    const hour = Number(daily[1]);
    const minute = Number(daily[2]);
    if (hour > 23 || minute > 59) throw new Error("Bad time in schedule: " + schedule);
    const next = new Date(from);
    next.setHours(hour, minute, 0, 0);
    if (next.getTime() <= from.getTime()) next.setDate(next.getDate() + 1);
    return next;
  }
  const fields = text.split(/\s+/);
  if (fields.length !== 5) throw new Error("Use a schedule like: every 30m, daily 09:00, or a cron line such as 0 9 * * 1-5");
  const [minute, hour, day, month, weekday] = fields as [string, string, string, string, string];
  const minutes = cronField(minute, 0, 59);
  const hours = cronField(hour, 0, 23);
  const days = cronField(day, 1, 31);
  const months = cronField(month, 1, 12);
  const weekdays = cronField(weekday, 0, 7);
  if (weekdays.has(7)) weekdays.add(0);
  const at = new Date(from);
  at.setSeconds(0, 0);
  // Standard cron: when both day fields are restricted, either one matching is enough.
  const dayMatches = (d: Date): boolean => {
    const dom = days.has(d.getDate());
    const dow = weekdays.has(d.getDay());
    return day !== "*" && weekday !== "*" ? dom || dow : dom && dow;
  };
  for (let i = 0; i < 366 * 24 * 60; i++) {
    at.setMinutes(at.getMinutes() + 1);
    if (minutes.has(at.getMinutes()) && hours.has(at.getHours()) && months.has(at.getMonth() + 1) && dayMatches(at)) return at;
  }
  throw new Error("This schedule never fires: " + schedule);
}

export interface ScheduledTask {
  id: string;
  name: string;
  prompt: string;
  schedule: string;
  workspace: string;
  providerId: string | null;
  modelId: string | null;
  /** Never bypass: nobody is there to watch a scheduled run. */
  mode: "default" | "acceptEdits" | "plan";
  enabled: boolean;
  nextRunAt: number;
  lastRunAt: number | null;
  lastSessionId: string | null;
}

export class ScheduleStore {
  private readonly file: string;

  constructor(home = os.homedir()) {
    this.file = path.join(home, ".harness", "schedules.json");
  }

  list(): ScheduledTask[] {
    try {
      const doc = JSON.parse(fs.readFileSync(this.file, "utf-8")) as { tasks?: ScheduledTask[] };
      return Array.isArray(doc.tasks) ? doc.tasks : [];
    } catch {
      return [];
    }
  }

  private save(tasks: ScheduledTask[]): void {
    fs.mkdirSync(path.dirname(this.file), { recursive: true });
    fs.writeFileSync(this.file, JSON.stringify({ tasks }, null, 2) + "\n", "utf-8");
  }

  add(input: Pick<ScheduledTask, "name" | "prompt" | "schedule" | "workspace" | "providerId" | "modelId" | "mode">, now = new Date()): ScheduledTask {
    const task: ScheduledTask = {
      ...input,
      id: "sch_" + randomUUID().slice(0, 12),
      enabled: true,
      nextRunAt: nextRunAfter(input.schedule, now).getTime(),
      lastRunAt: null,
      lastSessionId: null,
    };
    this.save([...this.list(), task]);
    return task;
  }

  update(id: string, patch: Partial<ScheduledTask>): ScheduledTask | null {
    let updated: ScheduledTask | null = null;
    const tasks = this.list().map((t) => {
      if (t.id !== id) return t;
      updated = { ...t, ...patch };
      return updated;
    });
    if (updated !== null) this.save(tasks);
    return updated;
  }

  remove(id: string): boolean {
    const tasks = this.list();
    const kept = tasks.filter((t) => t.id !== id);
    if (kept.length === tasks.length) return false;
    this.save(kept);
    return true;
  }

  due(now: number): ScheduledTask[] {
    return this.list().filter((t) => t.enabled && t.nextRunAt <= now);
  }
}

/** Parses `/loop` arguments: `5m check the build`, or a prompt alone for every 10 minutes. */
export function parseLoopArgs(args: string): { intervalMs: number; prompt: string } | { error: string } {
  const text = args.trim();
  const m = /^(\d+)\s*(s|m|h)\s+([\s\S]+)$/i.exec(text);
  const unit = (m?.[2] ?? "m").toLowerCase();
  const intervalMs = m !== null ? Number(m[1]) * (unit === "h" ? 60 * MINUTE : unit === "m" ? MINUTE : 1000) : 10 * MINUTE;
  const prompt = m !== null ? (m[3] as string).trim() : text;
  if (prompt === "") return { error: "Usage: /loop 5m <prompt>, or /loop stop" };
  if (intervalMs < MINUTE) return { error: "A loop can't run more often than once a minute." };
  return { intervalMs, prompt };
}
