import { expect, test } from "vitest";
import { addToDraft, codeContext, fence, fenceLanguage, removeFromDraft } from "./chat-context";
import { useUi } from "./store";

test("a fence is longer than any run of backticks in what it holds", () => {
  expect(fence("x", "ts")).toBe("```ts\nx\n```");
  expect(fence("a ```b``` c")).toBe("````\na ```b``` c\n````");
  expect(codeContext("src/a.ts", 3, 5, "x", "ts")).toBe("src/a.ts lines 3-5:\n```ts\nx\n```\n");
});

test("a file's lines are fenced in the language its name says", () => {
  expect(["src/a.ts", "Makefile", ".gitignore", "dir.v2/README.MD"].map(fenceLanguage)).toEqual(["ts", "text", "gitignore", "md"]);
});

test("context goes into a draft as its own paragraph, and comes out leaving no gap", () => {
  addToDraft("t1", "A\n");
  expect(useUi.getState().drafts.t1).toBe("A\n");
  addToDraft("t1", "B\n");
  expect(useUi.getState().drafts.t1).toBe("A\n\nB\n");
  useUi.getState().setDraft("t1", "Look at these");
  addToDraft("t1", "B\n");
  addToDraft("t1", "C\n");
  expect(useUi.getState().drafts.t1).toBe("Look at these\n\nB\n\nC\n");

  removeFromDraft("t1", "B\n");
  expect(useUi.getState().drafts.t1).toBe("Look at these\n\nC\n");
  removeFromDraft("t1", "C\n");
  expect(useUi.getState().drafts.t1).toBe("Look at these");
  removeFromDraft("t1", "gone");
  expect(useUi.getState().drafts.t1).toBe("Look at these");
});
