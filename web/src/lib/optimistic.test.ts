import { expect, test } from "vitest";
import { sent, unacknowledged, withSent } from "./optimistic";
import type { Row } from "./turns";

const user = (entry: number, text: string): Row => ({ kind: "user", id: `user-${entry}`, entry, text, images: [], files: [] });

test("a message sent shows at once with what it attached, a steer waiting to be read", () => {
  const s = sent("r1", 4, {
    text: "look",
    steer: true,
    attachments: [
      { name: "a.png", media_type: "image/png", data: "AA" },
      { name: "notes.md", media_type: "text/markdown", data: "aMOpbGxvCg==" },
    ],
  });
  expect(s.row).toMatchObject({ text: "look", images: ["data:image/png;base64,AA"], files: [{ name: "notes.md", text: "héllo\n" }], pending: true, steer: "steer" });
  const rows = withSent([user(4, "go")], [s]);
  expect(rows.map((r) => r.id)).toEqual(["user-4", "sent-r1"]);
  expect(rows[1]).toMatchObject({ groupedWithPrevious: true });
});

test("a message leaves once the log has it: one of yours after it was sent, saying the same", () => {
  const s = sent("r1", 4, { text: "again", steer: false, attachments: [] });
  // An earlier message saying the same isn't it.
  expect(unacknowledged([user(2, "again")], [s])).toEqual([s]);
  expect(unacknowledged([user(2, "again"), user(5, "something else")], [s])).toEqual([s]);
  expect(unacknowledged([user(2, "again"), user(6, "again")], [s])).toEqual([]);
});
