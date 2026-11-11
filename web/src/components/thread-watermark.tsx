import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect } from "react";
import { threadQuery } from "@/api/queries";
import { patchThread } from "@/lib/thread-actions";

/**
 * Marks the thread on screen seen (T3 Code's ThreadVisitWatermark): when it
 * opens, when its work stops while you look, and when you come back to the
 * tab, so its row shows "Done" only for what you haven't seen (§14.13).
 */
export function ThreadVisitWatermark({ threadId }: { threadId: string }) {
  const qc = useQueryClient();
  const thread = useQuery(threadQuery(threadId)).data?.thread;
  const loaded = !!thread;
  const status = thread?.status;
  useEffect(() => {
    if (!loaded || status === "running" || status === "starting" || document.visibilityState === "hidden") return;
    const t = qc.getQueryData(threadQuery(threadId).queryKey)?.thread;
    if (t) void patchThread(qc, t, { seen: true }).catch(() => {});
  }, [qc, threadId, loaded, status]);
  useEffect(() => {
    const onVisible = () => {
      const t = qc.getQueryData(threadQuery(threadId).queryKey)?.thread;
      if (document.visibilityState === "visible" && t) void patchThread(qc, t, { seen: true }).catch(() => {});
    };
    document.addEventListener("visibilitychange", onVisible);
    return () => document.removeEventListener("visibilitychange", onVisible);
  }, [qc, threadId]);
  return null;
}
