import { describe, expect, it } from "vitest";
import type { BoardDetail, Card, Thread } from "@/api/types";
import { cardStatus, dropPlace, lanes, moveCard, stepLabel } from "./board";

const column = (id: string, position: number, cards = 0) => ({ id, name: id, position, cards });

const card = (id: string, col: string, position: number, extra: Partial<Card> = {}): Card => ({
  id,
  column: col,
  position,
  title: id,
  description: "",
  pull_requests: [],
  created_at: "2026-11-16T00:00:00Z",
  updated_at: "2026-11-16T00:00:00Z",
  ...extra,
});

const board = (): BoardDetail => ({
  board: {
    id: "b",
    project: "p",
    name: "Work",
    columns: [column("todo", 0, 3), column("doing", 1, 1), column("done", 2, 0)],
    created_at: "2026-11-16T00:00:00Z",
    updated_at: "2026-11-16T00:00:00Z",
  },
  cards: [card("a", "todo", 0), card("b", "todo", 1), card("c", "todo", 2), card("d", "doing", 0, { step: "running" })],
});

const titles = (d: BoardDetail) => lanes(d).map((l) => [l.column.id, l.cards.map((c) => c.id)]);

describe("moveCard", () => {
  it("moves between columns, renumbering both and dropping the step", () => {
    const d = moveCard(board(), "d", "todo", 1);
    expect(titles(d)).toEqual([
      ["todo", ["a", "d", "b", "c"]],
      ["doing", []],
      ["done", []],
    ]);
    expect(d.cards.find((c) => c.id === "d")!.step).toBeUndefined();
    expect(d.board.columns.map((c) => c.cards)).toEqual([4, 0, 0]);
    expect(lanes(d)[0].cards.map((c) => c.position)).toEqual([0, 1, 2, 3]);
  });

  it("reorders within a column and keeps its step", () => {
    const d = moveCard(moveCard(board(), "d", "doing", 0), "a", "todo", 2);
    expect(titles(d)[0]).toEqual(["todo", ["b", "c", "a"]]);
    expect(d.cards.find((c) => c.id === "d")!.step).toBe("running");
  });

  it("goes to the end without a place, and ignores unknown cards and columns", () => {
    expect(titles(moveCard(board(), "a", "done"))[2]).toEqual(["done", ["a"]]);
    const b = board();
    expect(moveCard(b, "zz", "done")).toBe(b);
    expect(moveCard(b, "a", "nowhere")).toBe(b);
  });
});

describe("dropPlace", () => {
  it("puts a card on a column at its end", () => {
    expect(dropPlace(board(), "a", "doing")).toEqual({ column: "doing", position: 1 });
    expect(dropPlace(board(), "a", "todo")).toEqual({ column: "todo", position: 2 });
  });

  it("lands before the card it's over, or after it moving down its own column", () => {
    expect(dropPlace(board(), "c", "a")).toEqual({ column: "todo", position: 0 });
    expect(dropPlace(board(), "a", "c")).toEqual({ column: "todo", position: 2 });
    expect(dropPlace(board(), "a", "d")).toEqual({ column: "doing", position: 0 });
    expect(dropPlace(board(), "a", "nothing")).toBeNull();
  });
});

describe("cardStatus and stepLabel", () => {
  it("says Draft without a thread and the row's label with one", () => {
    expect(cardStatus(card("a", "todo", 0), 0)?.label).toBe("Draft");
    const thread = { status: "running", unread: false } as Thread;
    expect(cardStatus(card("a", "todo", 0, { thread }), 0)?.label).toBe("Working");
  });

  it("names a running step for its column", () => {
    const plan = { ...column("plan", 0), name: "Plan" };
    expect(stepLabel(card("a", "plan", 0, { step: "running" }), plan)).toBe("Planning…");
    expect(stepLabel(card("a", "plan", 0, { step: "sent" }), { ...plan, name: "QA" })).toBe("QA…");
    expect(stepLabel(card("a", "plan", 0), plan)).toBeNull();
  });
});
