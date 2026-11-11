// T3 Code's ThreadActivityAnnouncer and useLiveRegion (MIT; see THIRD_PARTY_NOTICES.md).
import { memo, useEffect, useRef } from "react";
import { type Activity, announcement } from "@/lib/thread-activity";

// NVDA reads a polite region's leftover text again when focus returns from a dialog, so it clears once spoken.
const CLEAR_AFTER_MS = 7_000;
const NBSP = String.fromCharCode(0xa0);

/** One polite live region for the open thread, saying when it needs you or its work ends. */
export const ThreadActivityAnnouncer = memo(function ThreadActivityAnnouncer({ status, request, stopped }: Activity) {
  const region = useRef<HTMLDivElement>(null);
  const last = useRef<Activity | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined);
  useEffect(() => {
    const next = { status, request, stopped };
    const said = announcement(last.current, next);
    last.current = next;
    const el = region.current;
    if (!said || !el) return;
    clearTimeout(timer.current);
    // A repeat counts as new with a trailing space screen readers skip.
    el.textContent = el.textContent === said ? `${said}${NBSP}` : said;
    timer.current = setTimeout(() => {
      if (region.current) region.current.textContent = "";
    }, CLEAR_AFTER_MS);
  }, [status, request, stopped]);
  useEffect(() => () => clearTimeout(timer.current), []);
  // No role="status": Orca maps it to a status bar in Chromium and drops its updates.
  return <div ref={region} aria-live="polite" className="sr-only" data-testid="thread-activity" />;
});
