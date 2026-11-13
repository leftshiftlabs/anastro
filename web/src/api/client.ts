import createClient from "openapi-fetch";
import { sensitiveStateLease, sensitiveStateLeaseIsCurrent } from "../lib/account-generation";
import type { paths } from "./cluster";

// Same-origin with apid (§15.1), signed in by its session cookie; in dev, Vite proxies to it.
export const api = createClient<paths>({
  baseUrl: window.location.origin,
  fetch: (req) => globalThis.fetch(req),
});

/** An RFC 9457 problem from apid, or a failure to reach it. */
export class ApiError extends Error {
  constructor(
    message: string,
    readonly status: number,
    readonly type?: string,
  ) {
    super(message);
  }
}

/** The problem type of a sensitive action that wants a fresh passkey or OIDC sign-in (§18.2). */
export const STEP_UP_REQUIRED = "urn:anastro:problem:step-up-required";

export const isStepUp = (e: unknown) => e instanceof ApiError && e.type === STEP_UP_REQUIRED;

/** A response from work that began before logout or an account change. */
export class AccountChangedError extends Error {
  constructor() {
    super("account changed while the request was in flight");
    this.name = "AccountChangedError";
  }
}

type Result<T> = { data?: T; error?: unknown; response: Response };

/** The data of a call, or an `ApiError` with the problem's detail. */
export async function call<T>(promise: Promise<Result<T>>): Promise<T> {
  const lease = sensitiveStateLease();
  const { data, error, response } = await promise;
  if (!sensitiveStateLeaseIsCurrent(lease)) throw new AccountChangedError();
  if (response.ok) return data as T;
  const problem = (error ?? {}) as { type?: string; title?: string; detail?: string };
  throw new ApiError(
    problem.detail ?? problem.title ?? response.statusText ?? "request failed",
    response.status,
    problem.type,
  );
}

export function errorMessage(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}
