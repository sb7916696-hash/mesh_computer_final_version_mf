/**
 * Tiny fuzzy matcher for the `/` command and `@` file popovers (spec 16).
 * Scoring is intentionally simple: subsequence match with prefix and
 * word-boundary bonuses so "sidx" finds "src/index.ts" and "h" ranks "help"
 * above "checkpoint".
 */

export interface FuzzyResult<T> {
  item: T;
  score: number;
  /** Indexes of matched characters in the haystack (for highlighting). */
  positions: number[];
}

const SEPARATORS = new Set(["/", "\\", "-", "_", ".", ":", " "]);

export function fuzzyScore(query: string, haystack: string, positions?: number[]): number | null {
  if (query.length === 0) return 1;
  const needle = query.toLowerCase();
  const text = haystack.toLowerCase();
  let score = 0;
  let cursor = 0;
  let previous = -2;

  for (let i = 0; i < needle.length; i += 1) {
    const ch = needle.charAt(i);
    if (ch === " ") continue;
    const found = text.indexOf(ch, cursor);
    if (found < 0) return null;

    score += 1;
    if (found === previous + 1) score += 4; // consecutive run
    if (found === 0) score += 8; // leading match
    if (found > 0 && SEPARATORS.has(text.charAt(found - 1))) score += 6; // word boundary
    // Penalise late matches slightly so early hits win ties.
    score -= Math.min(found, 12) * 0.05;

    positions?.push(found);
    previous = found;
    cursor = found + 1;
  }
  return score;
}

export function fuzzyFilter<T>(
  items: readonly T[],
  query: string,
  key: (item: T) => string,
): FuzzyResult<T>[] {
  const out: FuzzyResult<T>[] = [];
  for (const item of items) {
    const positions: number[] = [];
    const score = fuzzyScore(query, key(item), positions);
    if (score !== null) out.push({ item, score, positions });
  }
  out.sort((a, b) => (b.score === a.score ? 0 : b.score - a.score));
  return out;
}
