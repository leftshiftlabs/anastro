import { expect, test } from "vitest";
import { formatDuration, fullStamp, setClock, slug, stamp } from "./format";

const clock = (d: Date) => d.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });

test("a stamp says the time, and the day once it isn't today", () => {
  const now = new Date(2026, 10, 10, 16, 0).getTime();
  const today = new Date(2026, 10, 10, 9, 5);
  const yesterday = new Date(2026, 10, 9, 9, 5);
  const earlier = new Date(2026, 10, 3, 9, 5);
  const lastYear = new Date(2025, 10, 3, 9, 5);
  expect(stamp(today.getTime(), now)).toBe(clock(today));
  expect(stamp(yesterday.getTime(), now)).toBe(`yesterday at ${clock(yesterday)}`);
  expect(stamp(earlier.getTime(), now)).toBe(`${earlier.toLocaleDateString(undefined, { month: "numeric", day: "numeric" })} ${clock(earlier)}`);
  expect(stamp(lastYear.getTime(), now)).toContain("2025");
});

test("the full stamp spells out the date", () => {
  const at = (day: number) => new Date(2026, 10, day, 9, 5);
  expect(fullStamp(at(3).getTime())).toBe(`${clock(at(3))}, 3rd November 2026`);
  expect(fullStamp(at(1).getTime())).toMatch(/, 1st November 2026$/);
  expect(fullStamp(at(12).getTime())).toMatch(/, 12th November 2026$/);
  expect(fullStamp(at(22).getTime())).toMatch(/, 22nd November 2026$/);
});

test("a duration reads as T3 Code says it", () => {
  expect(formatDuration(850)).toBe("850ms");
  expect(formatDuration(4_240)).toBe("4.2s");
  expect(formatDuration(12_400)).toBe("12s");
  expect(formatDuration(62_000)).toBe("1m 2s");
  expect(formatDuration(3_725_000)).toBe("1h 2m 5s");
});

test("stamps read on the clock Settings say", () => {
  const t = new Date(2026, 10, 10, 15, 5).getTime();
  try {
    setClock("24-hour");
    expect(stamp(t, t)).toBe("15:05");
    setClock("12-hour");
    expect(stamp(t, t)).toMatch(/^3:05\s?PM$/i);
  } finally {
    setClock("locale");
  }
});

test("a slug is the name as the API takes it", () => {
  expect(slug("My Project")).toBe("my-project");
  expect(slug("  Café  Déjà_vu!! ")).toBe("cafe-deja-vu");
  expect(slug("already-fine-2")).toBe("already-fine-2");
  expect(slug("---")).toBe("");
  expect(slug(`${"a".repeat(39)} b`)).toBe("a".repeat(39));
});
