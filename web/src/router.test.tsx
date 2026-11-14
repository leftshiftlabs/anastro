import { QueryClientProvider } from "@tanstack/react-query";
import { RouterProvider, createMemoryHistory } from "@tanstack/react-router";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, test } from "vitest";
import { ACCOUNT_CHANGED, AccountChangedError, api as client, call } from "./api/client";
import { ACCOUNT_CHANGE_SIGNAL_KEY, accountStorageKey } from "./lib/account-storage";
import { useUi } from "./lib/store";
import { createApp } from "./router";
import { api as project, fakeApi, me, problem, renderApp, signedIn } from "./test/fake-api";

test("route hydration preserves UI state for the loaded account", async () => {
  useUi.setState({ org: "o2", lastProject: "p2" });
  fakeApi(signedIn);

  renderApp("/");

  expect(await screen.findByRole("button", { name: "Org: acme" })).toBeInTheDocument();
  expect(useUi.getState()).toMatchObject({ org: "o2", lastProject: "p2" });
});

test("retrying a failed startup loads the session again", async () => {
  let offline = true;
  const api = fakeApi({
    ...signedIn,
    "GET /v1/auth/whoami": () => {
      if (offline) throw new TypeError("Load failed");
      return me;
    },
  });
  const { queryClient, router } = createApp(createMemoryHistory({ initialEntries: ["/"] }));
  queryClient.setDefaultOptions({ queries: { retry: false } });
  render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  expect(await screen.findByRole("alert")).toHaveTextContent("Load failed");
  expect(screen.getByRole("heading", { name: "Couldn't load Anastro" })).toBeInTheDocument();
  offline = false;
  fireEvent.click(screen.getByRole("button", { name: "Try again" }));
  expect(await screen.findByText("Pick a thread to continue")).toBeInTheDocument();
  await waitFor(() => expect(screen.queryByText("Load failed")).not.toBeInTheDocument());
  expect(api.find("GET", "/v1/auth/whoami")).toHaveLength(2);
});

test("cross-tab account replacement removes the private cache and route", async () => {
  const aliceProject = { ...project, display_name: "Alice private project" };
  const api = fakeApi({
    ...signedIn,
    "GET /v1/projects": [aliceProject],
    "POST /v1/threads": { id: "must-not-run" },
  });
  const { queryClient, router } = renderApp("/projects/p1");
  const staleComposer = await screen.findByRole("textbox", { name: "Message" });
  expect((await screen.findAllByText("Alice private project")).length).toBeGreaterThan(0);
  act(() => queryClient.setQueryData(["alice-private"], { secret: true }));

  let abortObserved = false;
  let queryStarted = false;
  const pendingQuery = queryClient
    .fetchQuery({
      queryKey: ["alice-in-flight"],
      queryFn: ({ signal }) => {
        queryStarted = true;
        return new Promise((_resolve, reject) => signal.addEventListener("abort", () => {
          abortObserved = true;
          reject(signal.reason);
        }));
      },
    })
    .catch((error: unknown) => error);
  await waitFor(() => expect(queryStarted).toBe(true));

  let finishMutation!: (value: { data: { owner: string }; response: Response }) => void;
  const mutationResult = new Promise<{ data: { owner: string }; response: Response }>((resolve) => { finishMutation = resolve; });
  const pendingMutation = queryClient
    .getMutationCache()
    .build(queryClient, {
      mutationFn: () => call(mutationResult),
      onSuccess: (value) => queryClient.setQueryData(["late-private"], value),
      onError: (error) => queryClient.setQueryData(["late-private"], error),
    })
    .execute(undefined);
  const settledMutation = pendingMutation.catch((error: unknown) => error);

  const key = accountStorageKey(window.location.origin, me.id, me.device);
  expect(localStorage.getItem(key)).toBeNull();
  const signal = JSON.stringify({ version: 1, source: "other-tab", sequence: 1 });
  localStorage.setItem(ACCOUNT_CHANGE_SIGNAL_KEY, signal);
  await act(async () => {
    window.dispatchEvent(new StorageEvent("storage", { key: ACCOUNT_CHANGE_SIGNAL_KEY, newValue: signal, storageArea: localStorage }));
    await Promise.resolve();
  });

  expect(queryClient.getQueryData(["alice-private"])).toBeUndefined();
  expect(queryClient.getQueryData(["whoami"])).toEqual({ kind: "anonymous" });
  expect(abortObserved).toBe(true);
  await pendingQuery;
  await act(async () => {
    finishMutation({ data: { owner: "alice" }, response: new Response(null, { status: 200 }) });
  });
  expect(await settledMutation).toBeInstanceOf(AccountChangedError);
  expect(queryClient.getQueryData(["late-private"])).toBeUndefined();

  await waitFor(() => expect(router.state.location.pathname).toBe("/sign-in"));
  expect(screen.queryByText("Alice private project")).not.toBeInTheDocument();
  expect(screen.queryByRole("textbox", { name: "Message" })).not.toBeInTheDocument();
  fireEvent.change(staleComposer, { target: { value: "act with Bob's cookie" } });
  fireEvent.keyDown(staleComposer, { key: "Enter" });
  expect(api.find("POST", "/v1/threads")).toHaveLength(0);
});

test("protected requests carry the whoami session binding", async () => {
  const fake = fakeApi(signedIn);
  renderApp("/");
  await screen.findByText("Pick a thread to continue");

  expect(fake.find("GET", "/v1/auth/whoami")[0].headers.get("x-anastro-account-binding")).toBeNull();
  expect(fake.find("GET", "/v1/projects")[0].headers.get("x-anastro-account-binding")).toBe(me.device);
});

test("a server binding refusal clears stale queries, mutations, and routes", async () => {
  const fake = fakeApi({
    ...signedIn,
    "POST /v1/threads": () => problem(409, "the browser session changed", ACCOUNT_CHANGED),
  });
  const { queryClient, router } = renderApp("/");
  await screen.findByText("Pick a thread to continue");
  queryClient.setQueryData(["alice-private"], { secret: true });

  await expect(call(client.POST("/v1/threads", { body: { project: "p1", prompt: "stale" } as never }))).rejects.toBeInstanceOf(
    AccountChangedError,
  );

  expect(fake.find("POST", "/v1/threads")[0].headers.get("x-anastro-account-binding")).toBe(me.device);
  expect(queryClient.getQueryData(["alice-private"])).toBeUndefined();
  await waitFor(() => expect(router.state.location.pathname).toBe("/sign-in"));
});
