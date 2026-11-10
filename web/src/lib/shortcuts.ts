export const isMac = typeof navigator !== "undefined" && /Mac|iPhone|iPad/.test(navigator.platform);

/** T3 Code's `mod`: ⌘ on a Mac, Ctrl elsewhere. */
export const mod = (e: { metaKey: boolean; ctrlKey: boolean }) => (isMac ? e.metaKey : e.ctrlKey);

export const MOD = isMac ? "⌘" : "Ctrl+";
export const SHIFT = isMac ? "⇧" : "Shift+";
export const ALT = isMac ? "⌥" : "Alt+";

// T3 Code's chat.new is mod+N, which a browser tab keeps for itself; its other binding, mod+Shift+O, isn't.
export const NEW_THREAD_SHORTCUT = `${MOD}${SHIFT}O`;

/** T3 Code's chat.new: mod+Shift+O, or mod+N where the browser lets it through. */
export const isNewThread = (e: KeyboardEvent) => mod(e) && !e.altKey && (e.shiftKey ? e.code === "KeyO" : e.code === "KeyN");
