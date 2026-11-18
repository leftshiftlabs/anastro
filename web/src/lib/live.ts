// Live updates (docs/board-automation.md §2): one stream per org of hints
// naming what changed. Each hint invalidates the queries showing it, so they
// refetch with the person's own credentials. While the stream is up, boards
// stop polling; while it's down they poll as they did.
import type { QueryClient } from "@tanstack/react-query";
import { useSyncExternalStore } from "react";

type Hint = { project: string; ids: string[] };

let up = false;
const listeners = new Set<() => void>();
function setUp(v: boolean) {
  if (up === v) return;
  up = v;
  listeners.forEach((l) => l());
}

/** Whether the org's stream is open now. */
export const liveUp = () => up;

export function useLiveUp() {
  return useSyncExternalStore(
    (l) => {
      listeners.add(l);
      return () => void listeners.delete(l);
    },
    liveUp,
    () => false,
  );
}

/** A query's poll: none while the stream is up, `fallback` while it's down. */
export const pollUnlessLive = (fallback: number) => () => (up ? false : fallback);

/** What one hint refetches. */
export function apply(qc: QueryClient, kind: string, h: Hint) {
  switch (kind) {
    case "board":
    case "boards":
      void qc.invalidateQueries({ queryKey: ["boards", h.project] });
      return;
    case "threads":
    case "thread-state":
      void qc.invalidateQueries({ queryKey: ["threads"] });
      for (const id of h.ids) void qc.invalidateQueries({ queryKey: ["thread", id], exact: true });
      // Boards show their cards' threads.
      void qc.invalidateQueries({ queryKey: ["boards", h.project] });
      return;
    case "pull-requests":
      for (const id of h.ids) void qc.invalidateQueries({ queryKey: ["thread", id, "pull-requests"] });
      void qc.invalidateQueries({ queryKey: ["boards", h.project] });
      return;
    case "triggers":
      void qc.invalidateQueries({ queryKey: ["triggers", h.project] });
      return;
    case "notices":
      void qc.invalidateQueries({ queryKey: ["board-notices"] });
      return;
  }
}

const KINDS = ["board", "boards", "threads", "thread-state", "pull-requests", "triggers", "notices"];

/**
 * Open the org's stream, and keep it open while the page is visible. Every
 * (re)connect refetches what's shown, so a hint missed while it was down
 * costs nothing. Returns a function closing it.
 */
export function connect(qc: QueryClient, org: string): () => void {
  if (typeof EventSource === "undefined") return () => {};
  let events: EventSource | null = null;
  const refetch = () => {
    void qc.invalidateQueries({ queryKey: ["boards"] });
    void qc.invalidateQueries({ queryKey: ["threads"] });
  };
  const open = () => {
    if (events) return;
    events = new EventSource(`/v1/orgs/${org}/events`);
    events.addEventListener("ready", () => {
      setUp(true);
      refetch();
    });
    events.addEventListener("lagged", refetch);
    for (const kind of KINDS) {
      events.addEventListener(kind, (e) => {
        try {
          apply(qc, kind, JSON.parse((e as MessageEvent).data) as Hint);
        } catch {
          // A hint we can't read: the next reconnect refetches.
        }
      });
    }
    // EventSource reconnects by itself; until it does, poll.
    events.onerror = () => setUp(false);
  };
  const close = () => {
    events?.close();
    events = null;
    setUp(false);
  };
  // A phone closes it in the background, and it reopens (and refetches) on return.
  const visibility = () => (document.visibilityState === "hidden" ? close() : open());
  document.addEventListener("visibilitychange", visibility);
  if (document.visibilityState !== "hidden") open();
  return () => {
    document.removeEventListener("visibilitychange", visibility);
    close();
  };
}
