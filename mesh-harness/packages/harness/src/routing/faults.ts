/**
 * What kind of failure an error from a model is: out of credit or quota, rate limited, busy,
 * or unreachable. Anything else (a bad request, a bug) is not a fault of the model's
 * availability, and gets null.
 */
export type FaultKind = "credit" | "rate" | "demand" | "unreachable";

const CREDIT_OR_QUOTA = /quota|credit|insufficient|billing|payment|exhausted|per[- ]day|daily (?:limit|quota)|limit reached|out of tokens/i;
const RATE = /rate[ _-]?limit|too many requests|\b429\b|tokens per minute|TPM|RPM/i;
const DEMAND = /overloaded|high demand|capacity|temporarily unavailable|service unavailable|\b50[234]\b|timed? ?out|timeout|try again later/i;
const UNREACHABLE = /fetch failed|ECONNREFUSED|ECONNRESET|ENOTFOUND|EAI_AGAIN|socket hang up|network|connection (?:refused|reset|closed)|getaddrinfo/i;

export function classifyFault(error: { kind?: string; detail?: string } | string): FaultKind | null {
  const kind = typeof error === "string" ? "" : (error.kind ?? "");
  const text = typeof error === "string" ? error : (error.detail ?? "");
  if (kind === "payment_required" || CREDIT_OR_QUOTA.test(text)) return "credit";
  if (kind === "rate_limit" || RATE.test(text)) return "rate";
  if (kind === "overloaded" || DEMAND.test(text)) return "demand";
  if (kind === "network" || UNREACHABLE.test(text)) return "unreachable";
  return null;
}
