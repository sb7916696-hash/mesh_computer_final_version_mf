/**
 * How hard a prompt is: easy, medium or hard, from its words, size and shape. Free and
 * instant, so every prompt gets it with no model call.
 */
export type Difficulty = "easy" | "medium" | "hard";

export interface Rating {
  level: Difficulty;
  /** 0..1: how clear the rules were. */
  confidence: number;
  why: string[];
}

const HARD = /\b(architect\w*|design (?:a|the) system|refactor\w*|migrat\w*|race condition|deadlock|memory leak|concurren\w*|security audit|vulnerab\w*|performance (?:issue|problem)|optimi[sz]e\w*|from scratch|whole (?:project|app|codebase)|all (?:the )?files|end[- ]to[- ]end|production[- ]ready|full[- ]stack|e-?commerce|authentication|distributed|scal(?:e|able|ing))\b/i;
const MEDIUM = /\b(implement\w*|add (?:a |an )?(?:feature|endpoint|page|route|test)|write (?:a |the )?tests?|integrat\w*|build (?:a|an|the)|create (?:a|an|the)|fix (?:a|the) bug|debug\w*|api|component|module|function that|script that|parse|convert)\b/i;
const EASY = /\b(typo|rename|format\w*|comment\w*|docstring|readme|explain|what is|what does|how do i|summari[sz]e|translate|list|boilerplate|hello world|one[- ]liner|small change|quick)\b/i;
const FILE = /[\w./-]+\.(?:ts|tsx|js|jsx|py|rs|go|java|cs|cpp|c|rb|php|kt|swift|vue|svelte|html|css|sql|md|json|ya?ml)\b/g;

export function ratePrompt(prompt: string): Rating {
  const why: string[] = [];
  let score = 0;
  const words = prompt.trim().split(/\s+/).filter(Boolean).length;
  const hard = HARD.exec(prompt);
  if (hard !== null) {
    score += 3;
    why.push("asks for " + hard[0].toLowerCase());
  }
  const medium = MEDIUM.exec(prompt);
  if (medium !== null) {
    score += 1.5;
    why.push("asks to " + medium[0].toLowerCase());
  }
  const easy = EASY.exec(prompt);
  if (easy !== null) {
    score -= 1.5;
    why.push("small task (" + easy[0].toLowerCase() + ")");
  }
  const files = (prompt.match(FILE) ?? []).length;
  if (files >= 3) {
    score += 2;
    why.push(files + " files named");
  }
  if (/\n\s*at |Traceback|Exception|Error:|stack trace|failing test/i.test(prompt)) {
    score += 1;
    why.push("has an error or stack trace");
  }
  if (words > 120) {
    score += 1.5;
    why.push(words + " words long");
  } else if (words > 40) {
    score += 0.5;
  } else if (words < 8 && score <= 0) {
    score -= 1;
    why.push("short");
  }
  const level: Difficulty = score >= 3 ? "hard" : score >= 1 ? "medium" : "easy";
  // Near a boundary the rules are less sure.
  const distance = Math.min(Math.abs(score - 1), Math.abs(score - 3));
  return { level, confidence: Math.min(1, 0.4 + distance / 3), why: why.length > 0 ? why : ["nothing special asked"] };
}

/** Greetings, thanks and small talk. Anything naming code, files or an action is not one of these. */
const SMALL_TALK = /^(?:hi+|hey+|hello+|hiya|yo|sup|howdy|greetings|good (?:morning|afternoon|evening|night)|thanks?(?: you)?|thank u|thx|ty|cheers|ok(?:ay)?|cool|nice|great|bye|goodbye|see you|how are you(?: doing)?|how's it going|what's up|who are you|what are you|what can you do|are you there)\b/i;
const WORK_WORDS = /\b(?:code|file|files|folder|project|repo|repository|function|class|bug|error|fix|build|create|make|write|add|delete|remove|run|test|install|deploy|implement|refactor|change|update|edit|debug|explain|api|app|page|script|hello world|python|javascript|typescript|java|rust|golang|html|css|sql|react|node)\b/i;

/**
 * A conversational prompt ("hi", "thanks", "who are you"): answered on the fast path, with no
 * agent scan, no connection work, no brief and no tools sent. Strict on purpose: a wrong "no"
 * only costs the normal path, a wrong "yes" would leave a real task without tools.
 */
export function isConversation(prompt: string): boolean {
  const text = prompt.trim();
  if (text === "" || text.length > 80 || text.split(/\s+/).length > 12) return false;
  if ((text.match(FILE) ?? []).length > 0 || WORK_WORDS.test(text) || /[`{}<>/\\]/.test(text)) return false;
  return SMALL_TALK.test(text.replace(/^[^a-z]+/i, ""));
}
