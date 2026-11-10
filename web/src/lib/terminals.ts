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

/**
 * The layouts, by `thread/machine`; one not here is a single terminal, as
 * when first shown. And what runs in each terminal's foreground when it
 * isn't the shell, by `thread/machine/terminal`, as its guest says.
 */
export const useTerminals = create<{ layouts: Record<string, TerminalLayout>; processes: Record<string, string> }>(() => ({
  layouts: {},
  processes: {},
}));

const sessions = new Map<string, { thread: string; machine: string; session: TerminalSession }>();

const machineKey = (thread: string | undefined, machine: string) => `${thread ?? ""}/${machine}`;
const terminalKey = (thread: string | undefined, machine: string, id: string) => `${machineKey(thread, machine)}/${id}`;

export function setTerminalProcess(thread: string | undefined, machine: string, id: string, name: string | undefined) {
  const key = terminalKey(thread, machine, id);
  if (useTerminals.getState().processes[key] === name) return;
  useTerminals.setState((s) => {
    const processes = { ...s.processes };
    if (name) processes[key] = name;
    else delete processes[key];
    return { processes };
  });
}

/** The program running in a terminal, if it's not at its shell's prompt. */
export const terminalProcess = (thread: string | undefined, machine: string, id: string): string | undefined =>
  useTerminals.getState().processes[terminalKey(thread, machine, id)];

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

/** End a terminal's shell and take it out of its group; the one you're in then is the next, as T3 Code picks it. */
export function closeTerminal(thread: string | undefined, machine: string, id: string) {
  const key = terminalKey(thread, machine, id);
  sessions.get(key)?.session.dispose();
  sessions.delete(key);
  setTerminalProcess(thread, machine, id, undefined);
  const ids = terminalIds(terminalLayout(thread, machine));
  const i = ids.indexOf(id);
  if (i < 0) return;
  const rest = ids.filter((t) => t !== id);
  setLayout(thread, machine, (l) => ({
    groups: l.groups.map((g) => ({ ...g, terminals: g.terminals.filter((t) => t !== id) })).filter((g) => g.terminals.length > 0),
    active: l.active === id ? (rest[Math.min(i, rest.length - 1)] ?? "") : l.active,
  }));
}

/**
 * The shell for a terminal of a machine on a thread (none: outside threads),
 * started by `create` the first time; without `id`, the one you're in (a new one if none is open).
 */
export function terminalSession<T extends TerminalSession>(
  thread: string | undefined,
  machine: string,
  create: (id: string) => T,
  id?: string,
): T {
  const layout = terminalLayout(thread, machine);
  const terminal = id ?? (terminalIds(layout).includes(layout.active) ? layout.active : newTerminal(thread, machine));
  const key = terminalKey(thread, machine, terminal);
  let s = sessions.get(key);
  if (!s) {
    s = { thread: thread ?? "", machine, session: create(terminal) };
    sessions.set(key, s);
  }
  return s.session as T;
}

/** `thread/machine…` keys `keep` says no to. */
function unkept(keys: string[], keep: (thread: string, machine: string) => boolean): string[] {
  return keys.filter((key) => {
    const [thread, machine] = key.split("/");
    return !keep(thread, machine);
  });
}

/** End the shells `keep` says no to, and forget their machines' terminals. */
export function closeTerminals(keep: (thread: string, machine: string) => boolean) {
  for (const [key, s] of sessions) {
    if (keep(s.thread, s.machine)) continue;
    sessions.delete(key);
    s.session.dispose();
  }
  const { layouts, processes } = useTerminals.getState();
  const gone = unkept(Object.keys(layouts), keep);
  const ended = unkept(Object.keys(processes), keep);
  if (gone.length === 0 && ended.length === 0) return;
  const kept = { ...layouts };
  for (const key of gone) delete kept[key];
  const running = { ...processes };
  for (const key of ended) delete running[key];
  useTerminals.setState({ layouts: kept, processes: running });
}

// Leaving a thread ends its shells; outside threads, a shell lasts while its machine is the one shown.
useUi.subscribe((ui) => closeTerminals((thread, machine) => thread === (ui.thread ?? "") && (thread !== "" || machine === ui.inspector.machine)));
