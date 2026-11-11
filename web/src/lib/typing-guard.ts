// T3 Code's composer typing guard (MIT; see THIRD_PARTY_NOTICES.md):
// chat/composerTypingGuard.ts. An approval or question that arrives while you
// type waits until you've paused, so a keystroke meant for the message never
// lands on it.
import { useLayoutEffect, useSyncExternalStore } from "react";

/** How long after your last keystroke a held panel shows (T3 Code's COMPOSER_TYPING_IDLE_MS). */
export const TYPING_IDLE_MS = 1500;

export type GuardState = { seen: ReadonlySet<string>; held: ReadonlySet<string>; focused: boolean; lastTypedAt: number };

export type GuardEvent = { type: "requests"; ids: readonly string[]; now: number } | { type: "type"; now: number } | { type: "focus" | "blur" | "send" | "idle" };

export const initialGuard = (): GuardState => ({ seen: new Set(), held: new Set(), focused: false, lastTypedAt: -Infinity });

/** The guard after an event: new requests are held while you type in the composer; a pause, leaving it or sending lets them show. */
export function updateGuard(state: GuardState, event: GuardEvent): GuardState {
  switch (event.type) {
    case "requests": {
      const seen = new Set(state.seen);
      const held = new Set([...state.held].filter((id) => event.ids.includes(id)));
      for (const id of event.ids) {
        if (!seen.has(id) && state.focused && event.now - state.lastTypedAt < TYPING_IDLE_MS) held.add(id);
        seen.add(id);
      }
      const same = held.size === state.held.size && [...held].every((id) => state.held.has(id));
      return { ...state, seen, held: same ? state.held : held };
    }
    case "type":
      return { ...state, lastTypedAt: event.now };
    case "focus":
      return { ...state, focused: true };
    default:
      return { ...state, held: state.held.size === 0 ? state.held : new Set(), lastTypedAt: -Infinity, focused: event.type === "blur" ? false : state.focused };
  }
}

let state = initialGuard();
const listeners = new Set<() => void>();
let idle: ReturnType<typeof setTimeout> | undefined;

/** Tell the guard what the composer did. */
export function reportComposer(event: Exclude<GuardEvent, { type: "requests" }>) {
  state = updateGuard(state, event);
  clearTimeout(idle);
  if (event.type === "type") idle = setTimeout(() => reportComposer({ type: "idle" }), TYPING_IDLE_MS);
  for (const l of listeners) l();
}

const subscribe = (l: () => void) => {
  listeners.add(l);
  return () => listeners.delete(l);
};

/**
 * Of these requests (approvals, questions), the ones to show: all but those
 * that arrived while you were typing, until you pause. One just arriving is
 * held from its first render.
 */
export function useTypingGuard<T extends { id: string }>(requests: T[]): T[] {
  const current = useSyncExternalStore(subscribe, () => state);
  const now = Date.now();
  const fresh = (id: string) => !current.seen.has(id) && current.focused && now - current.lastTypedAt < TYPING_IDLE_MS;
  const key = requests.map((r) => r.id).join("\n");
  useLayoutEffect(() => {
    state = updateGuard(state, { type: "requests", ids: key ? key.split("\n") : [], now: Date.now() });
    for (const l of listeners) l();
  }, [key]);
  return requests.filter((r) => !current.held.has(r.id) && !fresh(r.id));
}
