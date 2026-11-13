import { afterEach, expect, test, vi } from "vitest";
import { GhosttyTerminalCore } from "./core";
import { loadGhosttyRuntime } from "./runtime";

vi.mock("./vendor/ghostty-vt.wasm?url", async () => ({
  default: (await import("./vendor/ghostty-vt.wasm?inline")).default,
}));
vi.mock("./vendor/ghostty-write-pty.wasm?url&no-inline", async () => ({
  default: (await import("./vendor/ghostty-write-pty.wasm?inline")).default,
}));

const theme = { foreground: { r: 255, g: 255, b: 255 }, background: { r: 0, g: 0, b: 0 }, cursor: { r: 255, g: 255, b: 255 } };
const cores = new Set<GhosttyTerminalCore>();
async function createCore(onData: (data: string) => void = () => {}) {
  const core = await GhosttyTerminalCore.create(40, 4, 8, 16, theme, onData);
  cores.add(core);
  return core;
}
afterEach(() => {
  for (const core of cores) core.dispose();
  cores.clear();
});

test("renders binary UTF-8 and ANSI sequences split across WebSocket messages", async () => {
  const core = await createCore();
  const bytes = new TextEncoder().encode("\x1b[38;2;123;45;67m界🙂é\x1b[0m");
  for (const byte of bytes) core.write(new Uint8Array([byte]));
  const cells = core.snapshot().rowData[0].cells;
  expect(cells[0]).toMatchObject({ text: "界", foreground: { r: 123, g: 45, b: 67 } });
  expect(cells[2].text).toBe("🙂");
  expect(cells[4].text).toBe("é");
  core.setSelection({ x: 0, y: 0 }, { x: 4, y: 0 });
  expect(core.selectionText()).toBe("界🙂é");
});

test("answers live VT queries and keeps alternate-screen output out of scrollback", async () => {
  const replies = vi.fn();
  const core = await createCore(replies);
  core.write("shell\x1b[5n");
  expect(replies).toHaveBeenCalledWith("\x1b[0n");
  core.write("\x1b[?1049hfull-screen app");
  expect(core.isAlternateScreen()).toBe(true);
  core.write("\x1b[?1049l");
  expect(core.isAlternateScreen()).toBe(false);
  expect(core.snapshot().rowData[0].text.trim()).toBe("shell");
});

test("encodes shell controls, bracketed paste, and modified arrows", async () => {
  const core = await createCore();
  const key = (code: string, value: string, ctrlKey = false) => ({ code, key: value, ctrlKey, shiftKey: false, altKey: false, metaKey: false, repeat: false, isComposing: false, getModifierState: () => false }) as unknown as KeyboardEvent;
  expect(core.encodeKey(key("KeyC", "c", true))).toBe("\x03");
  expect(core.encodeKey(key("ArrowLeft", "ArrowLeft", true))).toBe("\x1b[1;5D");
  core.write("\x1b[?2004h");
  expect(core.encodePaste("echo hello\n")).toBe("\x1b[200~echo hello\n\x1b[201~");
});

test("preserves retained output through resize, theme changes, and WASM memory growth", async () => {
  const core = await createCore();
  core.write("first\r\nsecond");
  (await loadGhosttyRuntime()).memory.grow(1);
  core.resize(50, 6, 8, 16);
  core.setTheme({ ...theme, foreground: { r: 12, g: 34, b: 56 } });
  const snapshot = core.snapshot();
  expect(snapshot.cols).toBe(50);
  expect(snapshot.rows).toBe(6);
  expect(snapshot.rowData[0].text.trim()).toBe("first");
  expect(snapshot.rowData[1].text.trim()).toBe("second");
  expect(snapshot.rowData[0].cells[0].foreground).toEqual({ r: 12, g: 34, b: 56 });
});

test("frees one terminal without disturbing another sharing the WASM instance", async () => {
  const [first, second] = await Promise.all([createCore(), createCore()]);
  first.write("first");
  second.write("second");
  first.dispose();
  second.write(" alive");
  expect(second.snapshot().rowData[0].text.trim()).toBe("second alive");
});
