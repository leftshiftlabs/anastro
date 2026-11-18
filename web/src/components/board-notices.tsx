// Board notices (docs/board-automation.md §7): reviews waiting on you,
// changes asked for on your cards, steps failing, your triggers and sources
// failing. The live stream says when there's one; it shows as a toast, and
// while this window is away as an OS notification, as Settings →
// Notifications says for threads.
import { useQuery } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useEffect, useRef } from "react";
import { api, call } from "@/api/client";
import { desktop as app } from "@/lib/desktop";
import { pollUnlessLive } from "@/lib/live";
import { useCurrent } from "@/lib/org";
import { useSettings } from "@/lib/settings";
import { showToast } from "./ui/toast";

export const boardNoticesQuery = (org: string) => ({
  queryKey: ["board-notices", org],
  queryFn: () => call(api.GET("/v1/board-notices", { params: { query: { org } } })),
  refetchInterval: pollUnlessLive(60_000),
});

export function BoardNotices() {
  const { org } = useCurrent();
  const navigate = useNavigate();
  const mode = useSettings((s) => s.notificationMode);
  const toasts = useSettings((s) => s.inAppNotifications);
  const list = useQuery({ ...boardNoticesQuery(org?.id ?? ""), enabled: !!org });
  // What's been seen: the first answer is the baseline, never shown.
  const seen = useRef<Set<string> | null>(null);
  useEffect(() => {
    seen.current = null;
  }, [org?.id]);
  useEffect(() => {
    const notices = list.data;
    if (!notices) return;
    if (!seen.current) {
      seen.current = new Set(notices.map((n) => n.id));
      return;
    }
    const fresh = notices.filter((n) => !seen.current!.has(n.id)).reverse();
    for (const n of fresh) seen.current.add(n.id);
    const away = document.visibilityState !== "visible" || !document.hasFocus();
    for (const n of fresh) {
      if (toasts && !away) showToast(n.title, n.body.slice(0, 160));
      if (!away || (mode !== "notifications" && mode !== "notifications-and-sound")) continue;
      if (app) {
        app.notify(n.title, n.body.slice(0, 200), n.link);
        continue;
      }
      if (typeof Notification === "undefined" || Notification.permission !== "granted") continue;
      try {
        const shown = new Notification(n.title, { body: n.body.slice(0, 200), tag: `board:${n.id}` });
        shown.addEventListener("click", () => {
          shown.close();
          window.focus();
          void navigate({ to: n.link });
        });
      } catch {
        // Some browsers have Notification but won't show one from a page.
      }
    }
  }, [list.data, mode, toasts, navigate]);
  return null;
}
