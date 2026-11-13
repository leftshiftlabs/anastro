import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, renderHook } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { FakeEventSource } from "@/test/fake-api";
import { usePullRequestEvents } from "./pull-requests";

test("webhook invalidations refresh list, details and patches and close on unmount", () => {
  FakeEventSource.instances = [];
  vi.stubGlobal("EventSource",FakeEventSource);
  const qc = new QueryClient();
  const keys = [["thread","t1","pull-requests"],["thread","t1","pull-request","acme/api",12],["thread","t1","pull-request","acme/api",12,"files"]];
  keys.forEach((key) => qc.setQueryData(key,{}));
  qc.setQueryData(["thread","other","pull-requests"],{});
  const {unmount} = renderHook(() => usePullRequestEvents("t1"),{wrapper:({children}) => <QueryClientProvider client={qc}>{children}</QueryClientProvider>});
  const events = FakeEventSource.instances[0]!;
  expect(events.url).toBe("/v1/threads/t1/pull-requests/events");
  act(() => events.emit("pull-requests",{}));
  keys.forEach((key) => expect(qc.getQueryState(key)?.isInvalidated).toBe(true));
  expect(qc.getQueryState(["thread","other","pull-requests"])?.isInvalidated).toBe(false);
  unmount();
  expect(events.closed).toBe(true);
});
