import { expect, test } from "vitest";
import { type Capabilities, hasTraits, shownEffort, traitsLabel } from "./traits";

const caps = (over: Partial<Capabilities> = {}): Capabilities => ({
  context_window: null,
  efforts: ["low", "medium", "high"],
  default_effort: "medium",
  thinking_toggle: false,
  fast: false,
  ...over,
});

test("shows the chosen effort when the model takes it, else its default", () => {
  expect(shownEffort(caps(), "high")).toBe("high");
  expect(shownEffort(caps(), "max")).toBe("medium");
  expect(shownEffort(caps({ efforts: [] }), "high")).toBeNull();
});

test("labels the trigger as T3 Code does", () => {
  expect(traitsLabel(caps(), { effort: null, fast: false })).toBe("Medium");
  expect(traitsLabel(caps({ fast: true }), { effort: "high", fast: true })).toBe("High Fast");
  expect(traitsLabel(caps({ efforts: [], fast: true }), { effort: null, fast: false })).toBe("Normal");
  expect(traitsLabel(caps({ efforts: ["off", "medium"], default_effort: null, thinking_toggle: true }), { effort: "off", fast: false })).toBe(
    "Thinking Off",
  );
});

test("offers nothing for a model without choices", () => {
  expect(hasTraits(undefined)).toBe(false);
  expect(hasTraits(caps({ efforts: [] }))).toBe(false);
  expect(hasTraits(caps({ efforts: [], fast: true }))).toBe(true);
});
