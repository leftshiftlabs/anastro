// Model calls go through apid's inference gateway (§17.3) with the thread's
// token (§17.4): one pi-ai provider per thread, so each thread's requests carry
// its own token and the gateway attributes them to it.
import { anthropicMessagesApi } from "@earendil-works/pi-ai/api/anthropic-messages.lazy";
import { openAICompletionsApi } from "@earendil-works/pi-ai/api/openai-completions.lazy";
import { openAIResponsesApi } from "@earendil-works/pi-ai/api/openai-responses.lazy";
import type { Api, Model } from "@earendil-works/pi-ai";
import { createProvider, type Provider } from "@earendil-works/pi-ai/models";

export type TokenSource = (thread: string) => Promise<string>;

/** The gateway endpoint a model's account takes as it is (§17.3). */
export type Dialect = "responses" | "chat_completions" | "messages";

export const providerId = (thread: string) => `anastro-${thread}`;

/** A model the thread calls: what apid knows of its account, if anything. */
export type GatewayModel = {
  id: string;
  /** Chat Completions when apid didn't say. */
  dialect?: Dialect;
  /** The org account that serves it, sent as `anastro-account`. */
  account?: string;
  contextWindow?: number;
};

const API: Record<Dialect, Api> = {
  responses: "openai-responses",
  chat_completions: "openai-completions",
  messages: "anthropic-messages",
};

/**
 * The gateway's endpoint for each model's dialect: `{gateway}/responses`, `{gateway}/chat/completions`, or
 * `{gateway}/anthropic/v1/messages`. `models`: the thread's, and while it switches, the one it had.
 */
export function gatewayProvider(options: {
  thread: string;
  gateway: string;
  models: readonly GatewayModel[];
  token: TokenSource;
  /** The thread's effort: Pi's level goes to the gateway as it is, which puts it the way the model takes it. */
  effort?: string;
}): Provider {
  const id = providerId(options.thread);
  const models = options.models.map((m): Model<Api> => {
    const api = API[m.dialect ?? "chat_completions"];
    return {
      id: m.id,
      name: m.id,
      api,
      provider: id,
      baseUrl: api === "anthropic-messages" ? `${options.gateway}/anthropic` : options.gateway,
      ...(m.account ? { headers: { "anastro-account": m.account } } : {}),
      input: ["text", "image"],
      reasoning: true,
      // Every level reaches the gateway; `off` only when asked for, so a thread that never chose one sends none
      // and the model thinks as it does by default.
      thinkingLevelMap: {
        xhigh: "xhigh",
        max: "max",
        ...(options.effort === "off" ? { off: "none" } : api === "openai-completions" ? {} : { off: null }),
      },
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
      contextWindow: m.contextWindow ?? 200_000,
      maxTokens: 32_000,
    };
  });
  return createProvider({
    id,
    name: "Anastro inference gateway",
    baseUrl: options.gateway,
    auth: {
      apiKey: {
        name: "Anastro thread token",
        resolve: async () => ({ auth: { apiKey: await options.token(options.thread) }, source: "thread token" }),
      },
    },
    models,
    api: {
      "openai-completions": openAICompletionsApi(),
      "openai-responses": longCache(openAIResponsesApi()),
      "anthropic-messages": longCache(anthropicMessagesApi()),
    },
  }) as Provider;
}

/**
 * The longest prompt cache each API offers: OpenAI's 24 hours (no dearer than its short one) and Anthropic's hour
 * (writes cost 2x input rather than 1.25x, but a thread idle past five minutes would otherwise write its whole
 * context again). Chat Completions keeps the default: it reaches OpenAI-compatible servers that may refuse the field.
 */
export function longCache<T extends { stream: (...a: any[]) => any; streamSimple: (...a: any[]) => any }>(api: T): T {
  const withLong = (o: { cacheRetention?: string } | undefined) => ({ ...o, cacheRetention: o?.cacheRetention ?? "long" });
  return {
    ...api,
    stream: (model: unknown, context: unknown, options?: { cacheRetention?: string }) => api.stream(model, context, withLong(options)),
    streamSimple: (model: unknown, context: unknown, options?: { cacheRetention?: string }) => api.streamSimple(model, context, withLong(options)),
  };
}

/**
 * A thread's request as the gateway reads it in every dialect (§17.3): fast mode as the dialect names it, and for
 * Messages the thread's effort as `reasoning_effort`, which the gateway turns into the thinking the model takes.
 * OpenAI dialects carry the effort natively.
 */
export function threadPayload(api: string, payload: unknown, thread: { effort: string | null; fast: boolean }): unknown {
  const extra: Record<string, unknown> = {};
  if (api === "anthropic-messages") {
    if (thread.effort) extra.reasoning_effort = thread.effort;
    if (thread.fast) extra.speed = "fast";
  } else if (thread.fast) {
    extra.service_tier = "priority";
  }
  return Object.keys(extra).length === 0 ? undefined : { ...(payload as object), ...extra };
}
