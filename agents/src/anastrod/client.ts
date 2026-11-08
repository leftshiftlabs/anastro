// Generated-type client for anastrod's cluster API; machine tools call through this (§14.9).
import createClient, { type Client } from "openapi-fetch";
import type { paths } from "./cluster";
import type { MachinePaths } from "./machines";

export type Cluster = Client<paths & MachinePaths>;

/**
 * A client that calls as `thread`, with the token `token()` returns. A 401 asks
 * for a fresh token once and retries (a takeover revokes the old one, §18.6).
 */
export function anastrod(options: {
  baseUrl: string;
  token?: (fresh: boolean) => Promise<string>;
  fetch?: typeof fetch;
}): Cluster {
  const base = options.fetch ?? globalThis.fetch;
  const authed = async (input: string | URL | Request, init?: RequestInit) => {
    const request = new Request(input as Request, init);
    // A bash call is quiet until its command ends, which may be long after Bun's 5-minute idle timeout.
    const idle = { timeout: false } as RequestInit;
    if (options.token === undefined) return base(request as never, idle);
    const attempt = async (fresh: boolean) => {
      const r = request.clone();
      r.headers.set("authorization", `Bearer ${await options.token!(fresh)}`);
      return base(r as never, idle);
    };
    const res = await attempt(false);
    return res.status === 401 ? attempt(true) : res;
  };
  return createClient<paths & MachinePaths>({ baseUrl: options.baseUrl, fetch: authed as unknown as typeof fetch });
}
