// Inference accounts as the UI shows them (§17.1–§17.2).
import type { AccountStatus, InferenceAccount, ResetOutcome, UsageEntry } from "@/api/types";

export type AccountKind = "codex-oauth" | "openai-api-key" | "anthropic-api-key" | "claude-code" | "antigravity";

export const kinds: { kind: AccountKind; name: string; description: string }[] = [
  {
    kind: "codex-oauth",
    name: "ChatGPT (Codex)",
    description: "Sign in with a ChatGPT plan, the way the Codex CLI does: a link and a one-time code.",
  },
  {
    kind: "claude-code",
    name: "Claude Code subscription",
    description: "Use your Claude Pro or Max plan through Claude Code: sign in with Claude, or paste a token from claude setup-token.",
  },
  {
    kind: "antigravity",
    name: "Antigravity",
    description: "Use a Google account's Antigravity plan through Antigravity's own agent: sign in with Google, then paste back a code.",
  },
  {
    kind: "openai-api-key",
    name: "OpenAI API key",
    description: "An OpenAI key, or one for another OpenAI-compatible API at its base URL.",
  },
  {
    kind: "anthropic-api-key",
    name: "Anthropic API key",
    description: "An Anthropic key for Claude models, or one for an Anthropic-compatible API.",
  },
];

export const kindName = (kind: string) => kinds.find((k) => k.kind === kind)?.name ?? kind;

export const status: Record<AccountStatus, { label: string; tone: "success" | "warning" | "error" | "secondary" }> = {
  active: { label: "Active", tone: "success" },
  needs_reauth: { label: "Needs re-authentication", tone: "warning" },
  limited: { label: "Limited", tone: "warning" },
  not_eligible: { label: "Not eligible", tone: "error" },
  revoked: { label: "Removed", tone: "secondary" },
};

/** A usage window a provider reported: how much of it is used, and when it resets. */
export type Window = { name: string; used: number; resets?: Date; detail?: string };

/** The account's windows: what the control plane merged, or else the headers its responses last reported. */
export function accountWindows(a: InferenceAccount): Window[] {
  if (!a.usage) return windows(a.limits);
  return a.usage.windows.map((w) => ({ name: w.label, used: w.used_percent / 100, resets: w.resets_at ? new Date(w.resets_at) : undefined }));
}

/** Whether the provider's usage endpoint can be read for this kind of account. */
export const probes = (a: InferenceAccount) => (a.kind === "codex-oauth" || a.kind === "claude-code") && a.usage?.probe !== "unsupported";

/** What redeeming a reset did. */
export const resetOutcome: Record<ResetOutcome, string> = {
  reset: "Limits refilled. Threads it paused resume.",
  nothing_to_reset: "Nothing was used up, so the credit was kept.",
  already_redeemed: "That reset had already gone through.",
  no_credit: "No reset is available.",
};

const minutesName = (m: number) =>
  m >= 10_080 && m % 10_080 === 0
    ? m === 10_080
      ? "Weekly"
      : `${m / 10_080}-week`
    : m >= 1_440 && m % 1_440 === 0
      ? `${m / 1_440}-day`
      : m >= 60 && m % 60 === 0
        ? `${m / 60}-hour`
        : `${m}-minute`;

/**
 * The windows in an account's `limits`: the response headers last seen
 * (`x-codex-*`, `x-ratelimit-*`, `anthropic-ratelimit-*`) and `observed_at`.
 */
export function windows(limits: unknown): Window[] {
  if (!limits || typeof limits !== "object") return [];
  const h = limits as Record<string, unknown>;
  const str = (k: string) => (typeof h[k] === "string" ? (h[k] as string) : undefined);
  const num = (k: string) => {
    const v = str(k);
    const n = v === undefined ? NaN : Number.parseFloat(v);
    return Number.isFinite(n) ? n : undefined;
  };
  const seen = str("observed_at") ? new Date(str("observed_at")!) : undefined;
  const after = (secs?: number) =>
    secs !== undefined && seen && !Number.isNaN(seen.getTime()) ? new Date(seen.getTime() + secs * 1000) : undefined;
  const out: Window[] = [];

  for (const [w, fallback] of [
    ["primary", "Short window"],
    ["secondary", "Long window"],
  ] as const) {
    const pct = num(`x-codex-${w}-used-percent`);
    if (pct === undefined) continue;
    const mins = num(`x-codex-${w}-window-minutes`);
    out.push({
      name: mins ? minutesName(mins) : fallback,
      used: pct / 100,
      resets: after(num(`x-codex-${w}-reset-after-seconds`)),
    });
  }

  // OpenAI: x-ratelimit-{limit,remaining}-{requests,tokens}; Anthropic: anthropic-ratelimit-{what}-{limit,remaining,reset}.
  for (const what of ["requests", "tokens"]) {
    const limit = num(`x-ratelimit-limit-${what}`);
    const left = num(`x-ratelimit-remaining-${what}`);
    if (limit && left !== undefined)
      out.push({ name: `${capital(what)} per minute`, used: (limit - left) / limit, detail: `${fmt(left)} of ${fmt(limit)} left` });
  }
  for (const what of ["requests", "tokens", "input-tokens", "output-tokens"]) {
    const limit = num(`anthropic-ratelimit-${what}-limit`);
    const left = num(`anthropic-ratelimit-${what}-remaining`);
    if (!limit || left === undefined) continue;
    const reset = str(`anthropic-ratelimit-${what}-reset`);
    out.push({
      name: `${capital(what.replace("-", " "))} per minute`,
      used: (limit - left) / limit,
      resets: reset ? new Date(reset) : undefined,
      detail: `${fmt(left)} of ${fmt(limit)} left`,
    });
  }
  return out;
}

const capital = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);

/** `1.2M`, `34k`, `512`. */
export function fmt(n: number): string {
  if (n >= 1e9) return `${+(n / 1e9).toFixed(1)}B`;
  if (n >= 1e6) return `${+(n / 1e6).toFixed(1)}M`;
  if (n >= 1e3) return `${+(n / 1e3).toFixed(1)}k`;
  return String(Math.round(n));
}

export type Totals = { requests: number; input: number; output: number; cached: number };

const zero = (): Totals => ({ requests: 0, input: 0, output: 0, cached: 0 });

function add(t: Totals, e: UsageEntry) {
  t.requests += e.requests;
  t.input += e.input_tokens;
  t.output += e.output_tokens;
  t.cached += e.cached_tokens;
}

/** Usage summed per key, largest first. */
export function totalsBy(entries: UsageEntry[], key: (e: UsageEntry) => string): [string, Totals][] {
  const m = new Map<string, Totals>();
  for (const e of entries) {
    const k = key(e);
    if (!m.has(k)) m.set(k, zero());
    add(m.get(k)!, e);
  }
  return [...m].sort((a, b) => b[1].input + b[1].output - (a[1].input + a[1].output));
}

/** An account's tokens today (UTC), against its daily budget. */
export function today(entries: UsageEntry[], account: InferenceAccount, now = new Date()): number {
  const day = now.toISOString().slice(0, 10);
  return entries
    .filter((e) => e.account === account.id && e.day === day)
    .reduce((n, e) => n + e.input_tokens + e.output_tokens, 0);
}

/** Linked accounts first by default, then by label; removed ones aren't shown. */
export function shown(accounts: InferenceAccount[]): InferenceAccount[] {
  return accounts
    .filter((a) => a.status !== "revoked")
    .sort((a, b) => Number(b.default) - Number(a.default) || a.label.localeCompare(b.label));
}
