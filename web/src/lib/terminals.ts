// Machine shells that outlive the panel's Terminal tab, as T3 Code's
// PersistentThreadTerminals keep a thread's terminals (MIT; see
// THIRD_PARTY_NOTICES.md): switching tabs or hiding the panel keeps the
// shell and its scrollback; leaving the thread, or the machine leaving it, ends it.
import { useUi } from "./store";

export type TerminalSession = { dispose(): void };

const sessions = new Map<string, { thread: string; machine: string; session: TerminalSession }>();

/** The shell for a machine on a thread (none: outside threads), started by `create` the first time. */
export function terminalSession<T extends TerminalSession>(thread: string | undefined, machine: string, create: () => T): T {
  const key = `${thread ?? ""}/${machine}`;
  let s = sessions.get(key);
  if (!s) {
    s = { thread: thread ?? "", machine, session: create() };
    sessions.set(key, s);
  }
  return s.session as T;
}

/** End the shells `keep` says no to. */
export function closeTerminals(keep: (thread: string, machine: string) => boolean) {
  for (const [key, s] of sessions) {
    if (keep(s.thread, s.machine)) continue;
    sessions.delete(key);
    s.session.dispose();
  }
}

// Leaving a thread ends its shells; outside threads, a shell lasts while its machine is the one shown.
useUi.subscribe((ui) => closeTerminals((thread, machine) => thread === (ui.thread ?? "") && (thread !== "" || machine === ui.inspector.machine)));
