// The app's keyboard shortcuts in one place, as T3 Code's keybindings (MIT;
// see THIRD_PARTY_NOTICES.md): each command's default keys, the ones you set
// in Settings → Keybindings, kept in this browser, and conflicts between them.
import { create } from "zustand";
import { persist } from "zustand/middleware";
import { isMac } from "./shortcuts";

export type KeybindingGroup = "Navigation" | "Threads" | "Composer" | "Terminal" | "Panel";

/** A command, its T3 Code name, and the keys it has unless you change them (`mod+shift+p`). */
export const COMMANDS = [
  { id: "commandPalette.toggle", label: "Command Palette", group: "Navigation", keys: ["mod+k"] },
  { id: "sidebar.toggle", label: "Toggle Sidebar", group: "Navigation", keys: ["mod+b"] },
  { id: "filePicker.open", label: "Go to File", group: "Navigation", keys: ["mod+p"] },
  { id: "projectSearch.open", label: "Search Project Contents", group: "Navigation", keys: ["mod+shift+f"] },
  { id: "usage.open", label: "Open Usage", group: "Navigation", keys: ["mod+u"] },
  { id: "workspace.focusNext", label: "Focus Next Workspace Area", group: "Navigation", keys: ["f6"] },
  { id: "workspace.focusPrevious", label: "Focus Previous Workspace Area", group: "Navigation", keys: ["shift+f6"] },
  // T3 Code's chat.new is mod+N, which a browser tab keeps for itself; its other binding, mod+Shift+O, isn't.
  { id: "chat.new", label: "New Thread", group: "Threads", keys: ["mod+shift+o", "mod+n"] },
  { id: "chat.find", label: "Find in Thread", group: "Threads", keys: ["mod+f"] },
  { id: "thread.previous", label: "Previous Thread", group: "Threads", keys: ["mod+shift+["] },
  { id: "thread.next", label: "Next Thread", group: "Threads", keys: ["mod+shift+]"] },
  { id: "thread.pin", label: "Pin or Unpin Thread", group: "Threads", keys: ["mod+shift+p"] },
  { id: "thread.settle", label: "Settle or Un-settle Thread", group: "Threads", keys: ["mod+shift+s"] },
  { id: "thread.undo", label: "Undo Thread Action", group: "Threads", keys: ["mod+z"] },
  { id: "thread.copyReference", label: "Copy Thread Reference", group: "Threads", keys: ["mod+shift+c"] },
  { id: "thread.details", label: "Thread Details", group: "Threads", keys: ["mod+shift+b"] },
  { id: "thread.steerQueuedMessage", label: "Queue: Send First Queued Message", group: "Threads", keys: ["mod+shift+enter"] },
  { id: "modelPicker.toggle", label: "Model Picker", group: "Composer", keys: ["mod+shift+m"] },
  { id: "composer.traits", label: "Reasoning Effort", group: "Composer", keys: ["mod+shift+e"] },
  { id: "composer.mode", label: "Access Mode", group: "Composer", keys: ["mod+shift+a"] },
  { id: "terminal.toggle", label: "Toggle Terminal Drawer", group: "Terminal", keys: ["mod+j"] },
  { id: "rightPanel.toggle", label: "Toggle Right Panel", group: "Panel", keys: ["mod+alt+b"] },
  { id: "diff.toggle", label: "Toggle Diff", group: "Panel", keys: ["mod+d"] },
  { id: "preview.toggle", label: "Toggle Browser", group: "Panel", keys: ["mod+shift+j"] },
  { id: "notes.toggle", label: "Toggle Project Notes", group: "Panel", keys: ["mod+alt+n"] },
  // T3 Code's mod+W and mod+Shift+T are the browser's in a tab; these take Alt as well.
  { id: "view.close", label: "Close Tab", group: "Panel", keys: ["mod+alt+w"] },
  { id: "view.reopenClosed", label: "Reopen Closed Tab", group: "Panel", keys: ["mod+alt+shift+t"] },
] as const satisfies readonly { id: string; label: string; group: KeybindingGroup; keys: readonly string[] }[];

export type Command = (typeof COMMANDS)[number]["id"];

const byId = new Map<string, (typeof COMMANDS)[number]>(COMMANDS.map((c) => [c.id, c]));

/** Your own keys for commands, by command; an empty list unbinds it. */
export const useKeybindings = create<{
  custom: Partial<Record<Command, string[]>>;
  /** Set a command's keys, or (null) put back its defaults. */
  set(command: Command, keys: string[] | null): void;
}>()(
  persist(
    (set) => ({
      custom: {},
      set: (command, keys) =>
        set((s) => {
          const custom = { ...s.custom };
          if (keys) custom[command] = keys;
          else delete custom[command];
          return { custom };
        }),
    }),
    { name: "anastro.keybindings" },
  ),
);

export const defaultKeys = (command: Command): readonly string[] => byId.get(command)?.keys ?? [];

/** The keys a command has now. */
export const keysOf = (command: Command): readonly string[] => useKeybindings.getState().custom[command] ?? defaultKeys(command);

const CODES: Record<string, string> = {
  BracketLeft: "[",
  BracketRight: "]",
  Backquote: "`",
  Backslash: "\\",
  Comma: ",",
  Period: ".",
  Slash: "/",
  Semicolon: ";",
  Quote: "'",
  Minus: "-",
  Equal: "=",
  Space: "space",
  Enter: "enter",
  NumpadEnter: "enter",
  Escape: "esc",
  Tab: "tab",
  Backspace: "backspace",
  Delete: "delete",
  ArrowUp: "up",
  ArrowDown: "down",
  ArrowLeft: "left",
  ArrowRight: "right",
  Home: "home",
  End: "end",
  PageUp: "pageup",
  PageDown: "pagedown",
};

/** A key by where it is on the keyboard (`e.code`), as a shortcut names it; none for a modifier. */
export function keyName(code: string): string | null {
  if (/^Key[A-Z]$/.test(code)) return code.slice(3).toLowerCase();
  if (/^Digit\d$/.test(code)) return code.slice(5);
  if (/^F\d{1,2}$/.test(code)) return code.toLowerCase();
  return CODES[code] ?? null;
}

/**
 * The shortcut a key press is (`mod+shift+p`), or none for a modifier alone.
 * `mod` is ⌘ on a Mac, Ctrl (or the Windows key) elsewhere; the Mac's
 * Control is left to text fields and terminals, as it was.
 */
export function shortcutOf(e: Pick<KeyboardEvent, "code" | "key" | "metaKey" | "ctrlKey" | "altKey" | "shiftKey">, mac = isMac): string | null {
  // Without a code (a synthetic event), by the key it names.
  const key = e.code ? keyName(e.code) : keyName(e.key.length === 1 ? `Key${e.key.toUpperCase()}` : e.key);
  if (!key) return null;
  const parts: string[] = [];
  if (mac ? e.metaKey : e.ctrlKey || e.metaKey) parts.push("mod");
  if (e.altKey) parts.push("alt");
  if (e.shiftKey) parts.push("shift");
  parts.push(key);
  return parts.join("+");
}

/** Whether a key press is one of the command's shortcuts (and not a composing one). */
export function matches(command: Command, e: KeyboardEvent): boolean {
  // A key being recorded in Settings → Keybindings is only that.
  if (e.isComposing || (e.target instanceof Element && e.target.closest("[data-keybinding-capture]"))) return false;
  const s = shortcutOf(e);
  return s !== null && keysOf(command).includes(s);
}

const SYMBOLS: Record<string, string> = {
  enter: "↵",
  esc: "Esc",
  space: "Space",
  up: "↑",
  down: "↓",
  left: "←",
  right: "→",
  backspace: "⌫",
  delete: "⌦",
  tab: "Tab",
};

/** How a shortcut reads: `⌘⇧P` on a Mac, `Ctrl+Shift+P` elsewhere. */
export function formatShortcut(shortcut: string, mac = isMac): string {
  const parts = shortcut.split("+").filter(Boolean);
  const key = parts.pop() ?? "";
  const shown = SYMBOLS[key] ?? key.toUpperCase();
  const mods = { mod: parts.includes("mod"), alt: parts.includes("alt"), shift: parts.includes("shift") };
  if (mac) return `${mods.mod ? "⌘" : ""}${mods.alt ? "⌥" : ""}${mods.shift ? "⇧" : ""}${shown}`;
  return [mods.mod && "Ctrl", mods.alt && "Alt", mods.shift && "Shift", shown].filter(Boolean).join("+");
}

/** The command's first shortcut, as it reads; none when it has none. */
export function shortcutLabel(command: Command): string | undefined {
  const [first] = keysOf(command);
  return first ? formatShortcut(first) : undefined;
}

/** The commands besides `command` that `shortcut` is already one of the keys of. */
export function conflicts(command: Command, shortcut: string): Command[] {
  return COMMANDS.filter((c) => c.id !== command && keysOf(c.id).includes(shortcut)).map((c) => c.id);
}

export const commandLabel = (command: Command) => byId.get(command)?.label ?? command;
