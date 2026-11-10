import { expect, test } from "vitest";
import { findOccurrences, findRanges, formatFindCount, stepFindIndex } from "./find";

test("finds a phrase ignoring case, without overlaps", () => {
  expect(findOccurrences("Auth test, AUTH again", "auth")).toEqual([0, 11]);
  expect(findOccurrences("aaaa", "aa")).toEqual([0, 2]);
  expect(findOccurrences("", "a")).toEqual([]);
});

test("steps through matches wrapping around, and counts them as T3 Code does", () => {
  expect(stepFindIndex(0, 3, -1)).toBe(2);
  expect(stepFindIndex(2, 3, 1)).toBe(0);
  expect(stepFindIndex(5, 0, 1)).toBe(0);
  expect(formatFindCount(1, 3)).toBe("2/3");
  expect(formatFindCount(9, 3)).toBe("3/3");
  expect(formatFindCount(0, 0)).toBe("0/0");
});

test("ranges cover phrases split across inline tags, not across blocks or skipped parts", () => {
  const el = document.createElement("div");
  el.innerHTML = `
    <div data-find-text><p>run <code>pnpm</code> test</p><p>pnpm</p></div>
    <div data-find-text><div data-find-ignore>pnpm</div><button>pnpm</button>pnpm</div>
    <div>pnpm outside</div>`;
  expect(findRanges(el, "run pnpm test").map((r) => r.toString())).toEqual(["run pnpm test"]);
  expect(findRanges(el, "pnpm")).toHaveLength(3);
  expect(findRanges(el, "test pnpm")).toHaveLength(0);
});
