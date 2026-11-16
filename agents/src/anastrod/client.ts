// Generated-type client for anastrod's cluster API; machine tools call through this (§14.9).
import createClient, { type Client } from "openapi-fetch";
import { Agent } from "undici";
import type { paths } from "./cluster";

export type Cluster = Client<paths>;

// A bash call is quiet until its command ends, which may be long after fetch's 5-minute timeouts.
// undici 7: the major whose dispatchers Node 24's fetch (the image's) takes.
const patient = new Agent({ headersTimeout: 0, bodyTimeout: 0 });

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
    // A Request's signal follows the one it was made with only weakly: once a
    // copy between them is collected, an abort stops there and a bash call
    // runs on. So copies carry none, and fetch gets the caller's own.
    const signal = init?.signal ?? (input instanceof SignalRequest ? input.caller : undefined);
    const request = new Request(input as Request, { ...init, signal: null });
    const idle = { dispatcher: patient, signal } as RequestInit;
    if (options.token === undefined) return base(request as never, idle);
    const attempt = async (fresh: boolean) => {
      const r = request.clone();
      r.headers.set("authorization", `Bearer ${await options.token!(fresh)}`);
      return base(r as never, idle);
    };
    const res = await attempt(false);
    return res.status === 401 ? attempt(true) : res;
  };
  return createClient<paths>({ baseUrl: options.baseUrl, fetch: authed as unknown as typeof fetch, Request: SignalRequest });
}

/** openapi-fetch's request, keeping the caller's signal for `authed`. */
class SignalRequest extends Request {
  readonly caller: AbortSignal | undefined;
  constructor(input: string | URL | Request, init?: RequestInit) {
    super(input, { ...init, signal: null });
    this.caller = init?.signal ?? undefined;
  }
}
