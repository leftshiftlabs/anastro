// T3 Code's sidebar drag (MIT; see THIRD_PARTY_NOTICES.md): Sidebar.logic.ts's
// list items, drop targets and drop plans, and Sidebar.drag.ts's collision
// detection, for one sortable list of the sidebar's sections. A row dropped in
// another section changes it: pinned, unpinned, settled, un-settled or woken;
// moved among a folder's pins or active rows, it takes its place there.
import { closestCenter, type CollisionDetection } from "@dnd-kit/core";
import type { Thread } from "@/api/types";
import type { ThreadPatch } from "./thread-actions";
import type { Section } from "./thread-list";

export type Marker =
  | "pinned-header"
  | "pinned-divider"
  | "active-placeholder"
  | "snoozed-header"
  | "settled-header"
  | "settled-placeholder";

export type ListItem = { kind: "thread"; id: string; section: Section } | { kind: "marker"; marker: Marker; project?: string };

const MARKER = "sidebar-marker-";
/** A marker's ID: each open project folder has its own sections, the settled shelf is everyone's. */
export const markerId = (m: Marker, project?: string) => `${MARKER}${project ? `${project}:` : ""}${m}`;
export const itemId = (i: ListItem) => (i.kind === "thread" ? i.id : markerId(i.marker, i.project));

/** The sections a drop can change a thread to; snoozed only comes from snoozing it. */
export type DropSection = "pinned" | "active" | "settled";

/** Where a row lands: the section, the project folder it's in (null on the settled shelf), and that folder's pins and active rows then. */
export type DropTarget = { section: DropSection; project: string | null; pinnedOrder: string[]; activeOrder: string[] };

/** What a row says while dragged, the change a drop there makes (T3 Code's SidebarDropVerb). */
export type DropVerb = "pin" | "unpin" | "settle" | "unsettle" | "wake";

/** An open project folder's rows, and whether it shows its Snoozed shelf. */
export type Group = { project: string; rows: { thread: Thread; section: Section }[]; snoozed: boolean };

/** The list as the sidebar lays it out, markers between each folder's sections, the settled shelf last (T3 Code's sidebarListItems). */
export function listItems(groups: Group[], settled: Thread[]): ListItem[] {
  const out: ListItem[] = [];
  for (const g of groups) {
    const of = (s: Section): ListItem[] => g.rows.filter((r) => r.section === s).map((r) => ({ kind: "thread", id: r.thread.id, section: s }));
    const m = (marker: Marker): ListItem => ({ kind: "marker", marker, project: g.project });
    out.push(m("pinned-header"), ...of("pinned"), m("pinned-divider"), m("active-placeholder"), ...of("active"));
    if (g.snoozed) out.push(m("snoozed-header"), ...of("snoozed"));
  }
  out.push(
    { kind: "marker", marker: "settled-header" },
    { kind: "marker", marker: "settled-placeholder" },
    ...settled.map((t): ListItem => ({ kind: "thread", id: t.id, section: "settled" })),
  );
  return out;
}

function placeAt(items: readonly ListItem[], index: number): { section: Section; project: string | null } {
  let section: Section = "pinned";
  let project: string | null = null;
  for (const item of items.slice(0, index)) {
    if (item.kind !== "marker") continue;
    if (item.marker === "pinned-header") {
      section = "pinned";
      project = item.project ?? null;
    } else if (item.marker === "pinned-divider") section = "active";
    else if (item.marker === "snoozed-header") section = "snoozed";
    else if (item.marker === "settled-header") {
      section = "settled";
      project = null;
    }
  }
  return { section, project };
}

/** Where the dragged row lands with `over` under it, and its folder's rows then; null where it can't (T3 Code's resolveSidebarDropTarget). */
export function dropTarget(items: readonly ListItem[], activeId: string, overId: string): DropTarget | null {
  const from = items.findIndex((i) => itemId(i) === activeId);
  const to = items.findIndex((i) => itemId(i) === overId);
  if (from < 0 || to < 0 || items[from].kind !== "thread") return null;
  const moved = items.filter((_, i) => i !== from);
  // Over a folder's Pinned label from below, the row goes first among its pins rather than before the folder.
  const over = items[to];
  const at = over.kind === "marker" && over.marker === "pinned-header" && from > to ? to + 1 : to;
  moved.splice(at, 0, items[from]);
  const { section, project } = placeAt(moved, at);
  if (section === "snoozed") return null;
  // The rows after a folder's marker, up to the next one.
  const after = (marker: Marker): string[] => {
    const out: string[] = [];
    if (project === null) return out;
    const start = moved.findIndex((i) => i.kind === "marker" && i.marker === marker && i.project === project);
    for (const item of moved.slice(start + 1)) {
      if (item.kind === "marker") break;
      out.push(item.id);
    }
    return out;
  };
  return { section, project, pinnedOrder: after("pinned-header"), activeOrder: after("active-placeholder") };
}

export function dropVerb(from: Section, to: DropSection | null): DropVerb | null {
  if (to === null || to === from) return null;
  if (to === "pinned") return "pin";
  if (to === "settled") return "settle";
  if (from === "pinned") return "unpin";
  if (from === "settled") return "unsettle";
  if (from === "snoozed") return "wake";
  return null;
}

/**
 * What a drop changes: the dragged thread's patch, offered to undo, and the
 * other rows of the section it lands in renumbered around it. Null for nothing.
 */
export function planDrop(
  thread: Pick<Thread, "id" | "pinned">,
  from: Section,
  target: DropTarget,
  pins: readonly Pick<Thread, "id" | "pinned" | "pin_order">[],
  actives: readonly Pick<Thread, "id" | "active_order">[],
): { patch: ThreadPatch | null; renumber: { id: string; patch: ThreadPatch }[] } | null {
  const wake: ThreadPatch = from === "snoozed" ? { snoozed_until: null } : from === "settled" ? { settled: false } : {};
  if (target.section === "settled") {
    return from === "settled" ? null : { patch: { settled: true, ...(thread.pinned ? { pinned: false } : {}) }, renumber: [] };
  }
  const pinning = target.section === "pinned";
  const order = pinning ? target.pinnedOrder : target.activeOrder;
  const current = (pinning ? pins : actives).map((p) => p.id);
  if (from === target.section && order.length === current.length && order.every((id, i) => id === current[i])) return null;
  const into: ThreadPatch = !pinning && from === "pinned" ? { pinned: false } : wake;
  const pinsById = new Map(pins.map((p) => [p.id, p]));
  const activesById = new Map(actives.map((p) => [p.id, p]));
  const placed = (id: string, i: number) => {
    if (!pinning) {
      const a = activesById.get(id);
      return !a || a.active_order === i;
    }
    const p = pinsById.get(id);
    return !p || (p.pinned && p.pin_order === i);
  };
  const renumber: { id: string; patch: ThreadPatch }[] = [];
  let patch: ThreadPatch | null = null;
  for (const [i, id] of order.entries()) {
    const at: ThreadPatch = pinning ? { pinned: true, pin_order: i } : { active_order: i };
    if (id === thread.id && from !== target.section) patch = { ...at, ...into };
    else if (!placed(id, i)) renumber.push({ id, patch: at });
  }
  return { patch, renumber };
}

/**
 * closestCenter, keeping the dragged row in place over a slot no drop can use
 * (T3 Code's createSidebarCollisionDetection, without its boundary hysteresis).
 */
export function collisionDetection(valid: (overId: string) => boolean): CollisionDetection {
  const seen = new Map<string, boolean>();
  return (args) => {
    const collisions = closestCenter(args);
    const nearest = collisions[0];
    if (!nearest || nearest.id === args.active.id) return collisions;
    const id = String(nearest.id);
    const ok = seen.get(id) ?? valid(id);
    seen.set(id, ok);
    return ok ? collisions : collisions.filter((c) => c.id === args.active.id);
  };
}
