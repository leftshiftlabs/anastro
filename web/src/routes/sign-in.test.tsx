import { screen, waitFor } from "@testing-library/react";
import { expect, test } from "vitest";
import { useUi } from "@/lib/store";
import { fakeApi, me, problem, renderApp, signedIn } from "@/test/fake-api";

test("a browser that isn't signed in is told to open the UI from a device", async () => {
  fakeApi({ ...signedIn, "GET /v1/auth/whoami": { kind: "anonymous" } });
  const { router } = renderApp("/");
  expect(await screen.findByText("Open Anastro from your device")).toBeInTheDocument();
  expect(screen.getByText("anastroctl ui")).toBeInTheDocument();
  expect(router.state.location.pathname).toBe("/sign-in");
});

test("a signed-in browser goes past the sign-in page", async () => {
  fakeApi({ ...signedIn, "GET /v1/auth/whoami": me });
  const { router } = renderApp("/sign-in");
  await waitFor(() => expect(router.state.location.pathname).toBe("/"));
});

test("a 401 while signed in ends the browser's turn and forgets its drafts", async () => {
  let signedOut = false;
  fakeApi({
    ...signedIn,
    "GET /v1/auth/whoami": () => (signedOut ? { kind: "anonymous" } : me),
    "GET /v1/projects": () => (signedOut ? problem(401, "sign in to use this operation") : signedIn["GET /v1/projects"]),
  });
  const { router, queryClient } = renderApp("/");
  await waitFor(() => expect(router.state.location.pathname).toBe("/"));
  useUi.getState().setDraft("t1", "unsent");
  signedOut = true;
  await queryClient.invalidateQueries({ queryKey: ["projects"] });
  await waitFor(() => expect(router.state.location.pathname).toBe("/sign-in"));
  expect(useUi.getState().drafts.t1).toBeUndefined();
});
