/**
 * The part of THE-VEL's system prompt written for each prompt. THE-VEL's base prompt (identity,
 * mode, AGENTS.md memory, environment, skills) stays the same for the session; this section is
 * made from the user's prompt itself: what kind of problem it is, how big, which files it names,
 * and the way THE-VEL wants that kind of problem worked. Whatever model takes the prompt gets it,
 * so a small free model and a strong one work the task the same way, inside THE-VEL's loop.
 */
import type { Rating } from "./rate.js";

export type TaskKind = "bug fix" | "new feature" | "refactor" | "tests" | "question" | "setup" | "docs" | "review" | "task";

const KINDS: Array<{ kind: TaskKind; when: RegExp }> = [
  { kind: "bug fix", when: /\b(fix|bug|broken|crash(es|ing)?|error|exception|fails?|failing|not working|doesn'?t work|stack ?trace|traceback|regression)\b/i },
  { kind: "tests", when: /\b(write|add|missing)\b.*\btests?\b|\bunit tests?\b|\bcoverage\b|\btest (suite|case)s?\b/i },
  { kind: "refactor", when: /\b(refactor|restructure|clean ?up|rename|extract|simplify|reorgani[sz]e|migrate|split)\b/i },
  { kind: "review", when: /\b(review|audit|check (my|the|this) code|find (bugs|issues))\b/i },
  { kind: "setup", when: /\b(install|set ?up|configure|scaffold|init(iali[sz]e)?|deploy|docker|ci\b|dependenc)/i },
  { kind: "docs", when: /\b(readme|document(ation)?|docs?\b|comments?|changelog)\b/i },
  // A question about building something is still a question.
  { kind: "question", when: /^\s*(what|why|how|where|when|which|who|is|are|does|do|explain|tell me)\b|\?\s*$/i },
  { kind: "new feature", when: /\b(add|build|create|make|implement|new|generate|write)\b/i },
];

export function taskKind(prompt: string): TaskKind {
  return KINDS.find((k) => k.when.test(prompt))?.kind ?? "task";
}

const HOW: Record<TaskKind, string[]> = {
  "bug fix": [
    "Find the cause before changing anything: read the code the error points at and reproduce it if a command can.",
    "Fix the cause, not the symptom, with the smallest change; then run the failing case again and show it passes.",
  ],
  "new feature": [
    "Look at how the project already does similar things and follow that; put new files where its layout says.",
    "Build it fully (files, wiring, dependencies), then run or try it and say how you checked it.",
  ],
  refactor: [
    "Keep behaviour exactly the same. Read every place you change and every caller of it first.",
    "Change in small steps and run the tests or typecheck after them.",
  ],
  tests: [
    "Read the code under test and the project's existing tests; use the same framework and style.",
    "Cover the normal case, edge cases and failures; run the tests and report the result.",
  ],
  question: [
    "Answer from the code: read what is needed and point to files and lines. Don't change files unless asked.",
  ],
  setup: [
    "Check what is already installed or configured before adding anything; prefer the project's own tooling.",
    "Run the setup, then confirm it works (version, a build, the app starting).",
  ],
  docs: [
    "Read the code being described so the text matches what it really does; keep the project's tone.",
  ],
  review: [
    "Read the code closely and report concrete problems with file and line, most serious first; change nothing unless asked.",
  ],
  task: [
    "Work out what is being asked, read what you need, do it, and check the result.",
  ],
};

const SIZE: Record<Rating["level"], string> = {
  easy: "Small task: do it directly, without a long plan.",
  medium: "Medium task: a short plan in your head, then the work, then a check.",
  hard: "Large task: make a plan first (the steps, the files), work through it in order, and check each part before the next.",
};

/** File names and paths the prompt mentions, so the model starts there. */
function namedFiles(prompt: string): string[] {
  const found = prompt.match(/(?:[\w.-]+[\\/])*[\w-]+\.(?:[cm]?[jt]sx?|py|go|rs|java|kt|rb|php|cs|cpp|c|h|json|ya?ml|toml|md|html|css|scss|sql|sh|ps1)\b/gi) ?? [];
  return [...new Set(found)].slice(0, 8);
}

/** The section of the system prompt for this prompt. */
export function taskBrief(prompt: string, rating: Rating): string {
  const kind = taskKind(prompt);
  const files = namedFiles(prompt);
  return [
    "# This task (written by THE-VEL for this prompt)",
    "Kind: " + kind + ". Size: " + rating.level + ".",
    SIZE[rating.level],
    ...HOW[kind],
    ...(files.length > 0 ? ["Start with the files the user named: " + files.join(", ") + "."] : []),
    "You are the brain; THE-VEL is the harness. Use THE-VEL's tools to read, change and run things, and rely only on their results.",
  ].join("\n");
}
