// A board's columns and cards as the page lays them out (docs/boards.md §6),
// and the optimistic move a drag or Move to makes before the API answers.
import type { BoardColumn, BoardDetail, Card, CardReview } from "@/api/types";
import { type RowStatus, rowStatus } from "./thread-list";

/** Explicit events replace the legacy prompt-on-entry behavior. */
export function startsOnEntry(column: BoardColumn | undefined): boolean {
  if (!column) return false;
  return column.events ? (column.events.on_enter ?? []).some((a) => a.type === "auto_start_agent" || a.type === "queue_run") : !!column.step;
}

/** Each column with its cards, in order. */
export function lanes(d: BoardDetail): { column: BoardColumn; cards: Card[] }[] {
  return [...d.board.columns]
    .sort((a, b) => a.position - b.position)
    .map((column) => ({
      column,
      cards: d.cards.filter((c) => c.column === column.id).sort((a, b) => a.position - b.position),
    }));
}

/** The board with `card` moved to `column` at `position` (the end without one), as the API will have it. */
export function moveCard(d: BoardDetail, card: string, column: string, position?: number): BoardDetail {
  const moving = d.cards.find((c) => c.id === card);
  if (!moving || !d.board.columns.some((c) => c.id === column)) return d;
  const from = moving.column;
  const target = d.cards.filter((c) => c.column === column && c.id !== card).sort((a, b) => a.position - b.position);
  const at = position === undefined ? target.length : Math.max(0, Math.min(position, target.length));
  // A move into another column drops the step the card had; its new column's starts on the server.
  const moved: Card = { ...moving, column, step: from === column ? moving.step : undefined };
  target.splice(at, 0, moved);
  const placed = new Map(target.map((c, i) => [c.id, { ...c, position: i }]));
  const left = d.cards
    .filter((c) => c.column === from && c.id !== card && from !== column)
    .sort((a, b) => a.position - b.position)
    .map((c, i) => ({ ...c, position: i }));
  for (const c of left) placed.set(c.id, c);
  const counts = new Map<string, number>();
  const cards = d.cards.map((c) => placed.get(c.id) ?? c);
  for (const c of cards) counts.set(c.column, (counts.get(c.column) ?? 0) + 1);
  return {
    board: { ...d.board, columns: d.board.columns.map((c) => ({ ...c, cards: counts.get(c.id) ?? 0 })) },
    cards,
  };
}

/** Where a drop over `over` (a card or a column) puts the dragged card: its column and place there. */
export function dropPlace(d: BoardDetail, dragged: string, over: string): { column: string; position: number } | null {
  if (d.board.columns.some((c) => c.id === over)) {
    const n = d.cards.filter((c) => c.column === over && c.id !== dragged).length;
    return { column: over, position: n };
  }
  const target = d.cards.find((c) => c.id === over);
  if (!target) return null;
  const moving = d.cards.find((c) => c.id === dragged);
  const siblings = d.cards.filter((c) => c.column === target.column && c.id !== dragged).sort((a, b) => a.position - b.position);
  const at = siblings.findIndex((c) => c.id === over);
  // Down the same column, it lands after the card it's over; otherwise before.
  const after = moving && moving.column === target.column && moving.position < target.position;
  return { column: target.column, position: at + (after ? 1 : 0) };
}

export type CardStatus = RowStatus | { label: "Draft"; tone: string } | null;

/** What a card says of itself: its thread's row label, or Draft. */
export function cardStatus(c: Card, now: number): CardStatus {
  if (!c.thread) return { label: "Draft", tone: "text-muted-foreground" };
  return rowStatus(c.thread, now);
}

/** A running step, named for its column: `Planning…` for Plan, else `<Column>…`. */
export function stepLabel(c: Card, column: BoardColumn | undefined): string | null {
  if (!c.step || !column) return null;
  if (c.step === "done") return `${column.name} done`;
  const name = column.name;
  const verb: Record<string, string> = { plan: "Planning", build: "Building", review: "Reviewing", test: "Testing", implement: "Implementing" };
  return `${verb[name.toLowerCase()] ?? name}…`;
}

/** Where a card's gate stands: `Agent reviewing`, `Review 1/2`, `Approved` or `Changes requested`. */
export function reviewLabel(r: CardReview): string {
  switch (r.state) {
    case "agent":
      return "Agent reviewing";
    case "pending":
      return `Review ${r.approvals}/${r.required}`;
    case "approved":
      return r.forced_by ? `Forced by ${r.forced_by}` : "Approved";
    case "changes_requested":
      return "Changes requested";
  }
}
