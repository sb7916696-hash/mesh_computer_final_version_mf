/**
 * Model profiles: what the router knows about how good each model is, per capability.
 *
 * Two sources are blended. Priors come from the user's `model-benchmarks.json`, each entry
 * with its source and date; THE-VEL ships none, so nothing here is made up. Live numbers come
 * from this machine: how fast a model answers and how often its requests go through. A model
 * with no data at all scores a neutral 50 with low confidence. The more live samples a model
 * has, the more they count: priors lead on day one, measurements after a few dozen steps.
 */
export const AXES = ["reasoning", "coding", "toolUse", "speed", "reliability"] as const;
export type Axis = (typeof AXES)[number];

export interface BenchmarkEntry {
  /** A regular expression matched against "provider/model". */
  match: string;
  scores: Partial<Record<Axis, number>>;
  /** Where the numbers come from, such as a leaderboard's address. */
  source: string;
  /** When they were taken, YYYY-MM-DD. */
  asOf: string;
}

export interface BenchmarkFile {
  $schema?: string;
  version: 1;
  entries: BenchmarkEntry[];
}

interface LiveAxis {
  value: number;
  samples: number;
}

export interface CalibrationResult {
  value: number;
  /** Tasks it is based on. */
  tasks: number;
  at: number;
}

export interface ModelStats {
  live: Partial<Record<Axis, LiveAxis>>;
  /** Scores from the calibration tasks, by thinking level ("default" when none was set). */
  calibration?: Record<string, Partial<Record<Axis, CalibrationResult>>>;
  /** Requests that went through and that failed, for reliability. */
  ok: number;
  failed: number;
  lastSeen: number;
}

export interface BlendedScore {
  value: number;
  confidence: "low" | "medium" | "high";
  prior?: { value: number; source: string; asOf: string };
  calibration?: CalibrationResult;
  live?: LiveAxis;
}

/** How much one new sample moves the running average. */
const ALPHA = 0.2;
/** Samples at which live data counts as much as the prior. */
const HALF_WEIGHT_SAMPLES = 8;
const NEUTRAL = 50;

export function validateBenchmarkFile(doc: unknown): BenchmarkFile {
  const fail = (why: string): never => {
    throw new Error("model-benchmarks.json: " + why);
  };
  if (typeof doc !== "object" || doc === null) return fail("not an object");
  const raw = doc as { version?: unknown; entries?: unknown };
  if (raw.version !== 1) fail("version must be 1");
  if (!Array.isArray(raw.entries)) return fail("entries must be a list");
  const entries = raw.entries.map((e, i): BenchmarkEntry => {
    const entry = e as Partial<BenchmarkEntry>;
    if (typeof entry.match !== "string" || entry.match === "") fail("entry " + i + " needs a match pattern");
    try {
      new RegExp(entry.match as string, "i");
    } catch {
      fail("entry " + i + " has a broken pattern: " + String(entry.match));
    }
    if (typeof entry.source !== "string" || entry.source.trim() === "") fail("entry " + i + " needs a source");
    if (typeof entry.asOf !== "string" || !/^\d{4}-\d{2}-\d{2}$/.test(entry.asOf)) fail("entry " + i + " needs asOf as YYYY-MM-DD");
    const scores: Partial<Record<Axis, number>> = {};
    for (const axis of AXES) {
      const v = (entry.scores as Record<string, unknown> | undefined)?.[axis];
      if (v === undefined) continue;
      if (typeof v !== "number" || v < 0 || v > 100) fail("entry " + i + ": " + axis + " must be 0 to 100");
      scores[axis] = v as number;
    }
    return { match: entry.match as string, scores, source: (entry.source as string).trim(), asOf: entry.asOf as string };
  });
  return { version: 1, entries };
}

export class ModelProfileRegistry {
  private benchmarks: BenchmarkFile = { version: 1, entries: [] };
  private readonly stats = new Map<string, ModelStats>();

  constructor(private readonly persist?: (snapshot: Record<string, ModelStats>) => void, private readonly now: () => number = Date.now) {}

  setBenchmarks(file: BenchmarkFile): void {
    this.benchmarks = validateBenchmarkFile(file);
  }

  getBenchmarks(): BenchmarkFile {
    return this.benchmarks;
  }

  load(snapshot: Record<string, ModelStats>): void {
    for (const [key, value] of Object.entries(snapshot)) this.stats.set(key, value);
  }

  snapshot(): Record<string, ModelStats> {
    return Object.fromEntries(this.stats);
  }

  reset(): void {
    this.stats.clear();
    this.persist?.({});
  }

  private entry(key: string): ModelStats {
    let s = this.stats.get(key);
    if (s === undefined) {
      s = { live: {}, ok: 0, failed: 0, lastSeen: this.now() };
      this.stats.set(key, s);
    }
    return s;
  }

  private observe(s: ModelStats, axis: Axis, value: number): void {
    const prev = s.live[axis];
    s.live[axis] = prev === undefined ? { value, samples: 1 } : { value: prev.value + ALPHA * (value - prev.value), samples: prev.samples + 1 };
  }

  /** A request went through: its speed (output tokens a second, 100/s or more scores 100). */
  recordSuccess(key: string, latencyMs: number, outputTokens: number): void {
    const s = this.entry(key);
    s.ok++;
    s.lastSeen = this.now();
    if (latencyMs > 0 && outputTokens > 0) this.observe(s, "speed", Math.min(100, (outputTokens / latencyMs) * 1000));
    this.observe(s, "reliability", 100);
    this.persist?.(this.snapshot());
  }

  recordFailure(key: string): void {
    const s = this.entry(key);
    s.failed++;
    s.lastSeen = this.now();
    this.observe(s, "reliability", 0);
    this.persist?.(this.snapshot());
  }

  recordCalibration(key: string, level: string, axis: Axis, value: number, tasks: number): void {
    const s = this.entry(key);
    s.calibration ??= {};
    s.calibration[level] = { ...(s.calibration[level] ?? {}), [axis]: { value: Math.round(value), tasks, at: this.now() } };
    this.persist?.(this.snapshot());
  }

  /** A tool call the service accepted (100) or rejected (0), for tool-use reliability. */
  recordToolCall(key: string, accepted: boolean): void {
    this.observe(this.entry(key), "toolUse", accepted ? 100 : 0);
    this.persist?.(this.snapshot());
  }

  prior(key: string, axis: Axis): BlendedScore["prior"] | undefined {
    for (const entry of this.benchmarks.entries) {
      const value = entry.scores[axis];
      if (value !== undefined && new RegExp(entry.match, "i").test(key)) return { value, source: entry.source, asOf: entry.asOf };
    }
    return undefined;
  }

  /**
   * The prior, the calibration result for this thinking level (or any level, if there is
   * none at it) and the live average. Measured here counts twice a published number; live
   * data gains weight with every sample, as it describes the work this user actually does.
   */
  score(key: string, axis: Axis, level = "default"): BlendedScore {
    const prior = this.prior(key, axis);
    const stats = this.stats.get(key);
    const live = stats?.live[axis];
    const calibration = stats?.calibration?.[level]?.[axis] ?? Object.values(stats?.calibration ?? {}).map((c) => c[axis]).find((c) => c !== undefined);
    const parts: Array<[number, number]> = [];
    if (prior !== undefined) parts.push([prior.value, 1]);
    if (calibration !== undefined) parts.push([calibration.value, 2]);
    if (live !== undefined) parts.push([live.value, (live.samples / HALF_WEIGHT_SAMPLES) * 2]);
    if (parts.length === 0) return { value: NEUTRAL, confidence: "low" };
    const total = parts.reduce((sum, [, w]) => sum + w, 0);
    const value = Math.round(parts.reduce((sum, [v, w]) => sum + v * w, 0) / total);
    const confidence = calibration !== undefined || (live?.samples ?? 0) >= 20 || (prior !== undefined && (live?.samples ?? 0) >= 5) ? "high" : "medium";
    return { value, confidence, ...(prior !== undefined ? { prior } : {}), ...(calibration !== undefined ? { calibration } : {}), ...(live !== undefined ? { live } : {}) };
  }

  stat(key: string): ModelStats | undefined {
    return this.stats.get(key);
  }
}

/** The schema shipped next to the user's file, so editors can check it. */
export const BENCHMARK_SCHEMA = {
  $schema: "https://json-schema.org/draft/2020-12/schema",
  title: "THE-VEL model benchmarks",
  type: "object",
  required: ["version", "entries"],
  properties: {
    version: { const: 1 },
    entries: {
      type: "array",
      items: {
        type: "object",
        required: ["match", "scores", "source", "asOf"],
        properties: {
          match: { type: "string", description: "Regular expression matched against provider/model, case-insensitive" },
          scores: {
            type: "object",
            properties: Object.fromEntries(AXES.map((a) => [a, { type: "number", minimum: 0, maximum: 100 }])),
            additionalProperties: false,
          },
          source: { type: "string", minLength: 1, description: "Where the numbers come from" },
          asOf: { type: "string", pattern: "^\\d{4}-\\d{2}-\\d{2}$" },
        },
      },
    },
  },
} as const;
