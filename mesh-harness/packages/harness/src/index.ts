/**
 * @harness-studio/harness — the agent engine (no HTTP here).
 * Phase 3 scope: AgentLoop, turn executor, built-in tool registry
 * (Read/Write/Edit/Glob/Grep/Bash), token budget helpers, and original
 * system prompt. Permissions/hooks/sessions arrive in Phase 4.
 */
export const HARNESS_VERSION = "0.1.0";

export * from "./loop/runtime-events.js";
export { AgentLoop, type AgentLoopOptions, type TurnResult } from "./loop/agent-loop.js";
export { LoopGuard } from "./loop/loop-guard.js";
export { ProcessRegistry, killTree, composeSignals, AbortError } from "./loop/cancellation.js";
export { executeToolCalls, partitionBatches, type ExecutedCall, type HookStages,
         EXECUTED_RESULT_MAX_CHARS } from "./loop/turn-executor.js";
export { ToolRegistry, defineTool, textOut, errorOut, toToolSchemas,
         type BuiltinTool, type ToolContext, type ToolOut, type ToolImage } from "./tools/registry.js";
export { createBuiltinTools, toProviderToolSchemas, type ToolContextOptions } from "./tools/index.js";
export { LspManager, type LspManagerOptions, type LspServerStatus } from "./lsp/manager.js";
export { LanguageClient, LspUnavailableError, MessageDecoder, encodeMessage, languageIdFor, uriToPath,
         type Diagnostic, type JsonRpcMessage } from "./lsp/client.js";
export { builtinLspServers, loadLspServers, serverForFile, parseLspServerMap, commandAvailable,
         type LspServerSpec, type LspConfigOptions } from "./lsp/servers.js";
export { estimateTokens, checkBudget, calibrationFrom, truncateToolResultsForRequest,
         REQUEST_RESULT_MAX_CHARS } from "./context/budget.js";
export { DEFAULT_SYSTEM_PROMPT } from "./prompts/system-prompt.js";

// Phase 4 exports
export { SessionStore, type InvocationRow, type SessionRow, type TodoItem, type ToolCallState, type TodoStatus, defaultDbPath } from "./sessions/sqlite-store.js";
export { TurnCheckpointer, type CheckpointManifest, type CheckpointManifestFile, type TurnCheckpointerOptions, GUARD_MAX_BYTES } from "./sessions/checkpoints.js";
export { PermissionEngine, type PermissionEngineOptions, type PermissionCall, type PermissionRequest, type PermissionResolution, type PermissionOutcome, Decision, builtinDenyRules } from "./permissions/engine.js";
export { loadPermissionRules, PermissionSettingsDoc } from "./permissions/load.js";
export type { Rule } from "./permissions/rules.js";
export { type PermissionMode } from "./permissions/modes.js";
export { QuestionEngine, type QuestionPayload, type QuestionAnswers, PlanApprovalEngine, type PlanVerdict } from "./loop/questions.js";
export { HookRunner, type HookEvaluator, type HookRunnerOptions, type HookRunContext, type EventHookOutcome, loadHookConfigs } from "./hooks/runner.js";
export { createSpillStore, type SpillStore, type SpillInfo, SPILL_HEAD_CHARS, SPILL_TAIL_CHARS } from "./context/spill.js";
export { PathGuard, type PathGuardResult } from "./permissions/path-guard.js";
export { compactHistory, type CompactionRequest, type CompactionOutcome, buildCompactionPrompt, extractiveSummary, isCompactionSummary, orderCompactedHistory } from "./context/compaction.js";
// Phase 8 security primitives
export { isCredentialEnvName, sanitizeChildEnv, strippedEnvNames, type SanitizeEnvOptions } from "./env.js";
export { assertPublicUrl, isBlockedAddress, blockedRangeLabel, SsrfError, type Lookup, type UrlCheck, type UrlGuardOptions } from "./net/ssrf.js";
export { webFetchTool, htmlToText } from "./tools/webfetch.js";
export { sensitiveFileInCommand } from "./permissions/engine.js";
export { resolveRequestedMode, DEFAULT_PERMISSION_MODE, type ModeOrigin, type ModeDecision } from "./permissions/modes.js";

// Phase 5 exports
export { BUILTIN_COMMANDS, builtinByName, type BuiltinCommand } from "./commands/builtins.js";
export { CommandRouter, type CommandRouterOptions, type CatalogEntry, type ParsedSlash, type CommandOutcome, type McpPromptCommand, parseSlash } from "./commands/router.js";
export { loadCustomCommands, commandRoots, type CustomCommand, type CommandRootSpec, type LoadedCommands, expandCustomCommand, type ExpansionResult, splitArgs } from "./commands/custom.js";
export { loadAgents, type AgentDef } from "./subagents/registry.js";
export { gitBashDescendants } from "./shell.js";
export { classifyFault, type FaultKind } from "./routing/faults.js";
export { isDestructiveCommand } from "./permissions/modes.js";
export * from "./routing/profiles.js";
export { analyzeProjectStack, describeStack, type ProjectStack, type StackItem, type StackFamily } from "./context/project-stack.js";
export { resolveThinking, thinkingForTask, type ThinkingLevel, type ThinkingSetting } from "./routing/thinking.js";
export { duckDuckGoSearch, parseLiteResults, parseSearchResults, type SearchResult } from "./tools/websearch.js";
export { type ModelLimitFailure, type ModelSwitch } from "./loop/agent-loop.js";
export { copyInstallSkills, defaultDataDir, ensureGlobalHome, globalHomePaths, type GlobalHomePaths, type GlobalHomeReport } from "./global-home.js";
export { skillRoots, type SkillRootSpec, scanSkillCatalog, type SkillHeader, type SkillBody, skillCatalogFromBodies } from "./skills/skills.js";
export { initAgentsMd } from "./prompts/assembly.js";
export { assembleSystemPrompt, type AssemblyOptions, type AssembledPrompt, type PromptMode, MODE_INSTRUCTIONS, collectEnvMeta, type EnvMeta, starterAgentsMd } from "./prompts/assembly.js";
export { McpManager, type McpServerConfig, type StdioServerConfig, type HttpClientConfig, type McpServerStatus, type BridgedToolInfo, type McpServerHealth, type McpManagerOptions } from "./mcp/index.js";
export { parseMcpServers, resolveSecretRefs, type SecretResolver, type McpServersMap } from "./mcp/config.js";
export { CONNECTOR_DIRECTORY, McpOAuthProvider, oauthKeyId, type DirectoryConnector, type OAuthStore } from "./mcp/index.js";

export { WorkspaceTrustStore, summarizeWorkspaceConfig, permissionRuleSources, type WorkspaceTrustState, type WorkspaceTrustStatus, type WorkspaceConfigSummary } from "./permissions/workspace-trust.js";

// Extensions: plugins and Claude Code config import
export { listPlugins, installPlugin, removePlugin, setPluginEnabled, setPluginOptions, pluginSecretId, validatePlugin, enabledPluginComponents, pluginComponentsAt, pluginsDir, addMarketplace, removeMarketplace, listMarketplaces, listMarketplacePlugins, installFromMarketplace, type PluginInfo, type PluginOption, type PluginComponents, type MarketplaceInfo, type MarketplacePlugin } from "./plugins/plugins.js";
export { listOutputStyles, outputStyleSection, type OutputStyle } from "./prompts/output-styles.js";
export { autoMemoryFile, autoMemorySection, clearNotes, memoryTool, readNotes } from "./context/auto-memory.js";
export { runStatusLine, statusLineCommand, type StatusLineInput } from "./status-line.js";
export { ScheduleStore, nextRunAfter, parseLoopArgs, type ScheduledTask } from "./schedules.js";
export { backgroundLog, listBackground, runBackgroundCommand, startBackground, stopBackground, type BackgroundJob } from "./background.js";
export { ensureWorktree, listWorktrees, removeWorktree } from "./cli-runtime.js";
export { runEvalSuite, runEvalCommand, parseEvalArgs, findCaseDirs, findPluginRoot, resolveEvalDir, defaultEvalRunner,
         GRADER_TYPES, type EvalCase, type EvalGrader, type EvalSuiteResult, type EvalRunner, type EvalRunRequest } from "./plugins/eval.js";
export { scanClaudeConfig, applyClaudeImport, type ClaudeImportPreview, type ClaudeImportSelection, type ClaudeImportReport, type ImportableMcpServer } from "./compat/claude-import.js";
export { createComputerTool, createDesktopRunner, parseKeyCombo, scaleToRgba, toScreenPoint, type DesktopNative, type DesktopRunner } from "./tools/computer.js";
export { listBackgroundShells, shutdownBackgroundShells, stopBackgroundShell, type BackgroundShellView } from "./tools/background-shells.js";
export { bashTool } from "./tools/bash.js";
export { findGitBash, findPowerShell, resolveShell, type ShellInfo } from "./shell.js";
export { normalizeHookSettings, HOOK_EVENTS, type HookConfig, type HookEventName, type HookPayload } from "./hooks/events.js";

export { ageToolResults, DEFAULT_AGE, type AgeOptions } from "./context/aging.js";
export { buildHandoff, renderHandoff, hasWorkSoFar, HANDOFF_SCHEMA_VERSION, type TaskHandoff } from "./context/handoff.js";
