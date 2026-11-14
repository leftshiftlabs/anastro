import { type QueryClient, useQueryClient } from "@tanstack/react-query";
import { useEffect, useState } from "react";
import { bindSensitiveAccountUrl } from "@/lib/account-generation";
import type { Live } from "@/lib/entries";
import { api, call } from "./client";
import type { ThreadDetail, ThreadEntries, ThreadEntry } from "./types";

const key = (id: string) => ["thread", id, "entries", "current"];

/** Pi's entry ID: the entry's place in its session's log. */
export const entryId = (e: ThreadEntry) => (e.entry as unknown as { id: number }).id;

/** Add entries to the cached log, newest first, each once. */
export function mergeEntries(qc: QueryClient, id: string, add: ThreadEntry[], older?: { next_before?: number | null }) {
  qc.setQueryData<ThreadEntries>(key(id), (page) => {
    const have = page?.entries ?? [];
    const seen = new Set(have.map((e) => entryId(e)));
    const entries = [...have, ...add.filter((e) => !seen.has(entryId(e)))].sort(
      (a, b) => entryId(b) - entryId(a),
    );
    return {
      entries,
      next_before: older ? (older.next_before ?? null) : (page?.next_before ?? null),
      next_after: null,
    };
  });
}

export async function loadOlder(qc: QueryClient, id: string, before: number) {
  const page = await call(api.GET("/v1/threads/{id}/entries", { params: { path: { id }, query: { before, limit: 200 } } }));
  mergeEntries(qc, id, page.entries, page);
}

type SidecarState = Partial<
  Pick<ThreadDetail, "conversation_id" | "pending_approvals" | "pending_questions" | "branches" | "run_failure" | "queued" | "todos" | "clear_pending">
> & {
  status?: ThreadDetail["thread"]["status"];
};

/**
 * The thread's live updates (§15.1): new entries into the cached log, its
 * status, approvals and questions into the cached thread, and the live state of the
 * model's answer and running tools, from `GET /v1/threads/{id}/events`.
 */
export function useThreadEvents(id: string, after: number | undefined, enabled: boolean): Live | undefined {
  const qc = useQueryClient();
  const [live, setLive] = useState<Live>();
  useEffect(() => {
    if (!enabled) return;
    setLive(undefined);
    const url = `/v1/threads/${id}/events${after !== undefined ? `?after=${after}` : ""}`;
    const events = new EventSource(bindSensitiveAccountUrl(url));
    events.addEventListener("entry", (e) => {
      mergeEntries(qc, id, [JSON.parse((e as MessageEvent).data) as ThreadEntry]);
    });
    events.addEventListener("live", (e) => {
      setLive((JSON.parse((e as MessageEvent).data) as { live: Live }).live);
    });
    // The messages waiting for the current work (§14.6).
    events.addEventListener("queue", (e) => {
      const { queued } = JSON.parse((e as MessageEvent).data) as Pick<ThreadDetail, "queued">;
      qc.setQueryData<ThreadDetail>(["thread", id], (d) => d && { ...d, queued });
    });
    events.addEventListener("status", (e) => {
      const s = JSON.parse((e as MessageEvent).data) as SidecarState;
      const before = qc.getQueryData<ThreadDetail>(["thread", id]);
      qc.setQueryData<ThreadDetail>(["thread", id], (d) =>
        d && {
          ...d,
          thread: { ...d.thread, status: s.status ?? d.thread.status,
            ...(s.status && s.status !== "failed" ? { usage_limit: null } : {}) },
          conversation_id: s.conversation_id ?? d.conversation_id,
          pending_approvals: s.pending_approvals ?? d.pending_approvals,
          pending_questions: s.pending_questions ?? d.pending_questions,
          branches: s.branches ?? d.branches,
          clear_pending: s.clear_pending ?? d.clear_pending,
          run_failure: s.run_failure ?? null,
          queued: s.queued ?? d.queued,
          todos: s.todos ?? null,
        },
      );
      // A rollback moved the thread onto another branch: its log is another one now.
      if (before && s.conversation_id !== undefined && s.conversation_id !== before.conversation_id)
        void qc.invalidateQueries({ queryKey: ["thread", id] });
      if (s.status !== "running") setLive(undefined);
      if (s.status === "failed" && before?.thread.status !== "failed") void qc.invalidateQueries({ queryKey: ["thread", id] });
      void qc.invalidateQueries({ queryKey: ["threads"] });
    });
    return () => events.close();
  }, [id, after, enabled, qc]);
  return live;
}
