// The Browser tab opening on its own when the agent opens a page (§15.3): its
// browser_open calls, as T3 Code's agent-opened previews reveal their tabs (MIT;
// see THIRD_PARTY_NOTICES.md).
import { useEffect, useRef } from "react";
import type { Machine, ThreadEntry } from "@/api/types";
import { useUi } from "./store";

type Part = { type: string; id?: string; name?: string; arguments?: Record<string, unknown> };
type Raw = { id: number; kind: string; model?: { content?: string | Part[] }[] };

/** The thread's browser_open calls: their entry, call ID and the machine they named (an ID or a name). */
export function browserOpens(entries: readonly ThreadEntry[]): { entry: number; id: string; machine: string }[] {
  const out: { entry: number; id: string; machine: string }[] = [];
  for (const e of entries.map((e) => e.entry as unknown as Raw)) {
    const content = e.kind === "pi.assistant" ? e.model?.[0]?.content : undefined;
    if (!Array.isArray(content)) continue;
    for (const p of content) {
      const machine = p.arguments?.machine;
      if (p.type === "toolCall" && p.name === "browser_open" && p.id && typeof machine === "string") out.push({ entry: e.id, id: p.id, machine });
    }
  }
  return out;
}

/** Show the Browser tab on the machine a new browser_open call names; not for the calls the thread had when it opened. */
export function useAgentBrowser(thread: string, entries: readonly ThreadEntry[] | undefined, machines: Machine[]) {
  const seen = useRef<{ thread: string; after: number; ids: Set<string> } | null>(null);
  useEffect(() => {
    if (!entries) return;
    const calls = browserOpens(entries);
    if (seen.current?.thread !== thread) {
      const after = Math.max(0, ...entries.map((e) => (e.entry as unknown as Raw).id));
      seen.current = { thread, after, ids: new Set(calls.map((c) => c.id)) };
      return;
    }
    const s = seen.current;
    for (const c of calls) {
      if (s.ids.has(c.id) || c.entry <= s.after) continue;
      s.ids.add(c.id);
      const m = machines.find((m) => m.id === c.machine || m.name === c.machine);
      if (m) useUi.getState().showBrowser(m.id);
    }
  }, [thread, entries, machines]);
}
