/**
 * How hard a model should think for a task, from what the task asks for and what the
 * project is built in. Applied as the effort setting, which models that support it use
 * (Anthropic's, Gemini's thinking models, OpenAI-format reasoning models); others ignore it.
 */
import type { ProjectStack } from "../context/project-stack.js";

export type ThinkingLevel = "low" | "medium" | "high";
export type ThinkingSetting = ThinkingLevel | "auto";

const HIGH = /\b(architect\w*|design (?:the|a|an)?\s*(?:system|schema|protocol|api)|blueprint|dag|race condition|deadlock|concurren\w+|thread[- ]safe|memory (?:leak|safety)|undefined behaviou?r|refactor\w* (?:across|the whole|all|every)|cross[- ]file|migrat\w+ (?:the|from|to)|security (?:audit|review)|performance (?:problem|issue|bottleneck)|why (?:does|is) .* (?:crash|hang|leak)|low[- ]level|kernel|lock[- ]free|ipc)\b/i;
const LOW = /\b(boilerplate|scaffold|rename|typo|format\w*|lint|commit message|changelog|readme|docs?\b|documentation|comment|syntax|config(?:uration)? (?:file|format)|\.gitignore|bump (?:the )?version|translate|summari[sz]e|explain (?:this|what))\b/i;

export function thinkingForTask(prompt: string, stack?: ProjectStack): ThinkingLevel {
  if (HIGH.test(prompt)) return "high";
  if (LOW.test(prompt) && prompt.length < 400) return "low";
  // Systems code makes ordinary feature work harder to get right.
  if (stack?.suggestedThinking === "high") return "high";
  return "medium";
}

export function resolveThinking(setting: ThinkingSetting | undefined, prompt: string, stack?: ProjectStack): ThinkingLevel | undefined {
  if (setting === undefined) return undefined;
  return setting === "auto" ? thinkingForTask(prompt, stack) : setting;
}
