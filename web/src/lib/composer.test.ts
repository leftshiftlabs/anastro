import { describe, expect, test } from "vitest";
import { caretOnEdge, historyEntries, stepHistory } from "./composer";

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
