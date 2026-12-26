/**
 * Free-model labelling (provider-agnostic). Providers expose zero-cost models
 * differently — OpenRouter embeds ":free" ids and already writes "(free)" into
 * the display name, gateways use `pricing: {prompt: 0, completion: 0}` or a
 * `free: true` flag. The UI convention is a single "Name (free)" suffix.
 */
export function freeLabel(name: string): string {
  return /\(free\)\s*$/i.test(name) ? name : `${name} (free)`;
}

/** True when a model costs nothing on both sides (per-1M USD). */
export function isFreePrice(inputPerMTok?: number, outputPerMTok?: number): boolean {
  return inputPerMTok === 0 && outputPerMTok === 0;
}
