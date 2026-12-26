/**
 * @harness-studio/shared — zod schemas and provider-neutral types shared by
 * every package. All cross-boundary payloads (REST bodies, SSE events, config)
 * are validated with schemas defined here.
 */

export const APP_NAME = "the-vel";

/** Server binds to loopback only; the UI and server share a machine. */
export const BIND_HOST = "127.0.0.1";

/** Default HTTP port for the harness server (master prompt requirement). */
export const DEFAULT_PORT = 4747;

export const VERSION = "0.1.0";

export * from "./messages.js";
export * from "./dtos.js";
export * from "./extensions.js";
