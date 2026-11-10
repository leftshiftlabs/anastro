import { expect, test } from "vitest";
import { dropPosition } from "./queued-messages";

test("a drop says where the message goes, or nothing when it stays put", () => {
  // Dropped just above or below itself: no move.
  expect(dropPosition(1, 1)).toBeNull();
  expect(dropPosition(1, 2)).toBeNull();
  // Up: the place it was dropped at; down: one less, as it leaves its own place.
  expect(dropPosition(2, 0)).toBe(0);
  expect(dropPosition(0, 3)).toBe(2);
});
