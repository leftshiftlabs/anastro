import createClient from "openapi-fetch";
import {
  invalidateSensitiveAccount,
  sensitiveAccountBinding,
  sensitiveStateLease,
  sensitiveStateLeaseIsCurrent,
} from "../lib/account-generation";
import type { paths } from "./cluster";

// Same-origin with apid (§15.1), signed in by its session cookie; in dev, Vite proxies to it.
export const api = createClient<paths>({
  baseUrl: window.location.origin,
  fetch: (req) => {
    const binding = sensitiveAccountBinding();
    if (!binding) return globalThis.fetch(req);
    const headers = new Headers(req.headers);
    headers.set("x-anastro-account-binding", binding);
    return globalThis.fetch(new Request(req, { headers }));
  },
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
export const ACCOUNT_CHANGED = "urn:anastro:problem:account-changed";

export const isStepUp = (e: unknown) => e instanceof ApiError && e.type === STEP_UP_REQUIRED;

/** A response from work that began before logout or an account change. */
export class AccountChangedError extends Error {
  constructor() {
    super("account changed while the request was in flight");
    this.name = "AccountChangedError";
  }
}

type Result<T> = { data?: T; error?: unknown; response: Response };

type SensitiveStateOutcome<T> = { value: T; error?: never } | { value?: never; error: unknown };

/** Reject work whose authenticated account changed after it began. */
export function assertSensitiveStateLease(lease: number) {
  if (!sensitiveStateLeaseIsCurrent(lease)) throw new AccountChangedError();
}

/**
 * A value or error that can only be consumed while its original account is
 * still active. JavaScript runs `commit` synchronously, so invalidation cannot
 * interleave between its lease check and the callback's state change.
 */
export interface SensitiveStateResult<T> {
  commit<R>(commit: (value: T) => R): R;
}

class GuardedSensitiveStateResult<T> implements SensitiveStateResult<T> {
  constructor(
    private readonly lease: number,
    private readonly outcome: SensitiveStateOutcome<T>,
  ) {}

  commit<R>(commit: (value: T) => R): R {
    assertSensitiveStateLease(this.lease);
    if ("error" in this.outcome) throw this.outcome.error;
    return commit(this.outcome.value);
  }
}

async function guardedSensitiveStateResult<T>(lease: number, work: () => Promise<T>): Promise<SensitiveStateResult<T>> {
  try {
    const value = await work();
    assertSensitiveStateLease(lease);
    return new GuardedSensitiveStateResult(lease, { value });
  } catch (error) {
    try {
      assertSensitiveStateLease(lease);
    } catch (accountChanged) {
      return new GuardedSensitiveStateResult(lease, { error: accountChanged });
    }
    return new GuardedSensitiveStateResult(lease, { error });
  }
}

/** Start and await non-API work, guarding its factory, value, and rejection. */
export function waitWithSensitiveStateLease<T>(lease: number, work: () => Promise<T>): Promise<SensitiveStateResult<T>> {
  return guardedSensitiveStateResult(lease, () => {
    assertSensitiveStateLease(lease);
    return work();
  });
}

function resultValue<T>({ data, error, response }: Result<T>): T {
  if (response.ok) return data as T;
  const problem = (error ?? {}) as { type?: string; title?: string; detail?: string };
  if (problem.type === ACCOUNT_CHANGED) {
    invalidateSensitiveAccount();
    throw new AccountChangedError();
  }
  throw new ApiError(
    problem.detail ?? problem.title ?? response.statusText ?? "request failed",
    response.status,
    problem.type,
  );
}

async function result<T>(promise: Promise<Result<T>>, lease: number): Promise<T> {
  try {
    const value = resultValue(await promise);
    assertSensitiveStateLease(lease);
    return value;
  } catch (error) {
    assertSensitiveStateLease(lease);
    throw error;
  }
}

/** The data of a call, or an `ApiError` with the problem's detail. */
export function call<T>(promise: Promise<Result<T>>): Promise<T> {
  return result(promise, sensitiveStateLease());
}

/**
 * Make an API call as part of work bound to an earlier account generation.
 * The callback keeps a stale request from reaching the server at all.
 */
export function callWithSensitiveStateLease<T>(
  lease: number,
  request: () => Promise<Result<T>>,
): Promise<SensitiveStateResult<T>> {
  return guardedSensitiveStateResult(lease, async () => {
    assertSensitiveStateLease(lease);
    return resultValue(await request());
  });
}

/** Capture every exit from a sensitive multi-step workflow in the same lease. */
export function runWithSensitiveStateLease<T>(lease: number, work: () => Promise<T>): Promise<SensitiveStateResult<T>> {
  return guardedSensitiveStateResult(lease, () => {
    assertSensitiveStateLease(lease);
    return work();
  });
}

export function errorMessage(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}
