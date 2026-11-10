import { expect, test } from "vitest";
import { filePreviewDelimiter, parseDelimitedPreview } from "./delimited";

test("CSV and TSV by name", () => {
  expect([filePreviewDelimiter("a.CSV"), filePreviewDelimiter("b.tsv"), filePreviewDelimiter("c.txt")]).toEqual([",", "\t", null]);
});

test("rows and cells, with quotes, doubled quotes and CRLF", () => {
  expect(parseDelimitedPreview('﻿name,note\r\n"Ann","said ""hi"", twice"\nBob,\n', ",")).toEqual({
    rows: [
      ["name", "note"],
      ["Ann", 'said "hi", twice'],
      ["Bob", ""],
    ],
    truncated: false,
  });
  expect(parseDelimitedPreview("a\tb\n1\t2", "\t").rows).toEqual([
    ["a", "b"],
    ["1", "2"],
  ]);
});

test("at most 100 rows and 30 columns", () => {
  const wide = parseDelimitedPreview(Array.from({ length: 40 }, (_, i) => i).join(","), ",");
  expect([wide.rows[0].length, wide.truncated]).toEqual([30, true]);
  const long = parseDelimitedPreview(Array.from({ length: 150 }, (_, i) => i).join("\n"), ",");
  expect([long.rows.length, long.truncated]).toEqual([100, true]);
});
