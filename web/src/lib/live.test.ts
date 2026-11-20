import { QueryClient } from "@tanstack/react-query";
import { afterEach, expect, test, vi } from "vitest";
import { connect, liveUp, pollUnlessLive } from "./live";

class FakeEvents {
  static last: FakeEvents | null = null;
  url: string;
  closed = false;
  onerror: (() => void) | null = null;
  handlers = new Map<string, ((e: { data: string }) => void)[]>();
  constructor(url: string) {
    this.url = url;
    FakeEvents.last = this;
  }
  addEventListener(name: string, h: (e: { data: string }) => void) {
    this.handlers.set(name, [...(this.handlers.get(name) ?? []), h]);
  }
  emit(name: string, data: unknown = {}) {
    for (const h of this.handlers.get(name) ?? []) h({ data: JSON.stringify(data) });
  }
  close() {
    this.closed = true;
  }
}

afterEach(() => vi.unstubAllGlobals());

test("hints invalidate what they name, and boards poll only while the stream is down", () => {
  vi.stubGlobal("EventSource", FakeEvents);
  const qc = new QueryClient();
  const invalidate = vi.spyOn(qc, "invalidateQueries");
  const stop = connect(qc, "o1");
  const events = FakeEvents.last!;
  expect(events.url).toBe("/v1/orgs/o1/events");
  expect(pollUnlessLive(5_000)()).toBe(5_000);

  events.emit("ready");
  expect(liveUp()).toBe(true);
  expect(pollUnlessLive(5_000)()).toBe(false);
  expect(invalidate).toHaveBeenCalledWith({ queryKey: ["boards"] });
  invalidate.mockClear();

  events.emit("board", { project: "p1", ids: ["b1"] });
  expect(invalidate.mock.calls).toEqual([[{ queryKey: ["boards", "p1"] }]]);
  invalidate.mockClear();

  events.emit("threads", { project: "p1", ids: ["t1"] });
  expect(invalidate.mock.calls).toEqual([
    [{ queryKey: ["threads"] }],
    [{ queryKey: ["thread", "t1"], exact: true }],
    [{ queryKey: ["boards", "p1"] }],
  ]);
  invalidate.mockClear();

  events.emit("pull-requests", { project: "p1", ids: ["t1"] });
  expect(invalidate.mock.calls).toEqual([[{ queryKey: ["thread", "t1", "pull-requests"] }], [{ queryKey: ["boards", "p1"] }]]);
  invalidate.mockClear();

  events.emit("notices", { project: "p1", ids: ["n1"] });
  expect(invalidate.mock.calls).toEqual([[{ queryKey: ["board-notices"] }]]);

  events.onerror!();
  expect(liveUp()).toBe(false);
  stop();
  expect(events.closed).toBe(true);
});

test("the stream closes while the page is hidden and reopens, refetching, when it's back", () => {
  vi.stubGlobal("EventSource", FakeEvents);
  const qc = new QueryClient();
  const stop = connect(qc, "o1");
  const first = FakeEvents.last!;
  first.emit("ready");
  let state: DocumentVisibilityState = "hidden";
  vi.spyOn(document, "visibilityState", "get").mockImplementation(() => state);
  document.dispatchEvent(new Event("visibilitychange"));
  expect(first.closed).toBe(true);
  expect(liveUp()).toBe(false);
  state = "visible";
  document.dispatchEvent(new Event("visibilitychange"));
  expect(FakeEvents.last).not.toBe(first);
  const invalidate = vi.spyOn(qc, "invalidateQueries");
  FakeEvents.last!.emit("ready");
  expect(invalidate).toHaveBeenCalledWith({ queryKey: ["threads"] });
  stop();
});
