// Machine shells that outlive the terminal drawer and the panel's Terminal
// tab, as T3 Code's PersistentThreadTerminals keep a thread's terminals (MIT;
// see THIRD_PARTY_NOTICES.md): closing the drawer, switching tabs or hiding
// the panel keeps the shell and its scrollback; leaving the thread, or the
// machine leaving it, ends it. A machine can have several on a thread, each
// its own shell; the panel's (`panel`) are others than the drawer's, as T3 Code's are.
import { create } from "zustand";
import { useUi } from "./store";

/** A shell; `type` sends keystrokes, held until it's connected. */
export type TerminalSession = { dispose(): void; type(input: string): void };

/** Terminals shown together (T3 Code's terminal groups): one, or up to four split side by side or stacked. */
export type TerminalGroup = { id: string; terminals: string[]; split?: "vertical" };

/** A machine's terminals on a thread, in groups, and the one you're in. */
export type TerminalLayout = { groups: TerminalGroup[]; active: string };

export const MAX_TERMINALS_PER_GROUP = 4;

const FIRST: TerminalLayout = { groups: [{ id: "group-term-1", terminals: ["term-1"] }], active: "term-1" };

type Names = Record<string, string>;

/**
 * The layouts, by `thread/machine` (`thread/machine/panel` for the panel's);
 * one not here is a single terminal, as when first shown. And by
 * `thread/machine[/panel]/terminal`, what runs in each terminal's foreground
 * when it isn't the shell, as its guest says, and the title its programs last set (OSC 0 or 2).
 */
export const useTerminals = create<{ layouts: Record<string, TerminalLayout>; processes: Names; titles: Names }>(() => ({
  layouts: {},
  processes: {},
  titles: {},
}));

const sessions = new Map<string, { thread: string; machine: string; session: TerminalSession }>();
/** Keystrokes for shells not started yet, by key. */
const pending = new Map<string, string>();

const machineKey = (thread: string | undefined, machine: string, panel = false) => `${thread ?? ""}/${machine}${panel ? "/panel" : ""}`;
const terminalKey = (thread: string | undefined, machine: string, id: string, panel = false) => `${machineKey(thread, machine, panel)}/${id}`;

function setName(field: "processes" | "titles", thread: string | undefined, machine: string, id: string, name: string | undefined, panel = false) {
  const key = terminalKey(thread, machine, id, panel);
  if (useTerminals.getState()[field][key] === name) return;
  useTerminals.setState((s) => {
    const names = { ...s[field] };
    if (name) names[key] = name;
    else delete names[key];
    return { [field]: names };
  });
}

export const setTerminalProcess = (thread: string | undefined, machine: string, id: string, name: string | undefined, panel = false) =>
  setName("processes", thread, machine, id, name, panel);

export const setTerminalTitle = (thread: string | undefined, machine: string, id: string, title: string | undefined, panel = false) =>
  setName("titles", thread, machine, id, title?.trim() || undefined, panel);

/** The program running in a terminal, if it's not at its shell's prompt. */
export const terminalProcess = (thread: string | undefined, machine: string, id: string, panel = false): string | undefined =>
  useTerminals.getState().processes[terminalKey(thread, machine, id, panel)];

export const terminalIds = (layout: TerminalLayout) => layout.groups.flatMap((g) => g.terminals);

/** T3 Code's: "Terminal 2" for `term-2`. */
export function terminalLabel(id: string): string {
  const n = /^term-(\d+)$/.exec(id)?.[1];
  return n ? `Terminal ${n}` : id;
}

/**
 * What a terminal is called (T3 Code names it for its running process): the
 * program running in it, else the title its shell set, else "Terminal N".
 */
export function terminalName(thread: string | undefined, machine: string, id: string, panel = false): string {
  return name(useTerminals.getState(), thread, machine, id, panel);
}

/** A terminal's name as it changes; without `id`, the one you're in's. */
export function useTerminalName(thread: string | undefined, machine: string | undefined, id?: string, panel = false): string | undefined {
  return useTerminals((s) => {
    if (!machine) return undefined;
    const terminal = id ?? activeTerminal(s.layouts[machineKey(thread, machine, panel)] ?? FIRST);
    return terminal && name(s, thread, machine, terminal, panel);
  });
}

function name(s: { processes: Names; titles: Names }, thread: string | undefined, machine: string, id: string, panel: boolean): string {
  const key = terminalKey(thread, machine, id, panel);
  return s.processes[key] ?? s.titles[key] ?? terminalLabel(id);
}

const activeTerminal = (layout: TerminalLayout) => (terminalIds(layout).includes(layout.active) ? layout.active : terminalIds(layout)[0]);

/** The lowest `term-N` not taken (T3 Code's nextTerminalId). */
export function nextTerminalId(taken: readonly string[]): string {
  let n = 1;
  while (taken.includes(`term-${n}`)) n += 1;
  return `term-${n}`;
}

export function terminalLayout(thread: string | undefined, machine: string, panel = false): TerminalLayout {
  return useTerminals.getState().layouts[machineKey(thread, machine, panel)] ?? FIRST;
}

export function useTerminalLayout(thread: string | undefined, machine: string, panel = false): TerminalLayout {
  return useTerminals((s) => s.layouts[machineKey(thread, machine, panel)] ?? FIRST);
}

function setLayout(thread: string | undefined, machine: string, panel: boolean, fn: (l: TerminalLayout) => TerminalLayout) {
  const key = machineKey(thread, machine, panel);
  useTerminals.setState((s) => ({ layouts: { ...s.layouts, [key]: fn(s.layouts[key] ?? FIRST) } }));
}

/** Another terminal on the machine, in a group of its own, shown. */
export function newTerminal(thread: string | undefined, machine: string, panel = false): string {
  const id = nextTerminalId(terminalIds(terminalLayout(thread, machine, panel)));
  setLayout(thread, machine, panel, (l) => ({ groups: [...l.groups, { id: groupId(l, id), terminals: [id] }], active: id }));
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
export function splitTerminal(
  thread: string | undefined,
  machine: string,
  direction: "horizontal" | "vertical" = "horizontal",
  panel = false,
): string | undefined {
  const layout = terminalLayout(thread, machine, panel);
  const group = layout.groups.find((g) => g.terminals.includes(layout.active));
  if (!group) return newTerminal(thread, machine, panel);
  if (group.terminals.length >= MAX_TERMINALS_PER_GROUP) return undefined;
  const id = nextTerminalId(terminalIds(layout));
  const terminals = [...group.terminals];
  terminals.splice(terminals.indexOf(layout.active) + 1, 0, id);
  const split = { id: group.id, terminals, ...(direction === "vertical" && { split: "vertical" as const }) };
  setLayout(thread, machine, panel, (l) => ({ groups: l.groups.map((g) => (g.id === group.id ? split : g)), active: id }));
  return id;
}

export function activateTerminal(thread: string | undefined, machine: string, id: string, panel = false) {
  if (!terminalIds(terminalLayout(thread, machine, panel)).includes(id)) return;
  setLayout(thread, machine, panel, (l) => ({ ...l, active: id }));
}

/** End a terminal's shell and take it out of its group; the one you're in then is the next, as T3 Code picks it. */
export function closeTerminal(thread: string | undefined, machine: string, id: string, panel = false) {
  const key = terminalKey(thread, machine, id, panel);
  sessions.get(key)?.session.dispose();
  sessions.delete(key);
  pending.delete(key);
  setTerminalProcess(thread, machine, id, undefined, panel);
  setTerminalTitle(thread, machine, id, undefined, panel);
  const ids = terminalIds(terminalLayout(thread, machine, panel));
  const i = ids.indexOf(id);
  if (i < 0) return;
  const rest = ids.filter((t) => t !== id);
  setLayout(thread, machine, panel, (l) => ({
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
  panel = false,
): T {
  const terminal = id ?? activeTerminal(terminalLayout(thread, machine, panel)) ?? newTerminal(thread, machine, panel);
  const key = terminalKey(thread, machine, terminal, panel);
  let s = sessions.get(key);
  if (!s) {
    s = { thread: thread ?? "", machine, session: create(terminal) };
    sessions.set(key, s);
    const input = pending.get(key);
    pending.delete(key);
    if (input) s.session.type(input);
  }
  return s.session as T;
}

/** What `keep` says yes to of a record by `thread/machine…`, or the record itself when that's all of it. */
function kept<T>(record: Record<string, T>, keep: (thread: string, machine: string) => boolean): Record<string, T> {
  const entries = Object.entries(record).filter(([key]) => {
    const [thread, machine] = key.split("/");
    return keep(thread, machine);
  });
  return entries.length === Object.keys(record).length ? record : Object.fromEntries(entries);
}

/**
 * Of a thread's machines, the running one the drawer's terminals are on: the
 * one you picked for the drawer, else the one shown, else the first.
 */
export function terminalMachine<M extends { id: string; state: string }>(machines: readonly M[], shown?: string, picked?: string): M | undefined {
  const running = machines.filter((m) => m.state === "running");
  return running.find((m) => m.id === picked) ?? running.find((m) => m.id === shown) ?? running[0];
}

/**
 * Run a command in the drawer's terminal you're in of a machine on a thread (a
 * new one if none is open), starting it when the drawer shows it (T3 Code's run in terminal).
 */
export function runInTerminal(thread: string, machine: string, command: string) {
  const key = terminalKey(thread, machine, activeTerminal(terminalLayout(thread, machine)) ?? newTerminal(thread, machine));
  const line = `${command}\r`;
  const s = sessions.get(key);
  if (s) s.session.type(line);
  else pending.set(key, (pending.get(key) ?? "") + line);
}

/** End the shells `keep` says no to, and forget their machines' terminals. */
export function closeTerminals(keep: (thread: string, machine: string) => boolean) {
  for (const key of pending.keys()) {
    const [thread, machine] = key.split("/");
    if (!keep(thread, machine)) pending.delete(key);
  }
  for (const [key, s] of sessions) {
    if (keep(s.thread, s.machine)) continue;
    sessions.delete(key);
    s.session.dispose();
  }
  const s = useTerminals.getState();
  const next = { layouts: kept(s.layouts, keep), processes: kept(s.processes, keep), titles: kept(s.titles, keep) };
  if (next.layouts !== s.layouts || next.processes !== s.processes || next.titles !== s.titles) useTerminals.setState(next);
}

// Leaving a thread ends its shells; outside threads, a shell lasts while its machine is the one shown.
useUi.subscribe((ui) => closeTerminals((thread, machine) => thread === (ui.thread ?? "") && (thread !== "" || machine === ui.inspector.machine)));
