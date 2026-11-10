// Machine shells that outlive the panel's Terminal tab, as T3 Code's
// PersistentThreadTerminals keep a thread's terminals (MIT; see
// THIRD_PARTY_NOTICES.md): switching tabs or hiding the panel keeps the
// shell and its scrollback; leaving the thread, or the machine leaving it, ends it.
// A machine can have several on a thread, each its own shell.
import { create } from "zustand";
import { useUi } from "./store";

export type TerminalSession = { dispose(): void };

/** Terminals shown together (T3 Code's terminal groups): one, or up to four split side by side or stacked. */
export type TerminalGroup = { id: string; terminals: string[]; split?: "vertical" };

/** A machine's terminals on a thread, in groups, and the one you're in. */
export type TerminalLayout = { groups: TerminalGroup[]; active: string };

export const MAX_TERMINALS_PER_GROUP = 4;

const FIRST: TerminalLayout = { groups: [{ id: "group-term-1", terminals: ["term-1"] }], active: "term-1" };

/** The layouts, by `thread/machine`; one not here is a single terminal, as when first shown. */
export const useTerminals = create<{ layouts: Record<string, TerminalLayout> }>(() => ({ layouts: {} }));

const sessions = new Map<string, { thread: string; machine: string; session: TerminalSession }>();

const machineKey = (thread: string | undefined, machine: string) => `${thread ?? ""}/${machine}`;

export const terminalIds = (layout: TerminalLayout) => layout.groups.flatMap((g) => g.terminals);

/** T3 Code's: "Terminal 2" for `term-2`. */
export function terminalLabel(id: string): string {
  const n = /^term-(\d+)$/.exec(id)?.[1];
  return n ? `Terminal ${n}` : id;
}

/** The lowest `term-N` not taken (T3 Code's nextTerminalId). */
export function nextTerminalId(taken: readonly string[]): string {
  let n = 1;
  while (taken.includes(`term-${n}`)) n += 1;
  return `term-${n}`;
}

export function terminalLayout(thread: string | undefined, machine: string): TerminalLayout {
  return useTerminals.getState().layouts[machineKey(thread, machine)] ?? FIRST;
}

export function useTerminalLayout(thread: string | undefined, machine: string): TerminalLayout {
  return useTerminals((s) => s.layouts[machineKey(thread, machine)] ?? FIRST);
}

function setLayout(thread: string | undefined, machine: string, fn: (l: TerminalLayout) => TerminalLayout) {
  const key = machineKey(thread, machine);
  useTerminals.setState((s) => ({ layouts: { ...s.layouts, [key]: fn(s.layouts[key] ?? FIRST) } }));
}

/** Another terminal on the machine, in a group of its own, shown. */
export function newTerminal(thread: string | undefined, machine: string): string {
  const id = nextTerminalId(terminalIds(terminalLayout(thread, machine)));
  setLayout(thread, machine, (l) => ({ groups: [...l.groups, { id: groupId(l, id), terminals: [id] }], active: id }));
  return id;
}

/** `group-<terminal>`, made unique as T3 Code's are: a group keeps its id when its first terminal goes. */
function groupId(layout: TerminalLayout, terminal: string): string {
  const taken = new Set(layout.groups.map((g) => g.id));
  let id = `group-${terminal}`;
  for (let n = 2; taken.has(id); n++) id = `group-${terminal}-${n}`;
  return id;
}

/**
 * Another terminal beside the one you're in, in its group, which then shows
 * them side by side or (`vertical`) stacked; none past four in a group.
 */
export function splitTerminal(thread: string | undefined, machine: string, direction: "horizontal" | "vertical" = "horizontal"): string | undefined {
  const layout = terminalLayout(thread, machine);
  const group = layout.groups.find((g) => g.terminals.includes(layout.active));
  if (!group) return newTerminal(thread, machine);
  if (group.terminals.length >= MAX_TERMINALS_PER_GROUP) return undefined;
  const id = nextTerminalId(terminalIds(layout));
  const terminals = [...group.terminals];
  terminals.splice(terminals.indexOf(layout.active) + 1, 0, id);
  const split = { id: group.id, terminals, ...(direction === "vertical" && { split: "vertical" as const }) };
  setLayout(thread, machine, (l) => ({ groups: l.groups.map((g) => (g.id === group.id ? split : g)), active: id }));
  return id;
}

export function activateTerminal(thread: string | undefined, machine: string, id: string) {
  if (!terminalIds(terminalLayout(thread, machine)).includes(id)) return;
  setLayout(thread, machine, (l) => ({ ...l, active: id }));
}

/**
 * The shell for a terminal of a machine on a thread (none: outside threads),
 * started by `create` the first time; without `id`, the one you're in (a new one if none is open).
 */
export function terminalSession<T extends TerminalSession>(thread: string | undefined, machine: string, create: () => T, id?: string): T {
  const layout = terminalLayout(thread, machine);
  const terminal = id ?? (terminalIds(layout).includes(layout.active) ? layout.active : newTerminal(thread, machine));
  const key = `${machineKey(thread, machine)}/${terminal}`;
  let s = sessions.get(key);
  if (!s) {
    s = { thread: thread ?? "", machine, session: create() };
    sessions.set(key, s);
  }
  return s.session as T;
}

/** End the shells `keep` says no to, and forget their machines' terminals. */
export function closeTerminals(keep: (thread: string, machine: string) => boolean) {
  for (const [key, s] of sessions) {
    if (keep(s.thread, s.machine)) continue;
    sessions.delete(key);
    s.session.dispose();
  }
  const { layouts } = useTerminals.getState();
  const gone = Object.keys(layouts).filter((key) => {
    const i = key.indexOf("/");
    return !keep(key.slice(0, i), key.slice(i + 1));
  });
  if (gone.length === 0) return;
  const kept = { ...layouts };
  for (const key of gone) delete kept[key];
  useTerminals.setState({ layouts: kept });
}

// Leaving a thread ends its shells; outside threads, a shell lasts while its machine is the one shown.
useUi.subscribe((ui) => closeTerminals((thread, machine) => thread === (ui.thread ?? "") && (thread !== "" || machine === ui.inspector.machine)));
