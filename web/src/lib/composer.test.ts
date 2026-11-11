import { describe, expect, test } from "vitest";
import {
  caretOnEdge,
  enterAction,
  historyEntries,
  isPasteAsText,
  listContinuation,
  listIndent,
  MAX_PROMPT_CHARS,
  PASTE_AS_FILE_BYTES,
  pasteAsFile,
  pastedTextName,
  promptLengthError,
  stepHistory,
  type TextEdit,
  timelinePageKey,
} from "./composer";

describe("prompt history", () => {
  test("keeps your prompts trimmed, without empty ones or repeats in a row", () => {
    expect(historyEntries([" one ", "", "two", "two", "one"])).toEqual(["one", "two", "one"]);
  });

  test("↑ walks back from an empty composer, ↓ forward and out to it again", () => {
    const entries = ["one", "two", "three"];
    let step = stepHistory({ direction: "backward", entries, position: null, current: "" });
    expect(step).toEqual({ position: { index: 2, recalled: "three" }, prompt: "three" });
    step = stepHistory({ direction: "backward", entries, position: step!.position, current: "three" });
    expect(step?.prompt).toBe("two");
    step = stepHistory({ direction: "backward", entries, position: step!.position, current: "two" });
    expect(step?.prompt).toBe("one");
    expect(stepHistory({ direction: "backward", entries, position: step!.position, current: "one" })).toBeNull();
    step = stepHistory({ direction: "forward", entries, position: step!.position, current: "one" });
    expect(step?.prompt).toBe("two");
    step = stepHistory({ direction: "forward", entries, position: { index: 2, recalled: "three" }, current: "three" });
    expect(step).toEqual({ position: null, prompt: "" });
  });

  test("leaves your own text alone", () => {
    const entries = ["one"];
    expect(stepHistory({ direction: "backward", entries, position: null, current: "draft" })).toBeNull();
    expect(stepHistory({ direction: "forward", entries, position: null, current: "" })).toBeNull();
    // An edited recall is yours now.
    expect(stepHistory({ direction: "backward", entries, position: { index: 0, recalled: "one" }, current: "one!" })).toBeNull();
  });

  test("the caret is on an edge on the first or last line, with nothing selected", () => {
    expect(caretOnEdge("ab\ncd", 1, 1, "start")).toBe(true);
    expect(caretOnEdge("ab\ncd", 4, 4, "start")).toBe(false);
    expect(caretOnEdge("ab\ncd", 4, 4, "end")).toBe(true);
    expect(caretOnEdge("ab\ncd", 1, 1, "end")).toBe(false);
    expect(caretOnEdge("abcd", 0, 2, "start")).toBe(false);
  });
});

test("a prompt over the limit says by how much", () => {
  expect(promptLengthError("x".repeat(MAX_PROMPT_CHARS))).toBeNull();
  expect(promptLengthError(` ${"x".repeat(MAX_PROMPT_CHARS)} `)).toBeNull();
  expect(promptLengthError("x".repeat(MAX_PROMPT_CHARS + 1))).toBe(
    "Prompt is 1 character over the 120,000-character limit. Shorten or split it before sending.",
  );
  expect(promptLengthError("x".repeat(MAX_PROMPT_CHARS + 1500))).toMatch(/^Prompt is 1,500 characters over/);
});

describe("pastes", () => {
  test("32 KiB or more, counted in UTF-8, goes in as a file", () => {
    expect(pasteAsFile("x".repeat(PASTE_AS_FILE_BYTES - 1))).toBe(false);
    expect(pasteAsFile("x".repeat(PASTE_AS_FILE_BYTES))).toBe(true);
    expect(pasteAsFile("é".repeat(PASTE_AS_FILE_BYTES / 2))).toBe(true);
  });

  test("names a pasted file after the ones the draft has", () => {
    expect(pastedTextName([])).toBe("pasted-text.txt");
    expect(pastedTextName(["Pasted-Text.txt", "pasted-text-2.txt"])).toBe("pasted-text-3.txt");
  });

  test("⌘⇧V pastes as text on a Mac, Ctrl+Shift+V elsewhere", () => {
    const key = { key: "V", shiftKey: true, altKey: false, metaKey: false, ctrlKey: false };
    expect(isPasteAsText({ ...key, metaKey: true }, true)).toBe(true);
    expect(isPasteAsText({ ...key, ctrlKey: true }, true)).toBe(false);
    expect(isPasteAsText({ ...key, ctrlKey: true }, false)).toBe(true);
    expect(isPasteAsText({ ...key, shiftKey: false, ctrlKey: true }, false)).toBe(false);
  });
});

test("PageUp and PageDown scroll the timeline once the composer can't scroll that way", () => {
  const key = (k: string, mods = {}) => ({ key: k, altKey: false, ctrlKey: false, metaKey: false, shiftKey: false, isComposing: false, ...mods });
  const fits = { scrollTop: 0, scrollHeight: 100, clientHeight: 100 };
  expect(timelinePageKey(key("PageUp"), fits)).toBe("PageUp");
  expect(timelinePageKey(key("PageDown"), fits)).toBe("PageDown");
  expect(timelinePageKey(key("PageUp", { shiftKey: true }), fits)).toBeNull();
  expect(timelinePageKey(key("ArrowUp"), fits)).toBeNull();
  const middle = { scrollTop: 50, scrollHeight: 300, clientHeight: 100 };
  expect(timelinePageKey(key("PageUp"), middle)).toBeNull();
  expect(timelinePageKey(key("PageDown"), middle)).toBeNull();
  expect(timelinePageKey(key("PageDown"), { ...middle, scrollTop: 200 })).toBe("PageDown");
});

describe("lists", () => {
  const apply = (value: string, e: TextEdit | null) => e && value.slice(0, e.start) + e.replacement + value.slice(e.end);

  test("a new line in an item starts the next", () => {
    expect(apply("- one", listContinuation("- one", 5))).toBe("- one\n- ");
    expect(apply("  * one", listContinuation("  * one", 7))).toBe("  * one\n  * ");
    expect(apply("- [x] done", listContinuation("- [x] done", 10))).toBe("- [x] done\n- [ ] ");
    expect(apply("9. nine", listContinuation("9. nine", 7))).toBe("9. nine\n10. ");
    expect(apply("09) nine", listContinuation("09) nine", 8))).toBe("09) nine\n10) ");
  });

  test("an empty item ends the list", () => {
    expect(apply("- one\n- ", listContinuation("- one\n- ", 8))).toBe("- one\n");
  });

  test("outside a list, or before the marker, it's a plain new line", () => {
    expect(listContinuation("plain", 5)).toBeNull();
    expect(listContinuation("- one", 1)).toBeNull();
    expect(listContinuation("-not a list", 11)).toBeNull();
  });

  test("Tab indents an item", () => {
    expect(apply("a\n- two", listIndent("a\n- two", 7, 7))).toBe("a\n  - two");
    expect(listIndent("plain", 2, 2)).toBeNull();
    expect(listIndent("- one", 0, 3)).toBeNull();
  });
});

describe("enterAction", () => {
  const key = (k: Partial<KeyboardEvent> = {}) => ({ key: "Enter", shiftKey: false, altKey: false, metaKey: false, ctrlKey: false, isComposing: false, ...k });
  test("Enter sends; Shift+Enter, composing or other keys don't", () => {
    expect(enterAction(key(), { sendKey: "enter", prompt: "hi" })).toBe("send");
    expect(enterAction(key({ shiftKey: true }), { sendKey: "enter", prompt: "hi" })).toBeNull();
    expect(enterAction(key({ isComposing: true }), { sendKey: "enter", prompt: "hi" })).toBeNull();
    expect(enterAction(key({ key: "a" }), { sendKey: "enter", prompt: "hi" })).toBeNull();
  });
  test("the send shortcut can ask for ⌘ always, or once the prompt has several lines", () => {
    expect(enterAction(key(), { sendKey: "mod-enter", prompt: "hi" })).toBeNull();
    expect(enterAction(key({ metaKey: true }), { sendKey: "mod-enter", prompt: "hi" })).toBe("send");
    expect(enterAction(key(), { sendKey: "mod-enter-multiline", prompt: "hi" })).toBe("send");
    expect(enterAction(key(), { sendKey: "mod-enter-multiline", prompt: "a\nb" })).toBeNull();
    expect(enterAction(key({ ctrlKey: true }), { sendKey: "mod-enter-multiline", prompt: "a\nb" })).toBe("send");
  });
  test("while it works, ⌘Enter is the other follow-up and ⌥Enter interrupts", () => {
    expect(enterAction(key({ metaKey: true }), { sendKey: "enter", prompt: "x", running: true })).toBe("alternate");
    expect(enterAction(key({ altKey: true }), { sendKey: "enter", prompt: "x", running: true })).toBe("interrupt");
  });
  test("⌘⌥Enter sends and starts a new thread; on a new thread's draft, it and ⌘Enter start it in the background", () => {
    expect(enterAction(key({ metaKey: true, altKey: true }), { sendKey: "enter", prompt: "x" })).toBe("send-and-new");
    expect(enterAction(key({ metaKey: true, altKey: true }), { sendKey: "enter", prompt: "x", draft: true })).toBe("background");
    expect(enterAction(key({ metaKey: true }), { sendKey: "enter", prompt: "x", draft: true })).toBe("background");
    // Where ⌘Enter is what sends, it sends.
    expect(enterAction(key({ metaKey: true }), { sendKey: "mod-enter", prompt: "x", draft: true })).toBe("send");
  });
});
