import { expect, test } from "vitest";
import { insertDictation } from "./dictation";

test("dictated words go at the caret, spaced from the words either side", () => {
  expect(insertDictation("", 0, 0, "hello there")).toEqual({ text: "hello there", caret: 11 });
  expect(insertDictation("fix the bug", 3, 3, "in auth")).toEqual({ text: "fix in auth the bug", caret: 11 });
  expect(insertDictation("fix ", 4, 4, "it")).toEqual({ text: "fix it", caret: 6 });
  expect(insertDictation("say x please", 4, 5, "hi")).toEqual({ text: "say hi please", caret: 6 });
  expect(insertDictation("end.", 0, 0, "Start")).toEqual({ text: "Start end.", caret: 5 });
});
