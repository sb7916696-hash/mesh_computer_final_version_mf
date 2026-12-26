/**
 * registry.ts (spec 13): provider registry + static model catalog.
 * `models.json` is an original, public-docs-based compilation; `discovered`
 * (ollama/openrouter-live) and `config` overrides merge on top.
 */
import type {
  ModelInfo,
  ProviderAdapter,
  ProviderId,
} from "./types.js";
import { ModelInfoSchema } from "./types.js";
import catalogJson from "./models.json" with { type: "json" };

export interface ProviderRegistryEntry {
  id: ProviderId;
  adapter: ProviderAdapter;
}

export class ProviderRegistry {
  private readonly entries = new Map<ProviderId, ProviderAdapter>();

  register(adapter: ProviderAdapter): void {
    this.entries.set(adapter.id, adapter);
  }

  get(id: ProviderId): ProviderAdapter | undefined {
    return this.entries.get(id);
  }

  require(id: ProviderId): ProviderAdapter {
    const adapter = this.entries.get(id);
    if (!adapter) {
      throw new Error(`provider not registered: ${id}`);
    }
    return adapter;
  }

  list(): ProviderAdapter[] {
    return [...this.entries.values()].sort((a, b) => a.id.localeCompare(b.id));
  }
}

/**
 * Loads + validates the static catalog bundled with the package.
 * Unknown provider ids are dropped with a warning (never crash start-up).
 */
export function loadStaticCatalog(): ModelInfo[] {
  const parsed = catalogJson as { entries?: unknown[] };
  const out: ModelInfo[] = [];
  for (const entry of parsed.entries ?? []) {
    const result = ModelInfoSchema.safeParse(entry);
    if (result.success) out.push(result.data);
    else console.warn("[providers] catalog entry skipped:", result.error.issues[0]?.message);
  }
  return out;
}

export function catalogForProvider(provider: ProviderId, catalog: ModelInfo[]): ModelInfo[] {
  return catalog.filter((m) => m.provider === provider);
}

/** Session/config overrides (`/model`, settings), e.g. custom contextWindow. */
export interface CatalogOverride {
  model: string;
  contextWindow?: number;
  maxOutputTokens?: number;
  supportsVision?: boolean;
  supportsTools?: boolean;
  supportsThinking?: boolean;
}

export function applyCatalogOverrides(
  base: ModelInfo[],
  provider: ProviderId,
  overrides: CatalogOverride[] = [],
): ModelInfo[] {
  const out = base.slice();
  for (const o of overrides) {
    const idx = out.findIndex((m) => m.provider === provider && m.id === o.model);
    if (idx >= 0) {
      const existing = out[idx];
      if (existing) {
        out[idx] = {
          ...existing,
          ...(o.contextWindow !== undefined ? { contextWindow: o.contextWindow } : {}),
          ...(o.maxOutputTokens !== undefined ? { maxOutputTokens: o.maxOutputTokens } : {}),
          ...(o.supportsVision !== undefined ? { supportsVision: o.supportsVision } : {}),
          ...(o.supportsTools !== undefined ? { supportsTools: o.supportsTools } : {}),
          ...(o.supportsThinking !== undefined ? { supportsThinking: o.supportsThinking } : {}),
          source: "config",
        };
      }
    } else {
      out.push({
        provider,
        id: o.model,
        contextWindow: o.contextWindow ?? 0,
        maxOutputTokens: o.maxOutputTokens ?? 0,
        supportsVision: o.supportsVision ?? false,
        supportsTools: o.supportsTools ?? false,
        supportsThinking: o.supportsThinking ?? false,
        source: "config",
      });
    }
  }
  return out;
}

/** Vault key id convention: `provider:<id>` (spec 15). */
export function secretKeyFor(provider: ProviderId): string {
  return `provider:${provider}`;
}
