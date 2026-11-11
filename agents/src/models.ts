// Model calls go through apid's inference gateway (§17.3) with the thread's
// token (§17.4): one pi-ai provider per thread, so each thread's requests carry
// its own token and the gateway attributes them to it.
import { openAICompletionsApi } from "@earendil-works/pi-ai/api/openai-completions.lazy";
import type { Model } from "@earendil-works/pi-ai";
import { createProvider, type Provider } from "@earendil-works/pi-ai/models";

export type TokenSource = (thread: string) => Promise<string>;

export const providerId = (thread: string) => `anastro-${thread}`;

/**
 * The gateway's OpenAI Chat Completions endpoint (`POST {gateway}/chat/completions`), which it translates for
 * whichever account serves the model. `models`: the thread's, and while it switches, the one it had.
 */
export function gatewayProvider(options: {
  thread: string;
  gateway: string;
  models: readonly string[];
  token: TokenSource;
  /** The thread's effort: Pi's level goes to the gateway as it is, which puts it the way the model takes it. */
  effort?: string;
  /** The model's, when apid knows it. */
  contextWindow?: number;
}): Provider {
  const id = providerId(options.thread);
  const models = options.models.map((m): Model<"openai-completions"> => ({
    id: m,
    name: m,
    api: "openai-completions",
    provider: id,
    baseUrl: options.gateway,
    input: ["text", "image"],
    reasoning: true,
    // Every level reaches the gateway; `off` only when asked for, so a thread that never chose one sends none.
    thinkingLevelMap: { xhigh: "xhigh", max: "max", ...(options.effort === "off" ? { off: "none" } : {}) },
    cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
    contextWindow: options.contextWindow ?? 200_000,
    maxTokens: 32_000,
  }));
  return createProvider<"openai-completions">({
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
    api: openAICompletionsApi(),
  }) as Provider;
}
