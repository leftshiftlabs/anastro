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

test("a steer keeps the place it was sent at while the agent works on, after the rows the timeline had then", () => {
  const text = (id: string, entry: number): Row => ({ kind: "text", id, entry, text: "…", streaming: entry === Number.MAX_SAFE_INTEGER });
  const before = [user(4, "go"), text("text-at1", Number.MAX_SAFE_INTEGER)];
  const s = sent("r1", 4, { text: "also lint", steer: true, attachments: [], seen: before });
  // The answer streaming then is logged; another starts after it.
  const later = [user(4, "go"), text("text-at1", 5), text("text-at2", Number.MAX_SAFE_INTEGER)];
  expect(withSent(later, [s]).map((r) => r.id)).toEqual(["user-4", "text-at1", "sent-r1", "text-at2"]);
  // A page of older rows loaded above doesn't move it.
  expect(withSent([user(1, "old"), ...later], [s]).map((r) => r.id)).toEqual(["user-1", "user-4", "text-at1", "sent-r1", "text-at2"]);
  // Without what it saw, at the end.
  expect(withSent(later, [sent("r2", 4, { text: "x", steer: true, attachments: [] })]).at(-1)?.id).toBe("sent-r2");
});

