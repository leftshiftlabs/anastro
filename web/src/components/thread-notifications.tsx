// T3 Code's ThreadNotificationCoordinator (MIT; see THIRD_PARTY_NOTICES.md), its desktop notifications.
import { useQueries, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useEffect, useRef } from "react";
import { threadQuery, threadsQuery } from "@/api/queries";
import type { Thread, ThreadDetail } from "@/api/types";
import { useCurrent } from "@/lib/org";
import { useUi } from "@/lib/store";

/** What became of a thread worth telling you, from its status before and now; nothing for its first. */
export function threadNotice(before: Thread["status"] | undefined, now: Thread["status"]): string | null {
  if (before === undefined || before === now) return null;
  if (now === "waiting") return "Approval needed";
  if (now === "failed") return "Thread failed";
  if (now === "idle" && (before === "running" || before === "starting" || before === "waiting")) return "Thread completed";
  return null;
}

/** What a waiting thread waits for: your approval, or only your answer to its questions. */
export function waitingNotice(d: Pick<ThreadDetail, "pending_approvals" | "pending_questions">): string {
  return d.pending_approvals.length === 0 && d.pending_questions.length > 0 ? "Input needed" : "Approval needed";
}

/**
 * Once you turn them on, a desktop notification when one of the org's
 * threads finishes, fails, needs your approval or asks you something while
 * this tab is in the background; clicking it opens the thread. They clear
 * when you come back.
 */
export function ThreadNotifications() {
  const on = useUi((s) => s.notifications);
  const { projects } = useCurrent();
  const navigate = useNavigate();
  const qc = useQueryClient();
  const lists = useQueries({
    queries: projects.map((p) => ({ ...threadsQuery(p.id), enabled: on, refetchIntervalInBackground: true })),
  });
  const threads = on ? lists.flatMap((l) => l.data ?? []) : [];
  const seen = useRef(new Map<string, Thread["status"]>());
  const shown = useRef(new Map<string, Notification>());

  useEffect(() => {
    const clear = () => {
      for (const n of shown.current.values()) n.close();
      shown.current.clear();
    };
    window.addEventListener("focus", clear);
    return () => {
      window.removeEventListener("focus", clear);
      clear();
    };
  }, []);

  useEffect(() => {
    if (!on) {
      seen.current.clear();
      return;
    }
    const away = document.visibilityState !== "visible" || !document.hasFocus();
    const show = (t: Thread, title: string) => {
      try {
        shown.current.get(t.id)?.close();
        const n = new Notification(title, { body: t.title || "Untitled", tag: t.id });
        shown.current.set(t.id, n);
        n.addEventListener("click", () => {
          n.close();
          window.focus();
          void navigate({ to: "/projects/$projectId/threads/$threadId", params: { projectId: t.project, threadId: t.id } });
        });
      } catch {
        // Some browsers have Notification but won't show one from a page.
      }
    };
    for (const t of threads) {
      const title = threadNotice(seen.current.get(t.id), t.status);
      seen.current.set(t.id, t.status);
      if (!title || !away || typeof Notification === "undefined" || Notification.permission !== "granted") continue;
      if (t.status !== "waiting") {
        show(t, title);
        continue;
      }
      // The list says it waits; the thread says what for.
      qc.fetchQuery({ ...threadQuery(t.id), staleTime: 0 }).then(
        (d) => show(t, waitingNotice(d)),
        () => show(t, title),
      );
    }
  });

  return null;
}
