// What a failed model call says, for people: Pi records the gateway's answer
// as `<status> <problem JSON>` (§17.3), and a run's failure as a reason code.
import { upcoming } from "./format";

/** The readable part of a model call's error: the problem's `detail`, else its title, else the text. */
export function modelErrorText(message: string): string {
  const json = message.indexOf("{");
  if (json >= 0) {
    try {
      const p = JSON.parse(message.slice(json)) as { detail?: unknown; title?: unknown };
      if (typeof p.detail === "string" && p.detail) return p.detail;
      if (typeof p.title === "string" && p.title) return p.title;
    } catch {
      // Not a problem document: the text as it is.
    }
  }
  return message.trim();
}

/**
 * A model call refused for a usage limit (§17.3): the gateway's 429, whose
 * problem says when the limit resets (`resets at <RFC 3339>`), or a
 * provider's limit reported mid-stream. When it resets, epoch ms, if it says.
 */
export function usageLimit(message: string): { resetAt?: number } | null {
  const detail = modelErrorText(message);
  if (!/^429\b/.test(message.trim()) && !/\b(?:usage|rate) limit|limit reached|usage_limit/i.test(detail)) return null;
  const at = /resets at (\S+)/i.exec(detail)?.[1];
  const resetAt = at ? Date.parse(at) : Number.NaN;
  return Number.isNaN(resetAt) ? {} : { resetAt };
}

/** "Usage limit reached. Retry after 3:00 PM (Europe/Berlin)." (T3 Code's usage limit row), in the zone you're in. */
export function usageLimitText(limit: { resetAt?: number }, upcoming: (t: number) => string): string {
  if (limit.resetAt === undefined) return "Usage limit reached.";
  const zone = new Intl.DateTimeFormat().resolvedOptions().timeZone;
  return `Usage limit reached. Retry after ${upcoming(limit.resetAt)} (${zone}).`;
}

/** The org has no linked account at all (§17.1). */
export function isNoAccount(text: string): boolean {
  return /no inference accounts? (is |are )?linked|no model accounts? (is|are) linked/i.test(text);
}

/** The org has accounts, but none takes the request (§17.3). */
export function isNoServingAccount(text: string): boolean {
  return /none of the org's inference accounts|no inference account that takes/i.test(text);
}

const reasons: Record<string, string> = {
  model_error: "The model call failed.",
  no_model: "No model is set for this thread.",
  interrupted: "The run was interrupted.",
  restart_limit: "The run kept being cut off and was given up.",
  nothing_to_answer: "There was nothing to answer.",
  turn_limit: "The run reached its turn limit.",
};

/** A run failure's reason code, with the model's own error when there is one. */
export function runFailureText(reason: string, error?: string): string {
  if (error && isNoAccount(error)) return "No model provider is linked to this org, so the agent can't answer.";
  if (error && isNoServingAccount(error)) return `None of this org's model accounts can serve this request (${error}).`;
  const limit = error ? usageLimit(error) : null;
  if (limit) return usageLimitText(limit, upcoming);
  const why = reasons[reason] ?? `The last run ended without an answer: ${reason}`;
  return error ? `${why} ${error}` : why;
}
