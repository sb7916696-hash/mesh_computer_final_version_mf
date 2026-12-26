/**
 * Why a model or agent could not answer, and what to do about it. The states are handled
 * differently, so they are kept apart:
 *
 * - BUSY: 5xx, "high demand", no capacity, a dropped connection or timeout. Not a quota event:
 *   try it again soon, with growing waits if it keeps happening (router.ts strikes).
 * - RATE_LIMITED: a per-minute or per-second cap (429, "tokens per minute"). Wait as long as the
 *   provider says (Retry-After, reset headers), then try again.
 * - QUOTA_EXHAUSTED: a daily or monthly allowance used up. Not tried again until its reset.
 * - BILLING_REQUIRED: the account has no credit or hit its billing limit (402, "add credits",
 *   "payment method"). Only the user can fix it, so it is checked again rarely.
 * - AUTH: not signed in or the key/account is refused.
 * - CAPABILITY_MISMATCH: this account may not use this model (403 naming the model).
 * - CONTEXT_LIMIT: the request is too big for this model. The model is fine, so it is NOT rested:
 *   the next model with room takes this step.
 *
 * Decided ONLY from an HTTP status, the error kind a provider adapter mapped from its structured
 * error, reset headers, or an error string providers document for these cases. Never from the text
 * a model or agent wrote: on 2026-11-06 the user's own task text, echoed back in an agent's output,
 * was read as "rate limit" and healthy models were set aside as drained.
 *
 * Every wait says where it came from (`basis`): "provider" (a header or body gave the time) or
 * "assumed" (a documented default, shown as assumed). Nothing here claims a reset time it didn't read.
 */
export type Availability = "BUSY" | "RATE_LIMITED" | "QUOTA_EXHAUSTED" | "BILLING_REQUIRED" | "AUTH" | "CAPABILITY_MISMATCH" | "CONTEXT_LIMIT";

export interface Unavailable {
  state: Availability;
  /** When to try again. */
  until: number;
  /** The provider's own words, shortened. */
  reason: string;
  /** Whether the allowance belongs to this model, to the whole account, or isn't said. */
  scope?: "model" | "account" | "unknown";
  /** Where `until` came from. */
  basis?: "provider" | "assumed";
}

export interface ErrorFacts {
  kind?: string;
  status?: number;
  detail?: string;
  retryAfterMs?: number;
  /** An absolute reset time the provider gave (headers or body), epoch ms. */
  resetAt?: number;
}

/** The error strings providers use for these cases (seen on this machine or in their docs). */
const QUOTA_STRINGS = /free-models-per-day|exceeded your current quota|insufficient[_ ]quota|daily (?:request |token )?(?:limit|quota) (?:reached|exceeded)|monthly (?:limit|quota) (?:reached|exceeded)|usage limit reached|usage exceeded|used all (?:of )?(?:your |the |its )?(?:\w+ )?(?:free )?(?:messages|requests|credits|tokens)|subscribe to (?:opencode )?go\b/i;
/** The account has no credit, or hit its billing limit: the user has to add credit or raise it. */
const BILLING_STRINGS = /insufficient credits|never purchased credits|billing hard limit|out of credits|credit balance is too low|add credits to your account|please add credits|add (?:a )?payment method|payment required|purchase (?:more )?credits/i;
const RATE_STRINGS = /tokens per minute|requests per minute|\(TPM\)|\(RPM\)|per[- ]minute|too many requests/i;
const BUSY_STRINGS = /high demand|no capacity|overloaded|temporarily unavailable|service unavailable/i;
const AUTH_STRINGS = /not logged in|not signed in|please log ?in|you must (?:authenticate|log ?in|sign ?in)|sign ?in required|please run \/login|unauthori[sz]ed|invalid api key|authentication (?:failed|required)|login to openrouter|create a free account/i;
const CONTEXT_STRINGS = /context[_ ]length|maximum context|prompt is too long|input is too long|request too large|too many (?:input )?tokens|exceeds the (?:model's )?(?:context|token) limit/i;
const MODEL_ACCESS = /(?:does not have|don't have|no) access to (?:the )?model|model .{0,60}(?:not available|is not supported) (?:for|to) (?:your|this) (?:account|plan|key)|not allowed to use (?:the )?model/i;
const DAILY = /per[- ]?day|daily/i;
const MODEL_SCOPED = /per[- ]?model|PerModel|for model|model[- ]specific|this model'?s? (?:quota|limit)/i;
const ACCOUNT_SCOPED = /free-models-per-day|account|organi[sz]ation|billing|credit|api key|project/i;

/** Milliseconds until the next midnight in a time zone (one hour off across a DST change). */
function nextMidnightIn(timeZone: string, now: number): number {
  const f = new Intl.DateTimeFormat("en-US", { timeZone, hourCycle: "h23", hour: "numeric", minute: "numeric", second: "numeric" }).formatToParts(new Date(now));
  const part = (t: string) => Number(f.find((p) => p.type === t)?.value ?? 0);
  const sinceMidnight = ((part("hour") * 60 + part("minute")) * 60 + part("second")) * 1000;
  return now - sinceMidnight + 24 * 60 * 60_000;
}

/**
 * When a per-day allowance resets, for providers whose reset is documented, as an assumption
 * (`basis: "assumed"`) unless a header gave the real time:
 * Google's free tier resets at midnight Pacific; OpenRouter's free-model cap at midnight UTC.
 * Anything else: an hour from now, so it is looked at again soon rather than being hidden all day.
 */
function assumedDailyReset(providerId: string | undefined, now: number): number {
  const id = (providerId ?? "").toLowerCase();
  if (id === "gemini" || id === "google") return nextMidnightIn("America/Los_Angeles", now);
  if (id === "openrouter" || id === "") return nextMidnightIn("UTC", now);
  return now + 60 * 60_000;
}

const MAX_WAIT_MS = 7 * 24 * 60 * 60_000;
const clampUntil = (until: number, now: number): number => Math.min(now + MAX_WAIT_MS, Math.max(now + 1_000, until));

/** The provider's own time, if it gave one: an absolute reset, else a Retry-After. */
function givenWait(error: ErrorFacts, now: number): number | null {
  if (error.resetAt !== undefined && error.resetAt > now) return clampUntil(error.resetAt, now);
  if (error.retryAfterMs !== undefined && error.retryAfterMs > 0) return clampUntil(now + error.retryAfterMs, now);
  return null;
}

/**
 * Classifies a provider error. `detail` must be the provider's or agent's ERROR (an error body,
 * stderr, a structured error field), never its answer. Null: not an availability problem.
 * `providerId` only picks a documented default reset time when the provider gave none.
 */
export function classifyUnavailable(error: ErrorFacts, now = Date.now(), providerId?: string): Unavailable | null {
  const status = error.status;
  const kind = error.kind ?? "";
  const text = (error.detail ?? "").slice(0, 2000);
  const reason = text.replace(/\s+/g, " ").trim().slice(0, 160) || kind || (status !== undefined ? "HTTP " + status : "unknown");
  const given = givenWait(error, now);
  const scopeOf = (): "model" | "account" | "unknown" => (MODEL_SCOPED.test(text) ? "model" : ACCOUNT_SCOPED.test(text) ? "account" : "unknown");

  if (status === 403 && MODEL_ACCESS.test(text)) return { state: "CAPABILITY_MISMATCH", until: now + 6 * 60 * 60_000, reason, scope: "model", basis: "assumed" };
  if (kind === "auth" || status === 401 || status === 403 || AUTH_STRINGS.test(text)) return { state: "AUTH", until: now + 30 * 60_000, reason, scope: "account", basis: "assumed" };
  // A daily or monthly allowance comes first: OpenRouter words its daily cap "Rate limit exceeded:
  // free-models-per-day" with a 429, and its text also says "Add 10 credits".
  const daily = DAILY.test(text) || QUOTA_STRINGS.test(text);
  if (daily && QUOTA_STRINGS.test(text)) {
    const until = given ?? (DAILY.test(text) ? assumedDailyReset(providerId, now) : now + 60 * 60_000);
    return { state: "QUOTA_EXHAUSTED", until, reason, scope: scopeOf(), basis: given !== null ? "provider" : "assumed" };
  }
  if (status === 402 || BILLING_STRINGS.test(text)) {
    return { state: "BILLING_REQUIRED", until: given ?? now + 6 * 60 * 60_000, reason, scope: "account", basis: given !== null ? "provider" : "assumed" };
  }
  if (kind === "payment_required") {
    return { state: "QUOTA_EXHAUSTED", until: given ?? now + 60 * 60_000, reason, scope: scopeOf(), basis: given !== null ? "provider" : "assumed" };
  }
  if (kind === "rate_limit" || status === 429 || RATE_STRINGS.test(text)) {
    return { state: "RATE_LIMITED", until: given ?? now + 60_000, reason, scope: "unknown", basis: given !== null ? "provider" : "assumed" };
  }
  // The request is too big for this model: the model itself is fine and is not rested.
  if (kind === "context_overflow" || CONTEXT_STRINGS.test(text)) return { state: "CONTEXT_LIMIT", until: now, reason, scope: "model", basis: "provider" };
  if (kind === "overloaded" || kind === "network" || (status !== undefined && status >= 500) || status === 408 || BUSY_STRINGS.test(text)) {
    return { state: "BUSY", until: given ?? now + (kind === "network" ? 60_000 : 2 * 60_000), reason, scope: "unknown", basis: given !== null ? "provider" : "assumed" };
  }
  return null;
}

/** How each state reads in the app. */
export function describeUnavailable(who: string, u: Unavailable): string {
  const at = new Date(u.until).toLocaleTimeString();
  const assumed = u.basis === "assumed" ? " (assumed)" : "";
  switch (u.state) {
    case "QUOTA_EXHAUSTED":
      return who + ": allowance used up, resets " + new Date(u.until).toLocaleString() + assumed + " (" + u.reason + ")";
    case "BILLING_REQUIRED":
      return who + ": no credit on the account; add credit or raise its limit, checked again " + new Date(u.until).toLocaleString() + " (" + u.reason + ")";
    case "RATE_LIMITED":
      return who + ": per-minute limit, back at " + at + assumed + " (" + u.reason + ")";
    case "BUSY":
      return who + ": busy, trying again at " + at + " (" + u.reason + ")";
    case "AUTH":
      return who + ": account not signed in or refused; checked again at " + at;
    case "CAPABILITY_MISMATCH":
      return who + ": this account can't use this model (" + u.reason + ")";
    case "CONTEXT_LIMIT":
      return who + ": the request is too large for this model (" + u.reason + ")";
  }
}
