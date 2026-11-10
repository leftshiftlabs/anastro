// Machine shells that outlive the panel's Terminal tab, as T3 Code's
// PersistentThreadTerminals keep a thread's terminals (MIT; see
// THIRD_PARTY_NOTICES.md): switching tabs or hiding the panel keeps the
// shell and its scrollback; leaving the thread, or the machine leaving it, ends it.
import { useUi } from "./store";

/** A shell; `type` sends keystrokes, held until it's connected. */
export type TerminalSession = { dispose(): void; type(input: string): void };

const sessions = new Map<string, { thread: string; machine: string; session: TerminalSession }>();
/** Keystrokes for shells not started yet, by key. */
const pending = new Map<string, string>();

/** The shell for a machine on a thread (none: outside threads), started by `create` the first time. */
export function terminalSession<T extends TerminalSession>(thread: string | undefined, machine: string, create: () => T): T {
  const key = `${thread ?? ""}/${machine}`;
  let s = sessions.get(key);
  if (!s) {
    s = { thread: thread ?? "", machine, session: create() };
    sessions.set(key, s);
    const input = pending.get(key);
    pending.delete(key);
    if (input) s.session.type(input);
  }
  return s.session as T;
}

/** Run a command in a machine's shell on a thread, starting it when the Terminal tab shows it (T3 Code's run in terminal). */
export function runInTerminal(thread: string, machine: string, command: string) {
  const key = `${thread}/${machine}`;
  const line = `${command}\r`;
  const s = sessions.get(key);
  if (s) s.session.type(line);
  else pending.set(key, (pending.get(key) ?? "") + line);
}

/** End the shells `keep` says no to. */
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
}

// Leaving a thread ends its shells; outside threads, a shell lasts while its machine is the one shown.
useUi.subscribe((ui) => closeTerminals((thread, machine) => thread === (ui.thread ?? "") && (thread !== "" || machine === ui.inspector.machine)));
