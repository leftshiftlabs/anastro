import { describe, expect, test } from "vitest";
import { thread } from "@/test/fake-api";
import { customSnooze, rowStatus, sectionOf, shelve, shortAgo, snoozePresets, wakeLabel } from "./thread-list";

const NOW = Date.parse("2026-11-10T12:00:00Z");
const ago = (ms: number) => new Date(NOW - ms).toISOString();
const later = (ms: number) => new Date(NOW + ms).toISOString();
const DAY = 86_400_000;
const t = (over: Parameters<typeof thread>[0]) => thread({ last_activity_at: ago(60_000), ...over }).thread;

describe("sections", () => {
  test("snoozed before settled before pinned before active, running or not", () => {
    expect(sectionOf(t({ snoozed_until: later(DAY), settled_at: ago(1), pinned: true }), NOW, 7)).toBe("snoozed");
    expect(sectionOf(t({ settled_at: ago(1), pinned: true }), NOW, 7)).toBe("settled");
    expect(sectionOf(t({ pinned: true, status: "running" }), NOW, 7)).toBe("pinned");
    expect(sectionOf(t({ status: "running" }), NOW, 7)).toBe("active");
    expect(sectionOf(t({}), NOW, 7)).toBe("active");
  });

  test("active threads keep your order: unmoved ones first, newest first, then yours; activity moves none", () => {
    const ids = (ts: ReturnType<typeof t>[]) => shelve(ts, NOW, 7).active.map((x) => x.id);
    expect(
      ids([
        t({ id: "moved-2", active_order: 2, last_activity_at: ago(1_000) }),
        t({ id: "old", created_at: ago(DAY) }),
        t({ id: "moved-0", active_order: 0, status: "running" }),
        t({ id: "new", created_at: ago(1_000), last_activity_at: ago(DAY) }),
      ]),
    ).toEqual(["new", "old", "moved-0", "moved-2"]);
  });

  test("a snoozed thread that needs you or failed shows again", () => {
    expect(sectionOf(t({ snoozed_until: later(DAY), status: "waiting" }), NOW, 7)).toBe("active");
    expect(sectionOf(t({ snoozed_until: later(DAY), status: "failed" }), NOW, 7)).toBe("active");
  });

  test("idle threads settle after the days set, unless pinned, kept active, opted out or never", () => {
    const idle = { last_activity_at: ago(8 * DAY) };
    expect(sectionOf(t(idle), NOW, 7)).toBe("settled");
    expect(sectionOf(t(idle), NOW, 10)).toBe("active");
    expect(sectionOf(t(idle), NOW, null)).toBe("active");
    expect(sectionOf(t({ ...idle, pinned: true }), NOW, 7)).toBe("pinned");
    expect(sectionOf(t({ ...idle, auto_settle: false }), NOW, 7)).toBe("active");
    expect(sectionOf(t({ ...idle, unsettled_at: ago(9 * DAY) }), NOW, 7)).toBe("active");
    expect(sectionOf(t({ ...idle, status: "failed" }), NOW, 7)).toBe("active");
    // A snooze that ended is activity; one that ended and you haven't looked at woke it.
    expect(sectionOf(t({ ...idle, snoozed_until: ago(DAY) }), NOW, 7)).toBe("active");
  });

  test("shelves sort pins by their order, not the rest by activity, snoozes by wake", () => {
    const s = shelve(
      [
        t({ id: "a", last_activity_at: ago(5_000) }),
        t({ id: "b", last_activity_at: ago(1_000) }),
        t({ id: "p2", pinned: true, pin_order: 2 }),
        t({ id: "p1", pinned: true, pin_order: 1 }),
        t({ id: "z2", snoozed_until: later(2 * DAY) }),
        t({ id: "z1", snoozed_until: later(DAY) }),
      ],
      NOW,
      7,
    );
    expect(s.pinned.map((x) => x.id)).toEqual(["p1", "p2"]);
    expect(s.active.map((x) => x.id)).toEqual(["a", "b"]);
    expect(s.snoozed.map((x) => x.id)).toEqual(["z1", "z2"]);
  });
});

test("rows label what needs you, then what woke, then what's done", () => {
  const label = (over: Parameters<typeof t>[0]) => rowStatus(t(over), NOW)?.label;
  expect(label({ status: "running" })).toBe("Working");
  expect(label({ status: "waiting", waiting_on: "approval" })).toBe("Approval");
  expect(label({ status: "waiting", waiting_on: "question" })).toBe("Input");
  expect(label({ status: "waiting" })).toBe("Waiting");
  expect(label({ status: "failed", unread: true })).toBe("Failed");
  expect(label({ snoozed_until: ago(1), unread: true })).toBe("Woke");
  expect(label({ unread: true })).toBe("Done");
  expect(label({})).toBeUndefined();
  // A sub-agent waiting on you, over the parent's own work.
  expect(label({ status: "running", subagent_waiting_on: "approval" })).toBe("Approval");
  expect(label({ status: "running", subagent_waiting_on: "question" })).toBe("Input");
});

test("ages and wake times fit a row", () => {
  expect(shortAgo(ago(30_000), NOW)).toBe("now");
  expect(shortAgo(ago(5 * 60_000), NOW)).toBe("5m");
  expect(shortAgo(ago(3 * 3_600_000), NOW)).toBe("3h");
  expect(shortAgo(ago(2 * DAY), NOW)).toBe("2d");
  expect(shortAgo(ago(15 * DAY), NOW)).toBe("2w");
  expect(wakeLabel(later(90_000), NOW)).toBe("2m");
  expect(wakeLabel(later(3_600_000 + 1), NOW)).toBe("2h");
  expect(wakeLabel(later(DAY + 1), NOW)).toBe("2d");
  expect(wakeLabel(ago(1), NOW)).toBe("now");
});

test("snooze presets are soonest first and leave out a time today that has passed", () => {
  const morning = new Date(2026, 10, 10, 8, 0); // a Tuesday
  expect(snoozePresets(morning).map((p) => p.label)).toEqual(["In 1 hour", "In 3 hours", "This evening", "Tomorrow", "Next week"]);
  const night = new Date(2026, 10, 10, 19, 0);
  expect(snoozePresets(night).map((p) => p.label)).toEqual(["In 1 hour", "In 3 hours", "Tomorrow", "Next week"]);
  const monday = snoozePresets(morning).find((p) => p.label === "Next week")!;
  expect(new Date(monday.until).getDay()).toBe(1);
});

test("a custom snooze is a time ahead", () => {
  const now = new Date(2026, 10, 10, 8, 0);
  expect(customSnooze({ mode: "duration", amount: "2", unit: "hours" }, now)).toBe(new Date(2026, 10, 10, 10, 0).toISOString());
  expect(customSnooze({ mode: "duration", amount: "0", unit: "hours" }, now)).toBeNull();
  expect(customSnooze({ mode: "date", date: "2026-11-12", time: "09:30" }, now)).toBe(new Date(2026, 10, 12, 9, 30).toISOString());
  expect(customSnooze({ mode: "date", date: "2026-11-09", time: "09:30" }, now)).toBeNull();
  expect(customSnooze({ mode: "date", date: "2026-02-30", time: "09:30" }, now)).toBeNull();
});

test("a usage-limit pause can be snoozed while other failures still need attention", () => {
  const paused = t({ status: "failed", snoozed_until: later(DAY), usage_limit: { id: "limit", reset_at: later(DAY), auto_resume: false } });
  expect(sectionOf(paused, NOW, 7)).toBe("snoozed");
  expect(rowStatus(paused, NOW)?.label).toBe("Paused");
});
