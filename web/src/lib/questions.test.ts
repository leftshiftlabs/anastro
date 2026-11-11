import { expect, test } from "vitest";
import { answersFor, resolve, toggle, writeCustom } from "./questions";

const one = { multi_select: false, options: [{ label: "Postgres" }, { label: "SQLite" }] };
const many = { multi_select: true, options: [{ label: "Search" }, { label: "Export" }] };

test("a question that takes one answer takes the last option picked, or your own instead", () => {
  let d = toggle(one, undefined, "Postgres");
  d = toggle(one, d, "SQLite");
  expect(resolve(one, d)).toEqual(["SQLite"]);
  d = writeCustom(one, d, "  DuckDB ");
  expect(d.selected).toEqual([]);
  expect(resolve(one, d)).toEqual(["DuckDB"]);
  // Picking again drops what you wrote.
  expect(resolve(one, toggle(one, d, "Postgres"))).toEqual(["Postgres"]);
  expect(resolve(one, writeCustom(one, undefined, "   "))).toBeNull();
});

test("one that takes several keeps the options in their order, then your own", () => {
  let d = toggle(many, undefined, "Export");
  d = toggle(many, d, "Search");
  d = writeCustom(many, d, "Sharing");
  expect(resolve(many, d)).toEqual(["Search", "Export", "Sharing"]);
  expect(resolve(many, toggle(many, toggle(many, undefined, "Search"), "Search"))).toBeNull();
});

test("answers come together once each question has one", () => {
  expect(answersFor([one, many], { 0: toggle(one, undefined, "SQLite") })).toBeNull();
  expect(answersFor([one, many], { 0: toggle(one, undefined, "SQLite"), 1: writeCustom(many, undefined, "None") })).toEqual([
    ["SQLite"],
    ["None"],
  ]);
});
