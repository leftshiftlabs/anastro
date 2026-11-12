import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { renderHook, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, expect, test, vi } from "vitest";
import { fakeApi } from "@/test/fake-api";
import { useShownMachine } from "./shown-machine";
import { useUi } from "./store";

afterEach(() => vi.unstubAllGlobals());

function wrapper({ children }: { children: ReactNode }) {
  return <QueryClientProvider client={new QueryClient()}>{children}</QueryClientProvider>;
}

test("a remembered machine that's gone (another cluster's, at the same localhost port) is forgotten, and asked for once", async () => {
  const api = fakeApi({});
  useUi.setState({ thread: undefined, inspector: { tab: null, machine: "m-elsewhere" } });
  const { result } = renderHook(() => useShownMachine(), { wrapper });
  await waitFor(() => expect(useUi.getState().inspector.machine).toBeUndefined());
  expect(result.current.id).toBeUndefined();
  expect(api.find("GET", "/v1/machines/m-elsewhere")).toHaveLength(1);
});
