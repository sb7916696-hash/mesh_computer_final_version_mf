/**
 * @harness-studio/providers — barrel. Exports the provider contract, shared
 * streaming plumbing, tool-schema normalization, JSON tool fallback, the
 * registry + catalog, a default registry with every built-in adapter wired,
 * and the OpenAI-wire reusable core (used by openai/openrouter/zai/compat).
 */
export * from "./types.js";
export * from "./sse.js";
export { freeLabel, isFreePrice } from "./free-label.js";
export * from "./normalize-tools.js";
export * from "./json-tool-fallback.js";
export {
  ProviderRegistry,
  loadStaticCatalog,
  catalogForProvider,
  applyCatalogOverrides,
  secretKeyFor,
} from "./registry.js";
export type { CatalogOverride } from "./registry.js";

export { streamOpenAIStyle, buildOpenAIMessages } from "./adapters/openai-style.js";
export type { OpenAIStyleParams } from "./adapters/openai-style.js";
export { buildAnthropicMessages } from "./adapters/anthropic.js";
export { buildGeminiContents } from "./adapters/gemini.js";

export { PROVIDER_DIRECTORY, urlPlaceholders } from "./directory.js";
export type { DirectoryProvider } from "./directory.js";

export { OpenAIAdapter } from "./adapters/openai.js";
export { OpenRouterAdapter } from "./adapters/openrouter.js";
export { ZaiAdapter } from "./adapters/zai.js";
export { OpenAICompatAdapter } from "./adapters/openai-compat.js";
export type { OpenAICompatProfile, OpenAICompatOptions } from "./adapters/openai-compat.js";
export { AnthropicAdapter } from "./adapters/anthropic.js";
export { GeminiAdapter } from "./adapters/gemini.js";
export { OllamaAdapter } from "./adapters/ollama.js";

import { ProviderRegistry } from "./registry.js";
import { AnthropicAdapter } from "./adapters/anthropic.js";
import { OpenAIAdapter } from "./adapters/openai.js";
import { GeminiAdapter } from "./adapters/gemini.js";
import { OpenRouterAdapter } from "./adapters/openrouter.js";
import { ZaiAdapter } from "./adapters/zai.js";
import { OllamaAdapter } from "./adapters/ollama.js";

/**
 * All built-in adapters, no key material touched. `openai-compat` is NOT
 * registered here: those adapters are instantiated per profile from session
 * config (master §8), keyed by profile name.
 */
export function createDefaultRegistry(): ProviderRegistry {
  const registry = new ProviderRegistry();
  const adapters = [
    new AnthropicAdapter(),
    new OpenAIAdapter(),
    new GeminiAdapter(),
    new OpenRouterAdapter(),
    new ZaiAdapter(),
    new OllamaAdapter(),
  ];
  for (const a of adapters) registry.register(a);
  return registry;
}
