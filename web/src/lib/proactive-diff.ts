// The Diff tab opening on its own when a run ends with changes, as T3 Code's
// useProactivePanels opens a completed turn's diff (MIT; see THIRD_PARTY_NOTICES.md).
import { useQueryClient } from "@tanstack/react-query";
import { useEffect, useRef } from "react";
import { machineDiffQuery } from "@/api/queries";
import { entryId } from "@/api/threads";
import type { FsDiff, Machine, ThreadDetail, ThreadEntry } from "@/api/types";
import { diffScopes, machineCalls } from "./diff-scopes";
import { useSettings } from "./settings";
import { useUi } from "./store";

type Status = ThreadDetail["thread"]["status"];

const busy = (s: Status) => s === "running" || s === "waiting" || s === "starting";

/** Worth opening the panel for: T3 Code's 3 files or 50 changed lines. */
export function bigEnough(diff: FsDiff): boolean {
  if (diff.changes.length >= 3) return true;
  let lines = 0;
  for (const line of (diff.diff ?? "").split("\n"))
    if ((line.startsWith("+") && !line.startsWith("+++")) || (line.startsWith("-") && !line.startsWith("---"))) lines++;
  return lines >= 50;
}

/**
 * When a run you watched ends (the thread back to idle) and its machine's
 * latest turn changed during it, open the Diff tab there. Not if you made a
 * choice in the panel since the run began, not while the Diff tab already
 * shows, and not for a small change.
 */
export function useProactiveDiff(thread: string, status: Status | undefined, entries: ThreadEntry[] | undefined, machines: Machine[]) {
  const qc = useQueryClient();
  const run = useRef<{ thread: string; after: number; actions: number } | null>(null);
  useEffect(() => {
    if (!status) return;
    if (run.current && run.current.thread !== thread) run.current = null;
    if (busy(status)) {
      const after = (entries ?? []).reduce((max, e) => Math.max(max, entryId(e)), 0);
      run.current ??= { thread, after, actions: useUi.getState().actions };
      return;
    }
    const started = useSettings.getState().proactiveDiff ? run.current : null;
    run.current = null;
    if (!started || status !== "idle" || !entries) return;
    const ui = useUi.getState();
    if (ui.panel.open && ui.inspector.tab === "diff") return;
    const changed = machines.flatMap((m) => {
      const calls = machineCalls(entries, m);
      const last = calls.at(-1);
      const turn = diffScopes(calls, []).turns[0];
      return last && last.entry > started.after && turn?.to === last.fsAfter ? [{ m, turn }] : [];
    });
    // The machine the panel shows first.
    changed.sort((a, b) => Number(b.m.id === ui.inspector.machine) - Number(a.m.id === ui.inspector.machine));
    void (async () => {
      for (const { m, turn } of changed) {
        const diff = await qc.fetchQuery(machineDiffQuery(m.id, turn.from, turn.to, m.head)).catch(() => undefined);
        if (diff && bigEnough(diff)) {
          useUi.getState().proposeDiff(m.id, started.actions);
          return;
        }
      }
    })();
  }, [qc, thread, status, entries, machines]);
}
