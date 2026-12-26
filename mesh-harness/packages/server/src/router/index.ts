import crypto from "node:crypto";
/**
 * The router as a model the session can pick: "Universal Router · Auto". A session on it sends
 * each prompt through the router to a model on this device, which does the work in the folder.
 */
import type { HarnessModelRequest, ModelInfo, ProviderAdapter, ProviderAuthContext, ProviderEvent } from "@harness-studio/providers";
import type { TaskHandoff } from "@harness-studio/harness";
import type { ModelRouter, Resolve, RouteState } from "./models.js";

export { Router, envelopeFor, type Attempt, type Candidate, type Decision } from "./router.js";
export { ratePrompt, type Difficulty, type Rating } from "./rate.js";
export { RouterSettings, type ThinkingChoice } from "./settings.js";
export type { Transport } from "./transports.js";
export { ModelRouter, type DirectModel, type ModelCandidate, type ModelSource, type Resolve } from "./models.js";
export { textModePrompt, parseReply, parseStructured, cliTextStream, type Way } from "./cli-text.js";
export { Connections, waysFromHelp, tryWay, type Connection, type WayOption } from "./connect.js";

/** The model a session picks to use the router: "router" / "auto". */
export const ROUTER_PROVIDER = "router";

export class RouterAdapter implements ProviderAdapter {
  readonly id = ROUTER_PROVIDER as never;
  readonly displayName = "Universal Router";
  readonly capabilities = { vision: false, thinking: true, tools: true, batch: false };
  /** The model doing the prompt in progress, kept across its steps. */
  private readonly state: RouteState;

  constructor(private readonly router: ModelRouter, private readonly cwd: string, resolve: Resolve, recordHandoff?: (handoff: TaskHandoff) => void) {
    this.state = { key: crypto.randomUUID(), current: null, queue: [], rating: null, resolve, ...(recordHandoff !== undefined ? { recordHandoff } : {}) };
  }

  /** THE-VEL runs the tools, so the router is a model that takes them. */
  static model(): ModelInfo {
    return { provider: ROUTER_PROVIDER as never, id: "auto", contextWindow: 128_000, maxOutputTokens: 0, supportsVision: false, supportsTools: true, supportsThinking: true, source: "config" } as ModelInfo;
  }

  async listModels(): Promise<ModelInfo[]> {
    return [RouterAdapter.model()];
  }

  async testConnection(): Promise<{ ok: boolean; latencyMs: number }> {
    return { ok: true, latencyMs: 0 };
  }

  stream(req: HarnessModelRequest, _ctx: ProviderAuthContext, signal: AbortSignal): AsyncIterable<ProviderEvent> {
    return this.router.stream(this.state, req, this.cwd, signal);
  }
}
