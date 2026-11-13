import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";
import { ACCOUNT_CHANGE_SIGNAL_KEY, accountStorageKey, activateAccountStorage } from "@/lib/account-storage";
import { useUi } from "@/lib/store";
import { fakeApi } from "@/test/fake-api";
import { StepUpChoices } from "./step-up";

const CLUSTER = "c_01JSTEPUP";
const ALICE = "00000000-0000-4000-8000-000000000001";
const BOB = "00000000-0000-4000-8000-000000000002";
const methods = { passkeys: true, oidc: [{ name: "google" }] };
const requestOptions = { publicKey: { challenge: "Aw" } };
const assertionCredential = {
  id: "assertion-credential",
  rawId: new Uint8Array([7]).buffer,
  type: "public-key",
  response: {
    authenticatorData: new Uint8Array([8]).buffer,
    clientDataJSON: new Uint8Array([9]).buffer,
    signature: new Uint8Array([10]).buffer,
    userHandle: new Uint8Array([11]).buffer,
  },
  getClientExtensionResults: () => ({}),
} as unknown as PublicKeyCredential;

const originalCredentials = Object.getOwnPropertyDescriptor(navigator, "credentials");

afterEach(() => {
  if (originalCredentials) Object.defineProperty(navigator, "credentials", originalCredentials);
  else delete (navigator as unknown as { credentials?: CredentialsContainer }).credentials;
});

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((done, fail) => {
    resolve = done;
    reject = fail;
  });
  return { promise, reject, resolve };
}

function renderChoices() {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const onConfirmed = vi.fn();
  render(
    <QueryClientProvider client={queryClient}>
      <StepUpChoices onConfirmed={onConfirmed} />
    </QueryClientProvider>,
  );
  return { onConfirmed, queryClient };
}

function seedBob(queryClient: QueryClient) {
  activateAccountStorage(CLUSTER, BOB);
  useUi.getState().setDraft("bob-thread", "Bob private draft");
  queryClient.setQueryData(["bob-only"], { owner: BOB });
  return accountStorageKey(CLUSTER, BOB);
}

function expectBobUnchanged(queryClient: QueryClient, key: string, onConfirmed: ReturnType<typeof vi.fn>, pathname: string) {
  expect(useUi.getState().drafts).toEqual({ "bob-thread": "Bob private draft" });
  expect(localStorage.getItem(key)).toContain("Bob private draft");
  expect(queryClient.getQueryData(["bob-only"])).toEqual({ owner: BOB });
  expect(window.location.pathname).toBe(pathname);
  expect(onConfirmed).not.toHaveBeenCalled();
  expect(screen.queryByText(/account changed|credential failed|OIDC failed/)).not.toBeInTheDocument();
}

test.each(["resolve", "reject"] as const)("a passkey %s after an account switch cannot touch Bob's state", async (settlement) => {
  const pending = deferred<PublicKeyCredential>();
  const get = vi.fn(() => pending.promise);
  Object.defineProperty(navigator, "credentials", { configurable: true, value: { get } });
  const api = fakeApi({
    "GET /v1/auth/methods": methods,
    "POST /v1/auth/passkeys/reauths": { challenge: "alice-reauth", options: requestOptions },
    "POST /v1/auth/passkeys/reauths/complete": { user: ALICE },
  });
  activateAccountStorage(CLUSTER, ALICE);
  window.history.replaceState({}, "", "/alice-private");
  const { onConfirmed, queryClient } = renderChoices();

  fireEvent.click(await screen.findByRole("button", { name: /Use a passkey/ }));
  await waitFor(() => expect(get).toHaveBeenCalledOnce());
  const bobKey = seedBob(queryClient);
  window.history.replaceState({}, "", "/bob-private");

  await act(async () => {
    if (settlement === "resolve") pending.resolve(assertionCredential);
    else pending.reject(new Error("credential failed"));
    await pending.promise.catch(() => undefined);
    await Promise.resolve();
    await Promise.resolve();
  });

  expect(api.find("POST", "/v1/auth/passkeys/reauths/complete")).toHaveLength(0);
  expectBobUnchanged(queryClient, bobKey, onConfirmed, "/bob-private");
  expect(screen.getByRole("button", { name: /Use a passkey/ })).toBeDisabled();
});

test.each(["resolve", "reject"] as const)("an OIDC %s after cross-tab invalidation cannot touch Bob's state", async (settlement) => {
  const pending = deferred<Response>();
  const fetch = vi.fn((request: Request) => {
    const url = new URL(request.url);
    if (request.method === "GET" && url.pathname === "/v1/auth/methods") return Promise.resolve(json(methods));
    if (request.method === "POST" && url.pathname === "/v1/auth/oidc/google/reauth") return pending.promise;
    return Promise.resolve(problem(404, "unexpected request"));
  });
  vi.stubGlobal("fetch", fetch);
  const assign = vi.fn();
  vi.stubGlobal("location", { ...window.location, assign, origin: window.location.origin });
  activateAccountStorage(CLUSTER, ALICE);
  window.history.replaceState({}, "", "/alice-private");
  const { onConfirmed, queryClient } = renderChoices();

  fireEvent.click(await screen.findByRole("button", { name: "Continue with Google" }));
  await waitFor(() => expect(fetch).toHaveBeenCalledTimes(2));
  await act(async () => {
    window.dispatchEvent(
      new StorageEvent("storage", {
        key: ACCOUNT_CHANGE_SIGNAL_KEY,
        newValue: JSON.stringify({ version: 1, source: "other-tab", sequence: 1 }),
        storageArea: localStorage,
      }),
    );
  });
  const bobKey = seedBob(queryClient);
  window.history.replaceState({}, "", "/bob-private");

  await act(async () => {
    if (settlement === "resolve") pending.resolve(json({ url: "https://accounts.example/authorize" }));
    else pending.reject(new Error("OIDC failed"));
    await pending.promise.catch(() => undefined);
    await Promise.resolve();
    await Promise.resolve();
  });

  expect(assign).not.toHaveBeenCalled();
  expectBobUnchanged(queryClient, bobKey, onConfirmed, "/bob-private");
});

test("a current-account passkey failure still clears sensitive state and queries", async () => {
  fakeApi({
    "GET /v1/auth/methods": methods,
    "POST /v1/auth/passkeys/reauths": problem(400, "credential failed"),
  });
  activateAccountStorage(CLUSTER, BOB);
  useUi.getState().setDraft("bob-thread", "Bob private draft");
  const bobKey = accountStorageKey(CLUSTER, BOB);
  const { onConfirmed, queryClient } = renderChoices();
  queryClient.setQueryData(["bob-only"], { owner: BOB });

  fireEvent.click(await screen.findByRole("button", { name: /Use a passkey/ }));

  expect(await screen.findByText("credential failed")).toBeInTheDocument();
  expect(useUi.getState().drafts).toEqual({});
  expect(localStorage.getItem(bobKey)).toBeNull();
  expect(queryClient.getQueryData(["bob-only"])).toBeUndefined();
  expect(screen.getByRole("button", { name: /Use a passkey/ })).toBeEnabled();
  expect(onConfirmed).not.toHaveBeenCalled();
});

test("a current-account OIDC failure still clears sensitive state and queries", async () => {
  const fetch = vi.fn((request: Request) => {
    const url = new URL(request.url);
    if (request.method === "GET" && url.pathname === "/v1/auth/methods") return Promise.resolve(json(methods));
    if (request.method === "POST" && url.pathname === "/v1/auth/oidc/google/reauth") return Promise.reject(new Error("OIDC failed"));
    return Promise.resolve(problem(404, "unexpected request"));
  });
  vi.stubGlobal("fetch", fetch);
  activateAccountStorage(CLUSTER, BOB);
  useUi.getState().setDraft("bob-thread", "Bob private draft");
  const bobKey = accountStorageKey(CLUSTER, BOB);
  const { onConfirmed, queryClient } = renderChoices();
  queryClient.setQueryData(["bob-only"], { owner: BOB });

  fireEvent.click(await screen.findByRole("button", { name: "Continue with Google" }));

  expect(await screen.findByText("OIDC failed")).toBeInTheDocument();
  expect(useUi.getState().drafts).toEqual({});
  expect(localStorage.getItem(bobKey)).toBeNull();
  expect(queryClient.getQueryData(["bob-only"])).toBeUndefined();
  expect(onConfirmed).not.toHaveBeenCalled();
});

function json(body: unknown) {
  return new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });
}

function problem(status: number, detail: string) {
  return new Response(JSON.stringify({ title: "error", status, detail }), {
    status,
    headers: { "content-type": "application/problem+json" },
  });
}
