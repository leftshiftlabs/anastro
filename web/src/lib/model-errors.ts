// What a failed model call says, for people: Pi records the gateway's answer
// as `<status> <problem JSON>` (§17.3), or a provider's error the gateway passed
// on, behind its own `<provider> API error (<status>): `; a run's failure is a
// reason code.
import { upcoming } from "./format";

/** Reason phrases for the statuses a model call gets back. */
const REASONS: Record<number, string> = {
  400: "Bad Request",
  401: "Unauthorized",
  403: "Forbidden",
  404: "Not Found",
  408: "Request Timeout",
  413: "Content Too Large",
  429: "Too Many Requests",
  500: "Internal Server Error",
  502: "Bad Gateway",
  503: "Service Unavailable",
  504: "Gateway Timeout",
  529: "Overloaded",
};

/** `503 Service Unavailable`, or `503` for a status without a phrase here. */
const statusLabel = (status: number) => (REASONS[status] ? `${status} ${REASONS[status]}` : String(status));

/**
 * A model call's status and what came with it. Pi writes `<provider> API error (<status>): <message>`, and the
 * SDK's message often repeats the status (`503 upstream connect error…`, `503: …`): both come off.
 */
function parts(message: string): { status?: number; body: string } {
  let body = message.trim();
  let status: number | undefined;
  const pi = /^\S+ API error \((\d{3})\):\s*/.exec(body);
  if (pi) {
    status = Number(pi[1]);
    body = body.slice(pi[0].length);
  }
  const lead = /^([45]\d\d)(?::\s*|\s+|$)/.exec(body);
  if (lead && (status === undefined || Number(lead[1]) === status)) {
    status = Number(lead[1]);
    body = body.slice(lead[0].length);
  }
  body = providerMessage(body.trim());
  // A message that only names the status again (`Overloaded`, `Service Unavailable: …`).
  const phrase = status === undefined ? undefined : REASONS[status];
  if (phrase && body.startsWith(phrase)) body = body.slice(phrase.length).replace(/^:\s*/, "");
  return { status, body: body.trim() };
}

/** A provider's JSON error (`{"error":{"message":…}}`, OpenAI's and Anthropic's shape) as its message. */
function providerMessage(body: string): string {
  if (!body.startsWith("{")) return body;
  try {
    const e = (JSON.parse(body) as { error?: { message?: unknown } }).error;
    return typeof e?.message === "string" && e.message ? e.message : body;
  } catch {
    return body;
  }
}

/** The gateway's own refusals are problem documents (§17.3): the problem, when `body` is one. */
function problem(body: string): { detail?: unknown; title?: unknown } | null {
  const json = body.indexOf("{");
  if (json < 0) return null;
  try {
    const p = JSON.parse(body.slice(json)) as unknown;
    return p && typeof p === "object" && ("detail" in p || "title" in p) ? (p as { detail?: unknown; title?: unknown }) : null;
  } catch {
    return null;
  }
}

/**
 * The readable part of a model call's error: the gateway problem's `detail`, else its title; otherwise the status
 * and what the provider said (`503 Service Unavailable: upstream connect error…`), else the text.
 */
export function modelErrorText(message: string): string {
  const { status, body } = parts(message);
  const p = problem(body);
  if (p) {
    if (typeof p.detail === "string" && p.detail) return p.detail;
    if (typeof p.title === "string" && p.title) return p.title;
  }
  if (status === undefined) return body;
  return body ? `${statusLabel(status)}: ${body}` : statusLabel(status);
}

/**
 * A model call the provider itself failed: a 5xx the gateway passed on as the provider sent it (§17.3). Anything
 * the gateway or apid refuses on its own is a problem document, so this is the provider's trouble, not the
 * cluster's. Takes a raw error or its [`modelErrorText`].
 */
export function providerFailure(message: string): { label: string; detail: string } | null {
  const { status, body } = parts(message);
  if (status === undefined || status < 500 || problem(body)) return null;
  return { label: statusLabel(status), detail: body };
}

/**
 * A model call refused for a usage limit (§17.3): the gateway's 429, whose
 * problem says when the limit resets (`resets at <RFC 3339>`), or a
 * provider's limit reported mid-stream. When it resets, epoch ms, if it says.
 */
export function usageLimit(message: string): { resetAt?: number } | null {
  const detail = modelErrorText(message);
  if (parts(message).status !== 429 && !/\b(?:usage|rate) limit|limit reached|usage_limit/i.test(detail)) return null;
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

/**
 * A run failure's reason code, for the banner over the chat. The model's raw
 * error is left to the conversation's error row and the banner's tooltip,
 * except where it says what to do (no account, a limit, the provider).
 */
export function runFailureText(reason: string, error?: string): string {
  if (error && isNoAccount(error)) return "No model provider is linked to this org, so the agent can't answer.";
  if (error && isNoServingAccount(error)) return `None of this org's model accounts can serve this request (${error}).`;
  const limit = error ? usageLimit(error) : null;
  if (limit) return usageLimitText(limit, upcoming);
  const provider = error ? providerFailure(error) : null;
  if (provider) return `${providerFailureText(provider)}${provider.detail ? ` ${provider.detail}` : ""}`;
  return reasons[reason] ?? `The last run ended without an answer: ${reason}`;
}

/** "The model provider answered 503 Service Unavailable. That's trouble on the provider's side, not in Anastro." */
export function providerFailureText(f: { label: string }): string {
  return `The model provider answered ${f.label}. That's trouble on the provider's side, not in Anastro.`;
}
