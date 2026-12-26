/** Slash commands (spec 7) barrel exports. */
export { BUILTIN_COMMANDS, builtinByName } from "./builtins.js";
export type { BuiltinCommand, CommandRuntime } from "./builtins.js";
export { loadCustomCommands, expandCustomCommand, splitArgs, commandRoots } from "./custom.js";
export type { CustomCommand, CommandRootSpec, ExpansionResult, LoadedCommands } from "./custom.js";
export { parseSlash, CommandRouter } from "./router.js";
export type { CatalogEntry, McpPromptCommand, CommandOutcome, CommandRouterOptions, ParsedSlash } from "./router.js";
