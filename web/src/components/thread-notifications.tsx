// T3 Code's ThreadNotificationCoordinator (MIT; see THIRD_PARTY_NOTICES.md), its desktop notifications.
import { useQueries } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useEffect, useRef } from "react";
import { threadsQuery } from "@/api/queries";
import type { Thread } from "@/api/types";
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

/**
 * Once you turn them on, a desktop notification when one of the org's
 * threads finishes, fails or needs your approval while this tab is in the
 * background; clicking it opens the thread. They clear when you come back.
 */
export function ThreadNotifications() {
  const on = useUi((s) => s.notifications);
  const { projects } = useCurrent();
  const navigate = useNavigate();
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
    for (const t of threads) {
      const title = threadNotice(seen.current.get(t.id), t.status);
      seen.current.set(t.id, t.status);
      if (!title || !away || typeof Notification === "undefined" || Notification.permission !== "granted") continue;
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
    }
  });

  return null;
}
