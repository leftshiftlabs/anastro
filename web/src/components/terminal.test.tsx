import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { beforeEach, expect, test, vi } from "vitest";
import { drawerOf, useUi } from "@/lib/store";
import { activateTerminal, closeTerminals, runInTerminal, terminalLayout } from "@/lib/terminals";
import { fakeApi, machine } from "@/test/fake-api";
import { Inspector } from "./inspector";
import { isTerminalClearShortcut, openTerminalLink, Terminal, terminalContext, terminalShortcut, terminalUrl } from "./terminal";
import { clampDrawerHeight, drawerMaxHeight, MIN_DRAWER_HEIGHT, TerminalDrawer, TerminalDrawerToggle } from "./terminal-drawer";
import { TooltipProvider } from "./ui/tooltip";

// Canvas and WASM are exercised by the Ghostty integration tests.
type FakeTerm = {
  written: unknown[];
  data?: (d: string) => void;
  keys?: (e: KeyboardEvent) => boolean;
  created: { font: { size: number }; theme: unknown };
  options: Record<string, unknown>;
  focused: number;
  selection?: { text: string; start: number; end: number };
  calls: string[];
};
const ghostty = vi.hoisted(() => ({ all: [] as FakeTerm[], options: {} as Record<string, unknown>, load: undefined as (() => Promise<void>) | undefined, link: undefined as ((uri: string) => void) | undefined }));
const term = () => ghostty.all[ghostty.all.length - 1];
vi.mock("@/terminal/ghostty/surface", () => ({
  GhosttyTerminalSurface: class {
    rows = 30;
    cols = 100;
    t: FakeTerm;
    static async create(_parent: HTMLElement, options: { font: { size: number }; theme: unknown; onData: (data: string) => void; beforeKey: (e: KeyboardEvent) => boolean; onLinkActivate: (uri: string) => void }) {
      await ghostty.load?.();
      return new this(options);
    }
    constructor(options: { font: { size: number }; theme: unknown; onData: (data: string) => void; beforeKey: (e: KeyboardEvent) => boolean; onLinkActivate: (uri: string) => void }) {
      this.t = { written: [], created: options, options: ghostty.options, focused: 0, calls: [], data: options.onData, keys: options.beforeKey };
      ghostty.link = options.onLinkActivate;
      ghostty.all.push(this.t);
    }
    setTheme(theme: unknown) { this.t.options.theme = theme; }
    async setFont(font: { size: number }) { this.t.options.fontSize = font.size; }
    setVisible() {}
    fit() {}
    focus() { this.t.focused++; }
    dispose() { this.t.calls.push("dispose"); }
    write(d: unknown) { this.t.written.push(d); }
    hasSelection() { return !!this.t.selection; }
    getSelection() { return this.t.selection?.text ?? ""; }
    getSelectionPosition() {
      const s = this.t.selection;
      return s && { start: { x: 0, y: s.start }, end: { x: 5, y: s.end } };
    }
    clearSelection() { this.t.selection = undefined; }
    selectAll() { this.t.calls.push("selectAll"); }
    scrollToBottom() { this.t.calls.push("scrollToBottom"); }
    async pasteFromClipboard(readText: () => Promise<string>) { this.t.calls.push(`paste:${await readText()}`); }
  },
}));

class FakeSocket {
  static OPEN = 1;
  static last: FakeSocket;
  static all: FakeSocket[] = [];
  readyState = 0;
  binaryType = "blob";
  sent: unknown[] = [];
  onopen?: () => void;
  onmessage?: (e: { data: unknown }) => void;
  onclose?: (e: { code: number; reason: string }) => void;
  constructor(readonly url: string) {
    FakeSocket.last = this;
    FakeSocket.all.push(this);
  }
  send(d: unknown) {
    this.sent.push(d);
  }
  /** Lost, as the client sees it without a close frame; or as apid closes it when the shell exits. */
  close(code = 1006, reason = "") {
    this.readyState = 3;
    this.onclose?.({ code, reason });
  }
}

beforeEach(() => {
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
  closeTerminals(() => false);
  ghostty.all = [];
  ghostty.options = {};
  ghostty.load = undefined;
  FakeSocket.all = [];
  vi.stubGlobal("WebSocket", FakeSocket);
  useUi.setState({ tabs: [{ id: "term", kind: "term" }], inspector: { tab: "term", machine: "m1" }, drawers: {} });
});

const opened = (ws: FakeSocket) =>
  act(async () => {
    ws.readyState = 1;
    ws.onopen?.();
  });

const withTooltips = (node: ReactNode) => <TooltipProvider>{node}</TooltipProvider>;

async function mount(node: ReactNode) {
  let view!: ReturnType<typeof render>;
  await act(async () => { view = render(node); });
  return view;
}

async function click(element: Element) {
  await act(async () => { fireEvent.click(element); });
}

const MOD = /Mac|iPhone|iPad/.test(navigator.platform) ? { metaKey: true } : { ctrlKey: true };

const key = (code: string, mods: Partial<KeyboardEvent> = {}) =>
  ({ type: "keydown", code, key: "", metaKey: false, ctrlKey: false, altKey: false, shiftKey: false, repeat: false, preventDefault() {}, stopPropagation() {}, ...mods }) as KeyboardEvent;

test("the shell outlives its view, and ends when its thread is left", async () => {
  useUi.getState().showThread("t1");
  const first = await mount(withTooltips(<Terminal machine="m1" thread="t1" />));
  const ws = FakeSocket.last;
  await opened(ws);
  first.unmount();
  expect(ws.readyState).toBe(1);

  await mount(withTooltips(<Terminal machine="m1" thread="t1" />));
  expect(FakeSocket.all).toEqual([ws]);
  expect(document.querySelector("[data-terminal-status]")).toHaveAttribute("data-terminal-status", "open");

  await act(async () => useUi.getState().showThread("t2"));
  expect(ws.readyState).toBe(3);
});

test("leaving a thread while WASM loads frees the renderer without starting a shell", async () => {
  let finish!: () => void;
  ghostty.load = () => new Promise<void>((resolve) => { finish = resolve; });
  useUi.getState().showThread("t1");
  await mount(withTooltips(<Terminal machine="m1" thread="t1" />));
  expect(FakeSocket.all).toHaveLength(0);
  await act(async () => useUi.getState().showThread("t2"));
  await act(async () => finish());
  expect(FakeSocket.all).toHaveLength(0);
  expect(term().calls).toContain("dispose");
});

test("a failed WASM load reports the error and can be retried", async () => {
  ghostty.load = () => Promise.reject(new Error("WASM unavailable"));
  await mount(withTooltips(<Terminal machine="m1" />));
  expect(screen.getByTestId("terminal-status")).toHaveTextContent("WASM unavailable");
  expect(FakeSocket.all).toHaveLength(0);
  ghostty.load = undefined;
  await click(screen.getByRole("button", { name: "Reconnect" }));
  expect(FakeSocket.all).toHaveLength(1);
  await opened(FakeSocket.last);
  expect(screen.queryByTestId("terminal-status")).not.toBeInTheDocument();
});

test("the panel's terminals are others than the drawer's, as T3 Code's are", async () => {
  useUi.getState().showThread("t1");
  await mount(withTooltips(<Terminal machine="m1" thread="t1" />));
  const drawer = FakeSocket.last;
  await click(screen.getByRole("button", { name: /^New Terminal/ }));
  expect(terminalLayout("t1", "m1").active).toBe("term-2");
  cleanup();

  await mount(withTooltips(<Terminal machine="m1" thread="t1" panel />));
  expect(FakeSocket.all).toHaveLength(3);
  expect(FakeSocket.last).not.toBe(drawer);
  expect(terminalLayout("t1", "m1", true).active).toBe("term-1");
  expect(screen.queryByRole("complementary", { name: "Terminals" })).not.toBeInTheDocument();

  await act(async () => useUi.getState().showThread("t2"));
  expect(FakeSocket.all.every((ws) => ws.readyState === 3)).toBe(true);
});

test("switching tabs or hiding the panel keeps the terminal's socket", async () => {
  fakeApi({ "GET /v1/machines/:id": machine() });
  useUi.setState({ panel: { open: true, width: 540 } });
  useUi.getState().showThread("t1");
  useUi.getState().inspect("term", "m1");
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  function Panel() {
    return useUi((s) => s.panel.open) ? <Inspector /> : null;
  }
  await mount(
    <QueryClientProvider client={qc}>
      <TooltipProvider>
        <Panel />
      </TooltipProvider>
    </QueryClientProvider>,
  );
  await screen.findByTestId("terminal-status");
  expect(FakeSocket.all).toHaveLength(1);
  await opened(FakeSocket.last);

  await act(async () => useUi.getState().inspect("machine"));
  expect(document.querySelector("[data-terminal-status]")).toBeNull();
  await click(screen.getByRole("tab", { name: "Terminal 1" }));
  await act(async () => useUi.getState().togglePanel());
  await act(async () => useUi.getState().togglePanel());
  await waitFor(() => expect(document.querySelector("[data-terminal-status]")).toHaveAttribute("data-terminal-status", "open"));
  expect(FakeSocket.all).toHaveLength(1);
  expect(FakeSocket.last.readyState).toBe(1);
});

test("connects on the page's origin, resizes, types and prints", async () => {
  await mount(withTooltips(<Terminal machine="m1" />));
  const ws = FakeSocket.last;
  expect(ws.url).toBe(`ws://${window.location.host}/v1/machines/m1/terminal?rows=30&cols=100`);
  expect(ws.binaryType).toBe("arraybuffer");
  expect(screen.getByTestId("terminal-status")).toHaveTextContent("connecting");

  await opened(ws);
  expect(screen.queryByTestId("terminal-status")).not.toBeInTheDocument();
  expect(ws.sent[0]).toBe(JSON.stringify({ type: "resize", rows: 30, cols: 100 }));

  term().data?.("ls\r");
  expect(new TextDecoder().decode(ws.sent[1] as Uint8Array)).toBe("ls\r");

  const out = new TextEncoder().encode("README.md\r\n").buffer;
  ws.onmessage?.({ data: out });
  expect(new TextDecoder().decode(term().written[0] as Uint8Array)).toBe("README.md\r\n");

  await act(async () => ws.close());
  expect(screen.getByTestId("terminal-status")).toHaveTextContent("closed");
  await click(screen.getByRole("button", { name: "Reconnect" }));
  expect(FakeSocket.last).not.toBe(ws);
});

test("draws in the --terminal-* colors and follows the app's theme", async () => {
  useUi.setState({ theme: "dark" });
  await mount(withTooltips(<Terminal machine="m1" />));
  expect(term().created).toMatchObject({ font: { size: 12 } });
  // jsdom has no canvas to resolve CSS colors: the dark fallbacks.
  expect((term().created.theme as Record<string, unknown>).background).toEqual({ r: 0, g: 0, b: 0 });
  await act(async () => useUi.setState({ theme: "light" }));
  await waitFor(() => expect((ghostty.options.theme as Record<string, unknown> | undefined)?.background).toEqual({ r: 252, g: 252, b: 252 }));
});

test("a command run before the shell starts or connects is typed once it does", async () => {
  useUi.getState().showThread("t9");
  runInTerminal("t9", "m1", "pnpm test");
  await mount(withTooltips(<Terminal machine="m1" thread="t9" />));
  const ws = FakeSocket.last;
  expect(ws.sent).toHaveLength(0);
  await opened(ws);
  const typed = () => ws.sent.filter((d) => typeof d !== "string").map((d) => new TextDecoder().decode(d as Uint8Array));
  expect(typed()).toEqual(["pnpm test\r"]);
  // Connected, straight away.
  runInTerminal("t9", "m1", "ls");
  expect(typed()).toEqual(["pnpm test\r", "ls\r"]);

  // Of several, the one you're in.
  await click(screen.getByRole("button", { name: /^New Terminal/ }));
  const second = FakeSocket.last;
  await opened(second);
  runInTerminal("t9", "m1", "pwd");
  expect(new TextDecoder().decode(second.sent.at(-1) as Uint8Array)).toBe("pwd\r");
  await act(async () => activateTerminal("t9", "m1", "term-1"));
  runInTerminal("t9", "m1", "whoami");
  expect(typed()).toEqual(["pnpm test\r", "ls\r", "whoami\r"]);
  await act(async () => useUi.getState().showThread(undefined));
});

test("uses wss behind HTTPS", async () => {
  expect(terminalUrl("m1", 24, 80, { protocol: "https:", host: "anastro.example.com" } as Location)).toBe(
    "wss://anastro.example.com/v1/machines/m1/terminal?rows=24&cols=80",
  );
});

test("+ opens another terminal, its own shell, listed beside the first to switch between", async () => {
  useUi.getState().showThread("t1");
  await mount(withTooltips(<Terminal machine="m1" thread="t1" />));
  const first = FakeSocket.last;
  await opened(first);
  expect(screen.queryByRole("complementary", { name: "Terminals" })).not.toBeInTheDocument();

  await click(screen.getByRole("button", { name: /^New Terminal/ }));
  expect(FakeSocket.all).toHaveLength(2);
  const second = FakeSocket.last;
  expect(second).not.toBe(first);
  expect(first.readyState).toBe(1);
  const list = screen.getByRole("complementary", { name: "Terminals" });
  expect(list).toHaveTextContent("Terminal 1");
  expect(list).toHaveTextContent("Terminal 2");
  expect(screen.getByRole("button", { name: "Terminal 2" })).toHaveAttribute("aria-current", "true");

  await click(screen.getByRole("button", { name: "Terminal 1" }));
  expect(terminalLayout("t1", "m1").active).toBe("term-1");
  expect(FakeSocket.all).toHaveLength(2);
  expect(document.querySelector("[data-terminal-id]")).toHaveAttribute("data-terminal-id", "term-1");
});

test("mod+Alt+N in a terminal opens another; other keys are the shell's", async () => {
  useUi.getState().showThread("t1");
  await mount(withTooltips(<Terminal machine="m1" thread="t1" />));
  const keys = term().keys!;
  expect(keys(key("KeyN", { ...MOD }))).toBe(true);
  expect(FakeSocket.all).toHaveLength(1);
  let handled: boolean | undefined;
  await act(async () => void (handled = keys(key("KeyN", { ...MOD, altKey: true }))));
  expect(handled).toBe(false);
  expect(FakeSocket.all).toHaveLength(2);
  expect(terminalLayout("t1", "m1").active).toBe("term-2");
});

test("the terminal's shortcuts take mod as the platform has it", async () => {
  expect(terminalShortcut(key("KeyN", { metaKey: true, altKey: true }), true)).toBe("new");
  expect(terminalShortcut(key("KeyN", { ctrlKey: true, altKey: true }), true)).toBeUndefined();
  expect(terminalShortcut(key("KeyN", { ctrlKey: true, altKey: true }), false)).toBe("new");
  expect(terminalShortcut(key("KeyN", { metaKey: true }), true)).toBeUndefined();
});

test("splits beside or under the terminal you're in, up to four in a group, listed by group", async () => {
  useUi.getState().showThread("t1");
  await mount(withTooltips(<Terminal machine="m1" thread="t1" />));
  await click(screen.getByRole("button", { name: /^Split Terminal Horizontally/ }));
  expect(FakeSocket.all).toHaveLength(2);
  expect(terminalLayout("t1", "m1").groups).toEqual([{ id: "group-term-1", terminals: ["term-1", "term-2"] }]);
  expect([...document.querySelectorAll("[data-terminal-id]")].map((e) => e.getAttribute("data-terminal-id"))).toEqual(["term-1", "term-2"]);
  const list = screen.getByRole("complementary", { name: "Terminals" });
  expect(list).toHaveTextContent("Side by side2");

  await click(screen.getByRole("button", { name: /^Split Terminal Vertically/ }));
  expect(terminalLayout("t1", "m1").groups[0]).toEqual({ id: "group-term-1", terminals: ["term-1", "term-2", "term-3"], split: "vertical" });
  expect(list).toHaveTextContent("Stacked3");
  await click(screen.getByRole("button", { name: /^Split Terminal Vertically/ }));
  expect(screen.getByRole("button", { name: "Split Terminal Horizontally (max 4 per group)" })).toHaveAttribute("aria-disabled", "true");
  await click(screen.getByRole("button", { name: "Split Terminal Horizontally (max 4 per group)" }));
  expect(FakeSocket.all).toHaveLength(4);

  // A new terminal is a group of its own, shown alone; its list header says so.
  await click(screen.getByRole("button", { name: /^New Terminal/ }));
  expect(document.querySelectorAll("[data-terminal-id]")).toHaveLength(1);
  expect(list).toHaveTextContent("Single1");
  await click(screen.getByRole("button", { name: "Terminal 2" }));
  expect(document.querySelectorAll("[data-terminal-id]")).toHaveLength(4);
  expect(FakeSocket.all).toHaveLength(5);
});

test("mod+D splits the terminal you're in, mod+Shift+D under it", async () => {
  useUi.getState().showThread("t1");
  await mount(withTooltips(<Terminal machine="m1" thread="t1" />));
  const split = navigator.platform.includes("Mac") ? {} : { altKey: true };
  await act(async () => void term().keys!(key("KeyD", { ...MOD, ...split })));
  expect(terminalLayout("t1", "m1").groups[0].terminals).toEqual(["term-1", "term-2"]);
  await act(async () => void term().keys!(key("KeyD", { ...MOD, ...split, shiftKey: true })));
  expect(terminalLayout("t1", "m1").groups[0]).toMatchObject({ terminals: ["term-1", "term-2", "term-3"], split: "vertical" });
  expect(terminalShortcut(key("KeyD", { ctrlKey: true }), false)).toBeUndefined();
  expect(terminalShortcut(key("KeyD", { metaKey: true }), true)).toBe("split");
});

test("closing a terminal at its prompt ends its shell; the last leaves a button for a new one", async () => {
  useUi.getState().showThread("t1");
  await mount(withTooltips(<Terminal machine="m1" thread="t1" />));
  const first = FakeSocket.last;
  await click(screen.getByRole("button", { name: /^New Terminal/ }));
  const second = FakeSocket.last;
  await click(screen.getByRole("button", { name: "Close Terminal 1" }));
  expect(first.readyState).toBe(3);
  expect(second.readyState).toBe(0);
  expect(terminalLayout("t1", "m1")).toEqual({ groups: [{ id: "group-term-2", terminals: ["term-2"] }], active: "term-2" });

  await click(screen.getByRole("button", { name: /^Close Terminal \(/ }));
  expect(second.readyState).toBe(3);
  expect(screen.getByText("No terminal sessions for this machine yet.")).toBeInTheDocument();
  await click(screen.getByRole("button", { name: /^New Terminal/ }));
  expect(FakeSocket.all).toHaveLength(3);
  expect(terminalLayout("t1", "m1").active).toBe("term-1");
});

test("closing one with a program running asks first", async () => {
  useUi.getState().showThread("t1");
  await mount(withTooltips(<Terminal machine="m1" thread="t1" />));
  const ws = FakeSocket.last;
  await opened(ws);
  await act(async () => void FakeSocket.last.onmessage?.({ data: "\x1b]6973;vim\x07" }));
  await act(async () => void term().keys!(key("KeyW", { ...MOD, altKey: true })));
  const dialog = await screen.findByRole("dialog");
  expect(dialog).toHaveTextContent('Close terminal "Terminal 1"?');
  expect(dialog).toHaveTextContent("vim is still running");
  await click(screen.getByRole("button", { name: "Cancel" }));
  expect(ws.readyState).toBe(1);

  // Back at the prompt, it closes without asking.
  await act(async () => void FakeSocket.last.onmessage?.({ data: "\x1b]6973;\x07" }));
  await act(async () => void term().keys!(key("KeyW", { ...MOD, altKey: true })));
  expect(ws.readyState).toBe(3);
});

test("a shell that exits says so and closes; a lost connection can be reconnected", async () => {
  useUi.getState().showThread("t1");
  await mount(withTooltips(<Terminal machine="m1" thread="t1" />));
  await click(screen.getByRole("button", { name: /^New Terminal/ }));
  const [lost, ended] = FakeSocket.all;
  await opened(lost);
  await opened(ended);
  await act(async () => lost.close());
  expect(terminalLayout("t1", "m1").groups).toHaveLength(2);

  await act(async () => ended.close(1000, "exited"));
  expect(term().written).toContain("\r\n[terminal] Process exited\r\n");
  await waitFor(() => expect(terminalLayout("t1", "m1").groups).toEqual([{ id: "group-term-1", terminals: ["term-1"] }]));
  expect(screen.getByTestId("terminal-status")).toHaveTextContent("closed");
  await click(screen.getByRole("button", { name: "Reconnect" }));
  expect(FakeSocket.all).toHaveLength(3);
});

test("a terminal is named for the program running in it, else its shell's title; the panel's tab for the one you're in", async () => {
  fakeApi({ "GET /v1/machines/:id": machine() });
  useUi.setState({ panel: { open: true, width: 540 } });
  useUi.getState().showThread("t1");
  useUi.getState().inspect("term", "m1");
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  await mount(
    <QueryClientProvider client={qc}>
      <TooltipProvider>
        <Inspector />
      </TooltipProvider>
    </QueryClientProvider>,
  );
  await screen.findByTestId("terminal-status");
  expect(screen.getByRole("tab", { name: "Terminal 1" })).toBeInTheDocument();
  await act(async () => FakeSocket.all[0].onmessage?.({ data: "\x1b]2;root@m1: /workspace\x07" }));
  expect(screen.getByRole("tab", { name: "root@m1: /workspace" })).toBeInTheDocument();
  await act(async () => void FakeSocket.all[0].onmessage?.({ data: "\x1b]6973;vim\x07" }));
  expect(screen.getByRole("tab", { name: "vim" })).toBeInTheDocument();

  await click(screen.getByRole("button", { name: /^New Terminal/ }));
  expect(screen.getByRole("tab", { name: "Terminal 2" })).toBeInTheDocument();
  const list = screen.getByRole("complementary", { name: "Terminals" });
  expect(list).toHaveTextContent("vim");
  expect(list).toHaveTextContent("Terminal 2");

  await act(async () => void FakeSocket.all[0].onmessage?.({ data: "\x1b]6973;\x07" }));
  expect(list).toHaveTextContent("root@m1: /workspace");
});

test("http(s) links open in a tab of their own", async () => {
  const open = vi.spyOn(window, "open").mockImplementation(() => null);
  await mount(withTooltips(<Terminal machine="m1" />));
  ghostty.link?.("https://example.com/a");
  expect(open).toHaveBeenCalledWith("https://example.com/a", "_blank", "noopener,noreferrer");
  openTerminalLink("javascript:alert(1)");
  expect(open).toHaveBeenCalledTimes(1);
  open.mockRestore();
});

test("Ctrl+L, and ⌘K on a Mac, clear the terminal", async () => {
  await mount(withTooltips(<Terminal machine="m1" />));
  const ws = FakeSocket.last;
  await opened(ws);
  expect(term().keys!(key("KeyL", { key: "l", ctrlKey: true } as Partial<KeyboardEvent>))).toBe(false);
  expect(new TextDecoder().decode(ws.sent[1] as Uint8Array)).toBe("\x0c");
  expect(isTerminalClearShortcut({ key: "k", metaKey: true, ctrlKey: false, altKey: false, shiftKey: false }, true)).toBe(true);
  expect(isTerminalClearShortcut({ key: "k", metaKey: true, ctrlKey: false, altKey: false, shiftKey: false }, false)).toBe(false);
  expect(isTerminalClearShortcut({ key: "l", metaKey: false, ctrlKey: true, altKey: false, shiftKey: true }, true)).toBe(false);
});

test("a right click has Copy, Paste, Select all and Jump to latest", async () => {
  const writeText = vi.fn(() => Promise.resolve());
  vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText, readText: () => Promise.resolve("pasted") } });
  await mount(withTooltips(<Terminal machine="m1" />));
  await opened(FakeSocket.last);
  const surface = document.querySelector("[data-terminal-id] > div")!;

  fireEvent.contextMenu(surface, { clientX: 10, clientY: 10 });
  expect(await screen.findByRole("menuitem", { name: "Copy" })).toHaveAttribute("aria-disabled", "true");
  expect(screen.queryByRole("menuitem", { name: "Add to chat" })).not.toBeInTheDocument();
  await click(screen.getByRole("menuitem", { name: "Paste" }));
  await waitFor(() => expect(term().calls).toContain("paste:pasted"));

  fireEvent.contextMenu(surface, { clientX: 10, clientY: 10 });
  await click(await screen.findByRole("menuitem", { name: "Select all" }));
  fireEvent.contextMenu(surface, { clientX: 10, clientY: 10 });
  await click(await screen.findByRole("menuitem", { name: "Jump to latest" }));
  await waitFor(() => expect(term().calls).toEqual(["paste:pasted", "selectAll", "scrollToBottom"]));

  term().selection = { text: "\nhello\r\n", start: 2, end: 2 };
  fireEvent.contextMenu(surface, { clientX: 10, clientY: 10 });
  await click(await screen.findByRole("menuitem", { name: "Copy" }));
  await waitFor(() => expect(writeText).toHaveBeenCalledWith("hello"));
  vi.unstubAllGlobals();
});

test("what you select can be added to the thread's draft", async () => {
  vi.stubGlobal("WebSocket", FakeSocket);
  useUi.getState().showThread("t1");
  useUi.getState().setDraft("t1", "Why does this fail?");
  await mount(withTooltips(<Terminal machine="m1" thread="t1" />));
  await opened(FakeSocket.last);
  const surface = document.querySelector("[data-terminal-id] > div")!;

  term().selection = { text: "make: *** [all] Error 1\nexit 2\n", start: 11, end: 12 };
  fireEvent.mouseUp(surface, { button: 0, clientX: 20, clientY: 20 });
  await click(await screen.findByRole("menuitem", { name: "Add to chat" }));
  expect(screen.queryByRole("menuitem", { name: "Paste" })).not.toBeInTheDocument();
  expect(useUi.getState().drafts.t1).toBe("Why does this fail?\n\nTerminal 1 lines 12-13:\n```\nmake: *** [all] Error 1\nexit 2\n```\n");
  expect(term().selection).toBeUndefined();
  expect(terminalContext("vim", { text: "x", lineStart: 3, lineEnd: 3 })).toBe("vim line 3:\n```\nx\n```\n");
  useUi.getState().setDraft("t1", "");
});

async function renderDrawer() {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return await mount(
    <QueryClientProvider client={qc}>
      <TooltipProvider>
        <TerminalDrawerToggle />
        <TerminalDrawer />
      </TooltipProvider>
    </QueryClientProvider>,
  );
}

const toggleKey = () => fireEvent.keyDown(window, { key: "j", code: "KeyJ", ...MOD });

test("mod+J or the header's button shows and hides the drawer of the thread's machine; its shells outlast it", async () => {
  fakeApi({ "GET /v1/machines": [machine()] });
  useUi.getState().showThread("t1");
  await renderDrawer();
  const toggle = await screen.findByRole("button", { name: "Toggle terminal drawer" });
  await waitFor(() => expect(toggle).toBeEnabled());
  expect(screen.queryByRole("complementary", { name: "Terminal drawer" })).not.toBeInTheDocument();

  toggleKey();
  expect(await screen.findByTestId("terminal-status")).toBeInTheDocument();
  expect(FakeSocket.last.url).toContain("/v1/machines/m1/terminal");
  const ws = FakeSocket.last;
  await opened(ws);
  expect(toggle).toHaveAttribute("aria-pressed", "true");

  // From inside the terminal too, as T3 Code's.
  fireEvent.keyDown(document.querySelector("[data-terminal-id]")!, { key: "j", code: "KeyJ", ...MOD });
  expect(screen.queryByRole("complementary", { name: "Terminal drawer" })).not.toBeInTheDocument();
  expect(ws.readyState).toBe(1);
  await click(toggle);
  await waitFor(() => expect(document.querySelector("[data-terminal-status]")).toHaveAttribute("data-terminal-status", "open"));
  expect(FakeSocket.all).toEqual([ws]);
  await act(async () => useUi.getState().showThread(undefined));
});

test("the drawer is resized by dragging its top edge, kept once you let go, within what there's room for", async () => {
  fakeApi({ "GET /v1/machines": [machine()] });
  useUi.getState().showThread("t1");
  useUi.getState().setDrawer({ open: true });
  await renderDrawer();
  const drawer = await screen.findByRole("complementary", { name: "Terminal drawer" });
  expect(drawer.style.height).toBe("var(--terminal-drawer-drag-height, 280px)");
  const edge = screen.getByRole("separator", { name: "Resize the terminal drawer" });
  edge.setPointerCapture = () => {};
  edge.hasPointerCapture = () => true;
  edge.releasePointerCapture = () => {};
  fireEvent.pointerDown(edge, { button: 0, pointerId: 1, clientY: 500 });
  fireEvent.pointerMove(edge, { pointerId: 1, clientY: 400 });
  expect(drawer.style.getPropertyValue("--terminal-drawer-drag-height")).toBe("380px");
  expect(drawerOf(useUi.getState()).height).toBe(280);
  fireEvent.pointerUp(edge, { pointerId: 1, clientY: 400 });
  expect(drawerOf(useUi.getState()).height).toBe(380);
  expect(drawer.style.height).toBe("var(--terminal-drawer-drag-height, 380px)");

  // No less than 180px; no more than three quarters of the window.
  fireEvent.pointerDown(edge, { button: 0, pointerId: 2, clientY: 400 });
  fireEvent.pointerMove(edge, { pointerId: 2, clientY: 900 });
  fireEvent.pointerUp(edge, { pointerId: 2 });
  expect(drawerOf(useUi.getState()).height).toBe(MIN_DRAWER_HEIGHT);
  expect(clampDrawerHeight(5000, drawerMaxHeight(1000))).toBe(750);
  expect(drawerMaxHeight(1000, 600)).toBe(360);
  await act(async () => useUi.getState().showThread(undefined));
});

test("with several machines, the drawer has a picker; one that's stopped can be resumed", async () => {
  const api = fakeApi({
    "GET /v1/machines": [machine(), machine({ id: "m2", name: "docs", state: "stopped", desired_state: "stopped" })],
    "POST /v1/machines/:id/resume": {},
  });
  useUi.getState().showThread("t1");
  useUi.setState({ inspector: { tab: null, machine: "m2" } });
  useUi.getState().setDrawer({ open: true });
  await renderDrawer();
  // The machine shown isn't running: the running one.
  const pick = await screen.findByRole("button", { name: "Terminal machine: auth-repro" });
  expect(FakeSocket.last.url).toContain("/v1/machines/m1/terminal");
  await click(pick);
  await click(await screen.findByRole("menuitem", { name: /docs/ }));
  expect(await screen.findByText("docs is stopped.")).toBeInTheDocument();
  expect(drawerOf(useUi.getState()).machine).toBe("m2");
  await click(screen.getByRole("button", { name: "Resume" }));
  await waitFor(() => expect(api.find("POST", "/v1/machines/m2/resume")).toHaveLength(1));
  await act(async () => useUi.getState().showThread(undefined));
});

test("outside threads, the drawer is the machine shown's; with none, mod+J does nothing", async () => {
  fakeApi({ "GET /v1/machines/:id": machine({ thread: null }) });
  useUi.setState({ inspector: { tab: null } });
  await renderDrawer();
  const toggle = screen.getByRole("button", { name: "Toggle terminal drawer" });
  expect(toggle).toBeDisabled();
  toggleKey();
  expect(drawerOf(useUi.getState()).open).toBe(false);

  await act(async () => useUi.getState().openDrawer("m1"));
  expect(await screen.findByTestId("terminal-status")).toBeInTheDocument();
  expect(useUi.getState().inspector.machine).toBe("m1");
});

test("the font size is Settings → Interface's, and follows it", async () => {
  useUi.getState().setTerminalFontSize(15);
  await mount(withTooltips(<Terminal machine="m1" />));
  expect(term().created).toMatchObject({ font: { size: 15 } });
  await act(async () => useUi.getState().setTerminalFontSize(9));
  await waitFor(() => expect(ghostty.options.fontSize).toBe(9));
  useUi.getState().setTerminalFontSize(12);
});
