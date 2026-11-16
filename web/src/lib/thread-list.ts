// Threads as the sidebar shelves them (§15.2), after T3 Code's
// (MIT; see THIRD_PARTY_NOTICES.md) Sidebar.logic.ts, threadSettled.ts and
// SidebarThreadRow.tsx: pinned first, then the active ones in the order you
// gave them (running ones too, labelled on the row, as T3 Code's project
// folders have no Working shelf), then the Snoozed and Settled shelves. Pins,
// orders, settles, snoozes and reads are each person's own (§14.13).
import type { Thread } from "@/api/types";

export type Section = "pinned" | "active" | "snoozed" | "settled";

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;

/** T3 Code's sidebarAutoSettleAfterDays: 7 by default, 1 to 90, or never. */
export const AUTO_SETTLE_DAYS = 7;
export const MIN_AUTO_SETTLE_DAYS = 1;
export const MAX_AUTO_SETTLE_DAYS = 90;

/** The Settled shelf shows this many, and "Show more" this many more (T3 Code's). */
export const SETTLED_INITIAL = 10;
export const SETTLED_PAGE = 25;

const at = (t: string | null | undefined) => (t ? Date.parse(t) : NaN);

const busy = (t: Thread) => t.status === "running" || t.status === "starting";

/** A snooze that has passed and you haven't looked at since: the thread "woke". */
export function woke(t: Thread, now: number): boolean {
  return at(t.snoozed_until) <= now;
}

/** Snoozed for now: until its time, unless it needs you or failed meanwhile. */
export function snoozed(t: Thread, now: number): boolean {
  return at(t.snoozed_until) > now && t.status !== "waiting" && (t.status !== "failed" || !!t.usage_limit);
}

/** Settled by you, or for being idle `days` days (T3 Code's auto-settle); never when pinned, or kept active. */
export function settled(t: Thread, now: number, days: number | null): boolean {
  if (t.settled_at) return true;
  if (days === null || !t.auto_settle || t.unsettled_at || t.pinned || t.status !== "idle" || woke(t, now)) return false;
  // A snooze that ended counts as activity, as T3 Code's lastSnoozeWakeAt does.
  const since = Math.max(at(t.last_activity_at) || 0, at(t.snoozed_until) || 0);
  return since < now - days * DAY;
}

export function sectionOf(t: Thread, now: number, days: number | null): Section {
  if (snoozed(t, now)) return "snoozed";
  if (settled(t, now, days)) return "settled";
  if (t.pinned) return "pinned";
  return "active";
}

const latest = (a: Thread, b: Thread) => at(b.last_activity_at) - at(a.last_activity_at);

/**
 * The active ones as you ordered them (T3 Code's sortActiveThreadsByOrderKey): those
 * you haven't moved first, newest first, then yours, lowest first. Activity never moves one.
 */
export function byActiveOrder(a: Thread, b: Thread): number {
  const x = a.active_order ?? null;
  const y = b.active_order ?? null;
  if (x === null && y !== null) return -1;
  if (x !== null && y === null) return 1;
  const order = x !== null && y !== null ? x - y : at(b.created_at) - at(a.created_at);
  return order || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);
}

export type Shelves = Record<Section, Thread[]>;

/** Each section's threads, in the order it lists them. */
export function shelve(threads: Thread[], now: number, days: number | null): Shelves {
  const out: Shelves = { pinned: [], active: [], snoozed: [], settled: [] };
  for (const t of threads) out[sectionOf(t, now, days)].push(t);
  out.pinned.sort((a, b) => (a.pin_order ?? Infinity) - (b.pin_order ?? Infinity) || latest(a, b));
  out.active.sort(byActiveOrder);
  out.snoozed.sort((a, b) => at(a.snoozed_until) - at(b.snoozed_until));
  out.settled.sort((a, b) => (at(b.settled_at) || at(b.last_activity_at)) - (at(a.settled_at) || at(a.last_activity_at)));
  return out;
}

export type RowStatus = {
  label: "Working" | "Waiting" | "Approval" | "Input" | "Failed" | "Paused" | "Woke" | "Done";
  tone: string;
};

/** The label a row shows in place of its age (T3 Code's top status). */
export function rowStatus(t: Thread, now: number): RowStatus | null {
  // A sub-agent of its waiting on you says so on its row, over its own work (T3 Code's pendingSubagentRequest).
  if (t.subagent_waiting_on === "approval") return { label: "Approval", tone: "text-warning-foreground" };
  if (t.subagent_waiting_on === "question") return { label: "Input", tone: "text-indigo-600 dark:text-indigo-300" };
  if (busy(t)) return { label: "Working", tone: "text-info-foreground" };
  if (t.status === "waiting") {
    if (t.waiting_on === "approval") return { label: "Approval", tone: "text-warning-foreground" };
    if (t.waiting_on === "question") return { label: "Input", tone: "text-indigo-600 dark:text-indigo-300" };
    return { label: "Waiting", tone: "text-muted-foreground" };
  }
  if (t.status === "failed" && t.usage_limit) return { label: "Paused", tone: "text-warning-foreground" };
  if (t.status === "failed") return { label: "Failed", tone: "text-destructive-foreground" };
  if (woke(t, now)) return { label: "Woke", tone: "text-warning-foreground" };
  if (t.unread) return { label: "Done", tone: "text-success-foreground" };
  return null;
}

/** `now`, `5m`, `3h`, `2d`, `6w`: how long ago, as a row has room for. */
export function shortAgo(t: string | null | undefined, now: number): string {
  const ms = now - at(t);
  if (!Number.isFinite(ms)) return "";
  if (ms < MINUTE) return "now";
  if (ms < HOUR) return `${Math.floor(ms / MINUTE)}m`;
  if (ms < DAY) return `${Math.floor(ms / HOUR)}h`;
  if (ms < 7 * DAY) return `${Math.floor(ms / DAY)}d`;
  return `${Math.floor(ms / (7 * DAY))}w`;
}

/** How long until a snoozed thread wakes: `12m`, `3h`, `2d` (T3 Code's snoozeWakeLabel). */
export function wakeLabel(until: string, now: number): string {
  const left = at(until) - now;
  if (!(left > 0)) return "now";
  if (left < HOUR) return `${Math.max(1, Math.ceil(left / MINUTE))}m`;
  if (left < DAY) return `${Math.ceil(left / HOUR)}h`;
  return `${Math.ceil(left / DAY)}d`;
}

/** The time a row's age is of: when you settled it, on the Settled shelf; else its latest activity (T3 Code's latest reply). */
export function rowTime(t: Thread, section: Section): string {
  return section === "settled" && t.settled_at ? t.settled_at : t.last_activity_at;
}

export type SnoozePreset = { id: string; label: string; when: string; until: string };

type PresetSetting = { kind: "after"; minutes: number } | { kind: "at"; day: "today" | "tomorrow" | "monday"; time: string };

/** T3 Code's DEFAULT_SNOOZE_PRESETS. */
const PRESETS: PresetSetting[] = [
  { kind: "after", minutes: 60 },
  { kind: "after", minutes: 180 },
  { kind: "at", day: "today", time: "18:00" },
  { kind: "at", day: "tomorrow", time: "09:00" },
  { kind: "at", day: "monday", time: "09:00" },
];

const time = (d: Date) => d.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });

const plural = (n: number, unit: string) => `${n} ${unit}${n === 1 ? "" : "s"}`;

function presetOf(p: PresetSetting, now: Date): SnoozePreset | null {
  if (p.kind === "after") {
    const wake = new Date(now.getTime() + p.minutes * MINUTE);
    const label = `In ${p.minutes % 60 === 0 ? plural(p.minutes / 60, "hour") : plural(p.minutes, "minute")}`;
    const when = wake.toDateString() === now.toDateString() ? time(wake) : `${wake.toLocaleDateString(undefined, { weekday: "short" })} ${time(wake)}`;
    return { id: `after:${p.minutes}`, label, when, until: wake.toISOString() };
  }
  const ahead = p.day === "today" ? 0 : p.day === "tomorrow" ? 1 : (1 - now.getDay() + 7) % 7 || 7;
  const wake = new Date(now);
  wake.setDate(wake.getDate() + ahead);
  wake.setHours(Number(p.time.slice(0, 2)), Number(p.time.slice(3)), 0, 0);
  // A time today that has passed waits for tomorrow's menu.
  if (wake.getTime() <= now.getTime()) return null;
  const hour = Number(p.time.slice(0, 2));
  const label =
    ahead === 0 ? (hour < 12 ? "This morning" : hour < 17 ? "This afternoon" : "This evening") : ahead === 1 ? "Tomorrow" : "Next week";
  return { id: `at:${p.day}:${p.time}`, label, when: label === "Next week" ? `${wake.toLocaleDateString(undefined, { weekday: "short" })} ${time(wake)}` : time(wake), until: wake.toISOString() };
}

/** The snooze menu (T3 Code's resolveSnoozePresets): soonest first, one a wake minute. */
export function snoozePresets(now: Date): SnoozePreset[] {
  const seen = new Set<number>();
  return PRESETS.flatMap((p) => presetOf(p, now) ?? [])
    .sort((a, b) => at(a.until) - at(b.until))
    .filter((p) => {
      const minute = Math.floor(at(p.until) / MINUTE);
      if (seen.has(minute)) return false;
      seen.add(minute);
      return true;
    });
}

export type CustomSnooze =
  | { mode: "date"; date: string; time: string }
  | { mode: "duration"; amount: string; unit: "minutes" | "hours" | "days" };

/** When a custom snooze wakes (T3 Code's resolveCustomSnooze), or null for a time that isn't ahead. */
export function customSnooze(input: CustomSnooze, now: Date): string | null {
  let wake: Date;
  if (input.mode === "duration") {
    const amount = Number(input.amount);
    if (!input.amount.trim() || !Number.isFinite(amount) || amount <= 0) return null;
    wake = new Date(now.getTime() + amount * { minutes: MINUTE, hours: HOUR, days: DAY }[input.unit]);
  } else {
    if (!/^\d{4}-\d{2}-\d{2}$/.test(input.date) || !/^\d{2}:\d{2}$/.test(input.time)) return null;
    wake = new Date(`${input.date}T${input.time}:00`);
    // Rolled-over dates and local times a DST change skips.
    if (localDate(wake) !== input.date || localTime(wake) !== input.time) return null;
  }
  return wake.getTime() > now.getTime() ? wake.toISOString() : null;
}

const pad = (n: number) => String(n).padStart(2, "0");

export const localDate = (d: Date) => `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
export const localTime = (d: Date) => `${pad(d.getHours())}:${pad(d.getMinutes())}`;
