import { expect, test, vi } from "vitest";
import { invalidateSensitiveStateLeases, sensitiveStateLease } from "@/lib/account-generation";
import { AccountChangedError, callWithSensitiveStateLease, runWithSensitiveStateLease, waitWithSensitiveStateLease } from "./client";

const ok = <T>(data: T) => Promise.resolve({ data, response: new Response(null, { status: 200 }) });

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((done, fail) => {
    resolve = done;
    reject = fail;
  });
  return { promise, reject, resolve };
}

test("a stale lease blocks the request factory", async () => {
  const lease = sensitiveStateLease();
  const request = vi.fn(() => ok("alice-response"));
  invalidateSensitiveStateLeases();

  const result = await callWithSensitiveStateLease(lease, request);

  expect(() => result.commit((value) => value)).toThrow(AccountChangedError);
  expect(request).not.toHaveBeenCalled();
});

test("a stale lease blocks a sensitive workflow factory", async () => {
  const lease = sensitiveStateLease();
  const work = vi.fn(() => Promise.resolve("alice-response"));
  invalidateSensitiveStateLeases();

  const result = await runWithSensitiveStateLease(lease, work);

  expect(() => result.commit((value) => value)).toThrow(AccountChangedError);
  expect(work).not.toHaveBeenCalled();
});

test("invalidation inside the request factory blocks its response", async () => {
  const lease = sensitiveStateLease();
  const result = await callWithSensitiveStateLease(lease, () => {
    invalidateSensitiveStateLeases();
    return ok("alice-response");
  });

  expect(() => result.commit((value) => value)).toThrow(AccountChangedError);
});

test("invalidation after request start blocks its response", async () => {
  const lease = sensitiveStateLease();
  const response = deferred<{ data: string; response: Response }>();
  const work = callWithSensitiveStateLease(lease, () => response.promise);
  invalidateSensitiveStateLeases();
  response.resolve({ data: "alice-response", response: new Response(null, { status: 200 }) });

  const result = await work;

  expect(() => result.commit((value) => value)).toThrow(AccountChangedError);
});

test("a microtask between response validation and caller continuation blocks commit", async () => {
  const lease = sensitiveStateLease();
  const work = callWithSensitiveStateLease(lease, () => ok("alice-response"));
  queueMicrotask(invalidateSensitiveStateLeases);

  const result = await work;

  expect(() => result.commit((value) => value)).toThrow(AccountChangedError);
});

test("task-queue invalidation immediately before commit blocks every side effect", async () => {
  const lease = sensitiveStateLease();
  const result = await callWithSensitiveStateLease(lease, () => ok("alice-response"));
  const writes: string[] = [];
  await new Promise<void>((resolve) =>
    setTimeout(() => {
      invalidateSensitiveStateLeases();
      resolve();
    }),
  );

  expect(() =>
    result.commit((value) => {
      writes.push(value);
    }),
  ).toThrow(AccountChangedError);
  expect(writes).toEqual([]);
});

test("a stale rejection becomes AccountChangedError at the error commit", async () => {
  const lease = sensitiveStateLease();
  const pending = deferred<never>();
  const resultPromise = waitWithSensitiveStateLease(lease, () => pending.promise);
  pending.reject(new Error("alice request failed"));
  queueMicrotask(invalidateSensitiveStateLeases);

  const result = await resultPromise;
  let cleanup = false;

  expect(() =>
    result.commit(() => {
      cleanup = true;
    }),
  ).toThrow(AccountChangedError);
  expect(cleanup).toBe(false);
});

test("a current lease preserves the original rejection", async () => {
  const lease = sensitiveStateLease();
  const failure = new Error("current request failed");
  const result = await waitWithSensitiveStateLease(lease, () => Promise.reject(failure));

  expect(() => result.commit(() => undefined)).toThrow(failure);
});

test("a current lease commits synchronously without an interleaving microtask", async () => {
  const lease = sensitiveStateLease();
  const result = await callWithSensitiveStateLease(lease, () => ok("current-response"));
  const writes: string[] = [];

  result.commit((value) => {
    queueMicrotask(invalidateSensitiveStateLeases);
    writes.push(value);
  });

  expect(writes).toEqual(["current-response"]);
  await Promise.resolve();
  expect(() => result.commit(() => undefined)).toThrow(AccountChangedError);
});
