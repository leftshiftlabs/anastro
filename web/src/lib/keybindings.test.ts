import { afterEach, expect, test } from "vitest";
import { conflicts, formatShortcut, keysOf, matches, shortcutOf, useKeybindings } from "./keybindings";

const press = (code: string, mods: Partial<KeyboardEventInit> = {}) => new KeyboardEvent("keydown", { code, ...mods });

afterEach(() => useKeybindings.setState({ custom: {} }));

test("a key press is named by where the key is, with mod for ⌘ on a Mac and Ctrl elsewhere", () => {
  expect(shortcutOf(press("KeyP", { metaKey: true, shiftKey: true }), true)).toBe("mod+shift+p");
  expect(shortcutOf(press("KeyP", { ctrlKey: true }), true)).toBe("p");
  expect(shortcutOf(press("KeyP", { ctrlKey: true }), false)).toBe("mod+p");
  expect(shortcutOf(press("BracketLeft", { ctrlKey: true, shiftKey: true }), false)).toBe("mod+shift+[");
  expect(shortcutOf(press("F6", { shiftKey: true }), false)).toBe("shift+f6");
  expect(shortcutOf(press("ShiftLeft", { shiftKey: true }), false)).toBeNull();
});

test("shortcuts read as each platform writes them", () => {
  expect(formatShortcut("mod+alt+shift+t", true)).toBe("⌘⌥⇧T");
  expect(formatShortcut("mod+shift+enter", false)).toBe("Ctrl+Shift+↵");
  expect(formatShortcut("shift+f6", false)).toBe("Shift+F6");
});

test("your keys replace a command's defaults, and a key two commands share is a conflict", () => {
  const e = press("KeyP", { ctrlKey: true, metaKey: true, shiftKey: true });
  expect(matches("thread.pin", e)).toBe(true);
  useKeybindings.getState().set("thread.pin", ["mod+alt+p"]);
  expect(matches("thread.pin", e)).toBe(false);
  expect(keysOf("thread.pin")).toEqual(["mod+alt+p"]);
  expect(conflicts("thread.pin", "mod+k")).toEqual(["commandPalette.toggle"]);
  useKeybindings.getState().set("thread.pin", null);
  expect(keysOf("thread.pin")).toEqual(["mod+shift+p"]);
});
