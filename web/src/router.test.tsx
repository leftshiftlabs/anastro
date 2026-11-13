import { QueryClientProvider } from "@tanstack/react-query";
import { RouterProvider, createMemoryHistory } from "@tanstack/react-router";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, test } from "vitest";
import { createApp } from "./router";
import { fakeApi, me, signedIn } from "./test/fake-api";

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
