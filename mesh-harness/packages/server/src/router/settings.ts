/**
 * What the router keeps between runs: the thinking level from the prompt bar, the user's
 * benchmark file (priors, each with its source and date), and measured stats per model. Saved
 * in the user's global settings under `router` and in the data folder.
 */
import fs from "node:fs";
import path from "node:path";
import { BENCHMARK_SCHEMA, ModelProfileRegistry, validateBenchmarkFile, type BenchmarkFile, type ModelStats } from "@harness-studio/harness";
import type { SettingsController } from "../settings.js";
import { isRecord } from "../settings.js";

export type ThinkingChoice = "default" | "low" | "medium" | "high";

/**
 * What the user allows the router to spend. Everything is off or unlimited-by-default except
 * paid use, which is OFF until the user turns it on: THE-VEL never spends money on its own.
 * Limits are in tokens, as reported by providers: there is no price table here, so there is no
 * money limit, and a call whose tokens weren't reported counts as unknown, not zero.
 */
export interface RouterLimits {
  /** Paid models may be used (as fallback or first choice, by their ranking). */
  allowPaid: boolean;
  /** Only models running on this machine; no remote model, and no CLI agent (they reach the cloud). */
  localOnly: boolean;
  /** Stop a task that has used this many tokens (reported input + output). null: no limit. */
  maxTokensPerTask: number | null;
  /** Stop all routed work for today once this many reported tokens were used. null: no limit. */
  maxTokensPerDay: number | null;
}

export const DEFAULT_LIMITS: RouterLimits = { allowPaid: false, localOnly: false, maxTokensPerTask: null, maxTokensPerDay: null };

function limitsFrom(value: unknown): RouterLimits {
  const v = isRecord(value) ? value : {};
  const cap = (n: unknown): number | null => (typeof n === "number" && Number.isFinite(n) && n > 0 ? Math.floor(n) : null);
  return { allowPaid: v.allowPaid === true, localOnly: v.localOnly === true, maxTokensPerTask: cap(v.maxTokensPerTask), maxTokensPerDay: cap(v.maxTokensPerDay) };
}

export class RouterSettings {
  readonly profiles: ModelProfileRegistry;
  private thinkingValue: ThinkingChoice;
  /**
   * "Require harness-owned writes" (on by default): file changes go through THE-VEL's own Write and
   * Edit tools, which checkpoint every change. A CLI that would edit files with its own tools is only
   * used when the user has allowed that agent direct file access.
   */
  private ownedWritesValue: boolean;
  /** Agents the user has let edit files themselves (snapshot before, diff after). */
  private directValue: Record<string, boolean>;
  private saveTimer: NodeJS.Timeout | null = null;
  private limitsValue: RouterLimits = { ...DEFAULT_LIMITS };

  /** @param files where the benchmark file and measured stats live; left out, memory only (tests). */
  constructor(private readonly settings: SettingsController, private readonly files?: { benchmarks: string; schema: string; stats: string }) {
    const saved = isRecord(settings.read("user").router) ? (settings.read("user").router as Record<string, unknown>) : {};
    this.thinkingValue = saved.thinking === "low" || saved.thinking === "medium" || saved.thinking === "high" ? saved.thinking : "default";
    this.ownedWritesValue = saved.harnessOwnedWrites !== false;
    this.directValue = isRecord(saved.directAccess) ? Object.fromEntries(Object.entries(saved.directAccess).filter(([, v]) => v === true).map(([k]) => [k, true])) : {};
    this.limitsValue = limitsFrom(saved.limits);
    this.profiles = new ModelProfileRegistry((snapshot) => this.saveStats(snapshot));
    if (files === undefined) return;
    try {
      if (!fs.existsSync(files.benchmarks)) {
        fs.mkdirSync(path.dirname(files.benchmarks), { recursive: true });
        fs.writeFileSync(files.benchmarks, JSON.stringify({ $schema: "./model-benchmarks.schema.json", version: 1, entries: [] }, null, 2) + "\n");
      }
      fs.writeFileSync(files.schema, JSON.stringify(BENCHMARK_SCHEMA, null, 2) + "\n");
      this.profiles.setBenchmarks(JSON.parse(fs.readFileSync(files.benchmarks, "utf-8")) as BenchmarkFile);
    } catch { /* a broken file is reported when the user imports one */ }
    try {
      this.profiles.load(JSON.parse(fs.readFileSync(files.stats, "utf-8")) as Record<string, ModelStats>);
    } catch { /* no stats yet */ }
  }

  get thinking(): ThinkingChoice {
    return this.thinkingValue;
  }

  setThinking(value: ThinkingChoice): void {
    this.thinkingValue = value;
    this.save();
  }

  get harnessOwnedWrites(): boolean {
    return this.ownedWritesValue;
  }

  setHarnessOwnedWrites(on: boolean): void {
    this.ownedWritesValue = on;
    this.save();
  }

  /** Whether this agent may edit the project with its own tools. */
  mayActDirectly(agentId: string): boolean {
    return !this.ownedWritesValue || this.directValue[agentId] === true;
  }

  get directAccess(): Record<string, boolean> {
    return { ...this.directValue };
  }

  setDirectAccess(agentId: string, on: boolean): void {
    if (on) this.directValue[agentId] = true;
    else delete this.directValue[agentId];
    this.save();
  }

  get limits(): RouterLimits {
    return { ...this.limitsValue };
  }

  setLimits(patch: Partial<RouterLimits>): RouterLimits {
    this.limitsValue = limitsFrom({ ...this.limitsValue, ...patch });
    this.save();
    return this.limits;
  }

  private save(): void {
    const doc = this.settings.read("user");
    // Only the router's own keys are kept; the old role settings are dropped on the next save.
    this.settings.replace("user", { ...doc, router: { thinking: this.thinkingValue, harnessOwnedWrites: this.ownedWritesValue, directAccess: this.directValue, limits: this.limitsValue } });
  }

  importBenchmarks(doc: unknown): BenchmarkFile {
    const file = validateBenchmarkFile(doc);
    this.profiles.setBenchmarks(file);
    if (this.files !== undefined) fs.writeFileSync(this.files.benchmarks, JSON.stringify({ $schema: "./model-benchmarks.schema.json", ...file }, null, 2) + "\n");
    return file;
  }

  /** A model's prior for a level, 0..100, or undefined when nothing trustworthy is known. */
  prior(modelId: string, axis: "speed" | "coding" | "reasoning"): number | undefined {
    const blended = this.profiles.score(modelId, axis, "medium");
    return blended.confidence === "low" ? undefined : blended.value;
  }

  /** Written at most once a second: a busy run records a sample per step. */
  private saveStats(snapshot: Record<string, ModelStats>): void {
    if (this.files === undefined || this.saveTimer !== null) return;
    this.saveTimer = setTimeout(() => {
      this.saveTimer = null;
      try {
        fs.mkdirSync(path.dirname(this.files!.stats), { recursive: true });
        fs.writeFileSync(this.files!.stats, JSON.stringify(snapshot) + "\n");
      } catch { /* stats are a convenience */ }
    }, 1000);
    this.saveTimer.unref();
  }
}
