// Its assistant's notices as they may go out (docs/assistant.md §7.3): they
// update its page and badge, and while this window is away show as OS
// notifications, as Settings → Notifications says for threads.
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useEffect } from "react";
import type { components } from "@/api/cluster";
import { desktop as app } from "@/lib/desktop";
import { useCurrent } from "@/lib/org";
import { useSettings } from "@/lib/settings";
import { assistantQuery } from "@/routes/assistant";
import { showToast } from "./ui/toast";

/** What `GET /v1/assistant/events` sends (`AssistantEvent`). */
type Event =
  | { type: "status"; assistant: components["schemas"]["Assistant"] }
  | { type: "notice"; notice: components["schemas"]["Notice"] };

export function AssistantEvents() {
  const { org } = useCurrent();
  const qc = useQueryClient();
  const navigate = useNavigate();
  const on = !!useQuery({ ...assistantQuery(org?.id ?? ""), enabled: !!org }).data;
  const mode = useSettings((s) => s.notificationMode);
  const toasts = useSettings((s) => s.inAppNotifications);
  useEffect(() => {
    if (!org || !on || typeof EventSource === "undefined") return;
    const events = new EventSource(`/v1/assistant/events?org=${org.id}`);
    events.addEventListener("status", (e) => {
      const ev = JSON.parse((e as MessageEvent).data) as Event;
      if (ev.type === "status") qc.setQueryData(assistantQuery(org.id).queryKey, ev.assistant);
      void qc.invalidateQueries({ queryKey: ["assistant", org.id, "runs"] });
    });
    events.addEventListener("notice", (e) => {
      const ev = JSON.parse((e as MessageEvent).data) as Event;
      void qc.invalidateQueries({ queryKey: ["assistant", org.id] });
      if (ev.type !== "notice") return;
      const n = ev.notice;
      const away = document.visibilityState !== "visible" || !document.hasFocus();
      if (toasts && !away) showToast(`Assistant: ${n.title}`, n.body.slice(0, 160));
      if (!away || (mode !== "notifications" && mode !== "notifications-and-sound")) return;
      if (app) {
        app.notify(`Assistant: ${n.title}`, n.body.slice(0, 200), "/assistant");
        return;
      }
      if (typeof Notification === "undefined" || Notification.permission !== "granted") return;
      try {
        const shown = new Notification(`Assistant: ${n.title}`, { body: n.body.slice(0, 200), tag: `assistant:${n.id}` });
        shown.addEventListener("click", () => {
          shown.close();
          window.focus();
          void navigate({ to: "/assistant" });
        });
      } catch {
        // Some browsers have Notification but won't show one from a page.
      }
    });
    return () => events.close();
  }, [org, on, mode, toasts, qc, navigate]);
  return null;
}
