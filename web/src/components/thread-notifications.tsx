// T3 Code's ThreadNotificationCoordinator (MIT; see THIRD_PARTY_NOTICES.md), its desktop notifications.
import { useQueries, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useEffect, useRef } from "react";
import { threadQuery, threadsQuery } from "@/api/queries";
import type { Thread, ThreadDetail } from "@/api/types";
import { desktop as app } from "@/lib/desktop";
import { useCurrent } from "@/lib/org";
import { useSettings } from "@/lib/settings";
import { useUi } from "@/lib/store";
import { showToast } from "./ui/toast";
import { limitDescription } from "./chat/usage-limit-banner";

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

/** A short chime, for the sound notifications (T3 Code's notification sound). */
function chime() {
  try {
    const ctx = new AudioContext();
    const osc = ctx.createOscillator();
    const gain = ctx.createGain();
    osc.type = "sine";
    osc.frequency.setValueAtTime(880, ctx.currentTime);
    osc.frequency.setValueAtTime(1320, ctx.currentTime + 0.09);
    gain.gain.setValueAtTime(0.0001, ctx.currentTime);
    gain.gain.exponentialRampToValueAtTime(0.15, ctx.currentTime + 0.02);
    gain.gain.exponentialRampToValueAtTime(0.0001, ctx.currentTime + 0.35);
    osc.connect(gain).connect(ctx.destination);
    osc.start();
    osc.stop(ctx.currentTime + 0.36);
    osc.addEventListener("ended", () => void ctx.close());
  } catch {
    // No audio here.
  }
}

/** The tab's title, with how many threads wait on you first: "(2) Anastro". */
export function badgedTitle(title: string, waiting: number): string {
  const base = title.replace(/^\(\d+\) /, "");
  return waiting > 0 ? `(${waiting}) ${base}` : base;
}

/**
 * As Settings → Notifications says (T3 Code's notification mode): a desktop
 * notification, a sound, or both, when one of the org's threads finishes,
 * fails, needs your approval or asks you something while this tab is in the
 * background, clicking it opening the thread, and they clear when you come
 * back; a toast in the app as well; and the tab's title counting the threads
 * that wait on you.
 */
export function ThreadNotifications() {
  const legacy = useUi((s) => s.notifications);
  const chosen = useSettings((s) => s.notificationMode);
  const mode = chosen === "off" && legacy ? "notifications" : chosen;
  const toasts = useSettings((s) => s.inAppNotifications);
  const badge = useSettings((s) => s.titleBadge);
  const desktop = mode === "notifications" || mode === "notifications-and-sound";
  const sound = mode === "sound" || mode === "notifications-and-sound";
  const on = mode !== "off" || toasts || badge;
  const { projects } = useCurrent();
  const navigate = useNavigate();
  const qc = useQueryClient();
  const lists = useQueries({
    queries: projects.map((p) => ({ ...threadsQuery(p.id), enabled: on, refetchIntervalInBackground: true })),
  });
  const threads = on ? lists.flatMap((l) => l.data ?? []) : [];
  const seen = useRef(new Map<string, Thread["status"]>());
  const limits = useRef(new Map<string, string>());
  // Projects whose list has loaded once: a thread that turns up in one after that is new.
  const loaded = useRef(new Set<string>());
  const shown = useRef(new Map<string, Notification>());

  const waiting = badge ? threads.filter((t) => t.status === "waiting").length : 0;
  useEffect(() => {
    document.title = badgedTitle(document.title, waiting);
    app?.setWaiting(waiting);
  }, [waiting]);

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
      limits.current.clear();
      loaded.current.clear();
      return;
    }
    const away = document.visibilityState !== "visible" || !document.hasFocus();
    const show = (t: Thread, title: string, description = t.title || "Untitled") => {
      if (app) {
        app.notify(title, description, `/projects/${t.project}/threads/${t.id}`);
        return;
      }
      try {
        shown.current.get(t.id)?.close();
        const n = new Notification(title, { body: description, tag: t.id });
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
    const tell = (t: Thread, title: string, description = t.title || "Untitled") => {
      if (toasts) showToast(title, description);
      if (!away) return;
      if (sound) chime();
      if (desktop && (app || (typeof Notification !== "undefined" && Notification.permission === "granted"))) show(t, title, description);
    };
    const firstLoad = new Set<string>();
    projects.forEach((p, i) => {
      if (lists[i]?.data && !loaded.current.has(p.id)) {
        loaded.current.add(p.id);
        firstLoad.add(p.id);
      }
    });
    for (const t of threads) {
      // One started since the list loaded (elsewhere: the CLI, a teammate, a
      // sub-agent) may already wait, have failed or be done by the next poll.
      const before = seen.current.get(t.id) ?? (firstLoad.has(t.project) ? undefined : "starting");
      const limit = t.usage_limit?.id;
      const newLimit = limit !== undefined && limits.current.get(t.id) !== limit;
      if (limit) limits.current.set(t.id, limit);
      const title = newLimit && before !== undefined ? "Usage limit reached" : threadNotice(before, t.status);
      seen.current.set(t.id, t.status);
      if (!title || (!away && !toasts) || (mode === "off" && !toasts)) continue;
      if (t.status !== "waiting") {
        if (t.usage_limit) tell(t, "Usage limit reached", `${t.title || "Untitled"}. ${limitDescription(t)}`);
        else tell(t, title);
        continue;
      }
      // The list says it waits; the thread says what for.
      qc.fetchQuery({ ...threadQuery(t.id), staleTime: 0 }).then(
        (d) => tell(t, waitingNotice(d)),
        () => tell(t, title),
      );
    }
  });

  return null;
}
