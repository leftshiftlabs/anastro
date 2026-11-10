import { expect, test } from "vitest";
import { filterGroups, type PaletteItem, rootGroups } from "./command-palette";

const item = (value: string, searchTerms: string[], recency?: number): PaletteItem => ({
  kind: "action",
  value,
  title: value,
  searchTerms,
  recency,
  run: () => {},
});

const actions = [item("new", ["new thread", "chat"]), item("settings", ["open settings", "preferences"])];
const recent = [item("t1", ["Fix flaky auth test"], 1)];
const projects = [item("p1", ["api-server"])];
const threads = [item("t1", ["Fix flaky auth test", "api-server"], 1), item("t2", ["Auth docs", "api-server"], 2)];

const values = (q: string) =>
  filterGroups({ groups: rootGroups(actions, recent), query: q, inSubmenu: false, projects, threads }).map((g) => [
    g.label,
    g.items.map((i) => i.value),
  ]);

test("an empty query lists the actions and recent threads", () => {
  expect(values("")).toEqual([
    ["Actions", ["new", "settings"]],
    ["Recent Threads", ["t1"]],
  ]);
});

test("a query searches actions, projects and every thread, best and newest first", () => {
  expect(values("auth")).toEqual([["Threads", ["t2", "t1"]]]);
  expect(values("api")).toEqual([
    ["Projects", ["p1"]],
    ["Threads", ["t2", "t1"]],
  ]);
  expect(values("settings")).toEqual([["Actions", ["settings"]]]);
  expect(values("nothing like it")).toEqual([]);
});

test("> searches the actions alone", () => {
  expect(values(">")).toEqual([["Actions", ["new", "settings"]]]);
  expect(values(">thread")).toEqual([["Actions", ["new"]]]);
});
