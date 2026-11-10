import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { beforeEach, expect, test, vi } from "vitest";
import { useUi } from "@/lib/store";
import { closeTerminals, terminalLayout } from "@/lib/terminals";
import { fakeApi, machine } from "@/test/fake-api";
import { Inspector } from "./inspector";
import { Terminal, terminalShortcut, terminalUrl } from "./terminal";
import { TooltipProvider } from "./ui/tooltip";

// xterm needs a canvas; the test drives a stand-in with the same surface.
type FakeTerm = {
  written: unknown[];
  data?: (d: string) => void;
  keys?: (e: KeyboardEvent) => boolean;
  created: Record<string, unknown>;
  options: Record<string, unknown>;
  focused: number;
  osc: Record<number, (data: string) => boolean>;
  title?: (title: string) => void;
};
const xterm = vi.hoisted(() => ({ all: [] as FakeTerm[], options: {} as Record<string, unknown> }));
const term = () => xterm.all[xterm.all.length - 1];
vi.mock("@xterm/xterm", () => ({
  Terminal: class {
    rows = 30;
    cols = 100;
    t: FakeTerm;
    constructor(options: Record<string, unknown>) {
      this.t = { written: [], created: options, options: xterm.options, focused: 0, osc: {} };
      xterm.all.push(this.t);
    }
    get options() {
      return this.t.options;
    }
    loadAddon() {}
    open() {}
    focus() {
      this.t.focused++;
    }
    dispose() {}
    write(d: unknown) {
      this.t.written.push(d);
    }
    attachCustomKeyEventHandler(fn: (e: KeyboardEvent) => boolean) {
      this.t.keys = fn;
    }
    onData(fn: (d: string) => void) {
      this.t.data = fn;
      return { dispose() {} };
    }
    onResize() {
      return { dispose() {} };
    }
    onTitleChange(fn: (title: string) => void) {
      this.t.title = fn;
      return { dispose() {} };
    }
    parser = {
      registerOscHandler: (ident: number, fn: (data: string) => boolean) => {
        this.t.osc[ident] = fn;
        return { dispose() {} };
      },
    };
  },
}));
vi.mock("@xterm/addon-fit", () => ({ FitAddon: class { fit() {} } }));
vi.mock("@xterm/xterm/css/xterm.css", () => ({}));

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
  closeTerminals(() => false);
  xterm.all = [];
  xterm.options = {};
  FakeSocket.all = [];
  vi.stubGlobal("WebSocket", FakeSocket);
  useUi.setState({ tabs: [{ id: "term", kind: "term" }], inspector: { tab: "term", machine: "m1" } });
});

const opened = (ws: FakeSocket) =>
  act(() => {
    ws.readyState = 1;
    ws.onopen?.();
  });

const withTooltips = (node: ReactNode) => <TooltipProvider>{node}</TooltipProvider>;

const MOD = /Mac|iPhone|iPad/.test(navigator.platform) ? { metaKey: true } : { ctrlKey: true };

const key = (code: string, mods: Partial<KeyboardEvent> = {}) =>
  ({ type: "keydown", code, metaKey: false, ctrlKey: false, altKey: false, shiftKey: false, repeat: false, preventDefault() {}, stopPropagation() {}, ...mods }) as KeyboardEvent;

test("the shell outlives its view, and ends when its thread is left", () => {
  useUi.getState().showThread("t1");
  const first = render(withTooltips(<Terminal machine="m1" thread="t1" />));
  const ws = FakeSocket.last;
  opened(ws);
  first.unmount();
  expect(ws.readyState).toBe(1);

  render(withTooltips(<Terminal machine="m1" thread="t1" />));
  expect(FakeSocket.all).toEqual([ws]);
  expect(document.querySelector("[data-terminal-status]")).toHaveAttribute("data-terminal-status", "open");

  act(() => useUi.getState().showThread("t2"));
  expect(ws.readyState).toBe(3);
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
  render(
    <QueryClientProvider client={qc}>
      <TooltipProvider>
        <Panel />
      </TooltipProvider>
    </QueryClientProvider>,
  );
  await screen.findByTestId("terminal-status");
  expect(FakeSocket.all).toHaveLength(1);
  opened(FakeSocket.last);

  act(() => useUi.getState().inspect("machine"));
  expect(document.querySelector("[data-terminal-status]")).toBeNull();
  fireEvent.click(screen.getByRole("tab", { name: "Terminal 1" }));
  act(() => useUi.getState().togglePanel());
  act(() => useUi.getState().togglePanel());
  await waitFor(() => expect(document.querySelector("[data-terminal-status]")).toHaveAttribute("data-terminal-status", "open"));
  expect(FakeSocket.all).toHaveLength(1);
  expect(FakeSocket.last.readyState).toBe(1);
});

test("connects on the page's origin, resizes, types and prints", async () => {
  render(withTooltips(<Terminal machine="m1" />));
  const ws = FakeSocket.last;
  expect(ws.url).toBe(`ws://${window.location.host}/v1/machines/m1/terminal?rows=30&cols=100`);
  expect(ws.binaryType).toBe("arraybuffer");
  expect(screen.getByTestId("terminal-status")).toHaveTextContent("connecting");

  opened(ws);
  expect(screen.queryByTestId("terminal-status")).not.toBeInTheDocument();
  expect(ws.sent[0]).toBe(JSON.stringify({ type: "resize", rows: 30, cols: 100 }));

  term().data?.("ls\r");
  expect(new TextDecoder().decode(ws.sent[1] as Uint8Array)).toBe("ls\r");

  const out = new TextEncoder().encode("README.md\r\n").buffer;
  ws.onmessage?.({ data: out });
  expect(new TextDecoder().decode(term().written[0] as Uint8Array)).toBe("README.md\r\n");

  act(() => ws.close());
  expect(screen.getByTestId("terminal-status")).toHaveTextContent("closed");
  fireEvent.click(screen.getByRole("button", { name: "Reconnect" }));
  expect(FakeSocket.last).not.toBe(ws);
});

test("draws in the --terminal-* colors and follows the app's theme", async () => {
  useUi.setState({ theme: "dark" });
  render(withTooltips(<Terminal machine="m1" />));
  expect(term().created).toMatchObject({ fontSize: 12, cursorBlink: true });
  // jsdom has no canvas to resolve CSS colors: the dark fallbacks.
  expect((term().created.theme as Record<string, string>).background).toBe("rgb(0, 0, 0)");
  act(() => useUi.setState({ theme: "light" }));
  await waitFor(() => expect((xterm.options.theme as Record<string, string> | undefined)?.background).toBe("rgb(252, 252, 252)"));
});

test("uses wss behind HTTPS", () => {
  expect(terminalUrl("m1", 24, 80, { protocol: "https:", host: "anastro.example.com" } as Location)).toBe(
    "wss://anastro.example.com/v1/machines/m1/terminal?rows=24&cols=80",
  );
});

test("+ opens another terminal, its own shell, listed beside the first to switch between", () => {
  useUi.getState().showThread("t1");
  render(withTooltips(<Terminal machine="m1" thread="t1" />));
  const first = FakeSocket.last;
  opened(first);
  expect(screen.queryByRole("complementary", { name: "Terminals" })).not.toBeInTheDocument();

  fireEvent.click(screen.getByRole("button", { name: /^New Terminal/ }));
  expect(FakeSocket.all).toHaveLength(2);
  const second = FakeSocket.last;
  expect(second).not.toBe(first);
  expect(first.readyState).toBe(1);
  const list = screen.getByRole("complementary", { name: "Terminals" });
  expect(list).toHaveTextContent("Terminal 1");
  expect(list).toHaveTextContent("Terminal 2");
  expect(screen.getByRole("button", { name: "Terminal 2" })).toHaveAttribute("aria-current", "true");

  fireEvent.click(screen.getByRole("button", { name: "Terminal 1" }));
  expect(terminalLayout("t1", "m1").active).toBe("term-1");
  expect(FakeSocket.all).toHaveLength(2);
  expect(document.querySelector("[data-terminal-id]")).toHaveAttribute("data-terminal-id", "term-1");
});

test("mod+Alt+N in a terminal opens another; other keys are the shell's", () => {
  useUi.getState().showThread("t1");
  render(withTooltips(<Terminal machine="m1" thread="t1" />));
  const keys = term().keys!;
  expect(keys(key("KeyN", { ...MOD }))).toBe(true);
  expect(FakeSocket.all).toHaveLength(1);
  let handled: boolean | undefined;
  act(() => void (handled = keys(key("KeyN", { ...MOD, altKey: true }))));
  expect(handled).toBe(false);
  expect(FakeSocket.all).toHaveLength(2);
  expect(terminalLayout("t1", "m1").active).toBe("term-2");
});

test("the terminal's shortcuts take mod as the platform has it", () => {
  expect(terminalShortcut(key("KeyN", { metaKey: true, altKey: true }), true)).toBe("new");
  expect(terminalShortcut(key("KeyN", { ctrlKey: true, altKey: true }), true)).toBeUndefined();
  expect(terminalShortcut(key("KeyN", { ctrlKey: true, altKey: true }), false)).toBe("new");
  expect(terminalShortcut(key("KeyN", { metaKey: true }), true)).toBeUndefined();
});

test("splits beside or under the terminal you're in, up to four in a group, listed by group", () => {
  useUi.getState().showThread("t1");
  render(withTooltips(<Terminal machine="m1" thread="t1" />));
  fireEvent.click(screen.getByRole("button", { name: /^Split Terminal Horizontally/ }));
  expect(FakeSocket.all).toHaveLength(2);
  expect(terminalLayout("t1", "m1").groups).toEqual([{ id: "group-term-1", terminals: ["term-1", "term-2"] }]);
  expect([...document.querySelectorAll("[data-terminal-id]")].map((e) => e.getAttribute("data-terminal-id"))).toEqual(["term-1", "term-2"]);
  const list = screen.getByRole("complementary", { name: "Terminals" });
  expect(list).toHaveTextContent("Side by side2");

  fireEvent.click(screen.getByRole("button", { name: /^Split Terminal Vertically/ }));
  expect(terminalLayout("t1", "m1").groups[0]).toEqual({ id: "group-term-1", terminals: ["term-1", "term-2", "term-3"], split: "vertical" });
  expect(list).toHaveTextContent("Stacked3");
  fireEvent.click(screen.getByRole("button", { name: /^Split Terminal Vertically/ }));
  expect(screen.getByRole("button", { name: "Split Terminal Horizontally (max 4 per group)" })).toHaveAttribute("aria-disabled", "true");
  fireEvent.click(screen.getByRole("button", { name: "Split Terminal Horizontally (max 4 per group)" }));
  expect(FakeSocket.all).toHaveLength(4);

  // A new terminal is a group of its own, shown alone; its list header says so.
  fireEvent.click(screen.getByRole("button", { name: /^New Terminal/ }));
  expect(document.querySelectorAll("[data-terminal-id]")).toHaveLength(1);
  expect(list).toHaveTextContent("Single1");
  fireEvent.click(screen.getByRole("button", { name: "Terminal 2" }));
  expect(document.querySelectorAll("[data-terminal-id]")).toHaveLength(4);
  expect(FakeSocket.all).toHaveLength(5);
});

test("mod+D splits the terminal you're in, mod+Shift+D under it", () => {
  useUi.getState().showThread("t1");
  render(withTooltips(<Terminal machine="m1" thread="t1" />));
  const split = navigator.platform.includes("Mac") ? {} : { altKey: true };
  act(() => void term().keys!(key("KeyD", { ...MOD, ...split })));
  expect(terminalLayout("t1", "m1").groups[0].terminals).toEqual(["term-1", "term-2"]);
  act(() => void term().keys!(key("KeyD", { ...MOD, ...split, shiftKey: true })));
  expect(terminalLayout("t1", "m1").groups[0]).toMatchObject({ terminals: ["term-1", "term-2", "term-3"], split: "vertical" });
  expect(terminalShortcut(key("KeyD", { ctrlKey: true }), false)).toBeUndefined();
  expect(terminalShortcut(key("KeyD", { metaKey: true }), true)).toBe("split");
});

test("closing a terminal at its prompt ends its shell; the last leaves a button for a new one", () => {
  useUi.getState().showThread("t1");
  render(withTooltips(<Terminal machine="m1" thread="t1" />));
  const first = FakeSocket.last;
  fireEvent.click(screen.getByRole("button", { name: /^New Terminal/ }));
  const second = FakeSocket.last;
  fireEvent.click(screen.getByRole("button", { name: "Close Terminal 1" }));
  expect(first.readyState).toBe(3);
  expect(second.readyState).toBe(0);
  expect(terminalLayout("t1", "m1")).toEqual({ groups: [{ id: "group-term-2", terminals: ["term-2"] }], active: "term-2" });

  fireEvent.click(screen.getByRole("button", { name: /^Close Terminal \(/ }));
  expect(second.readyState).toBe(3);
  expect(screen.getByText("No terminal sessions for this machine yet.")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: /^New Terminal/ }));
  expect(FakeSocket.all).toHaveLength(3);
  expect(terminalLayout("t1", "m1").active).toBe("term-1");
});

test("closing one with a program running asks first", async () => {
  useUi.getState().showThread("t1");
  render(withTooltips(<Terminal machine="m1" thread="t1" />));
  const ws = FakeSocket.last;
  opened(ws);
  act(() => void term().osc[6973]("vim"));
  act(() => void term().keys!(key("KeyW", { ...MOD, altKey: true })));
  const dialog = await screen.findByRole("dialog");
  expect(dialog).toHaveTextContent('Close terminal "Terminal 1"?');
  expect(dialog).toHaveTextContent("vim is still running");
  fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
  expect(ws.readyState).toBe(1);

  // Back at the prompt, it closes without asking.
  act(() => void term().osc[6973](""));
  act(() => void term().keys!(key("KeyW", { ...MOD, altKey: true })));
  expect(ws.readyState).toBe(3);
});

test("a shell that exits says so and closes; a lost connection can be reconnected", async () => {
  useUi.getState().showThread("t1");
  render(withTooltips(<Terminal machine="m1" thread="t1" />));
  fireEvent.click(screen.getByRole("button", { name: /^New Terminal/ }));
  const [lost, ended] = FakeSocket.all;
  opened(lost);
  opened(ended);
  act(() => lost.close());
  expect(terminalLayout("t1", "m1").groups).toHaveLength(2);

  act(() => ended.close(1000, "exited"));
  expect(term().written).toContain("\r\n[terminal] Process exited\r\n");
  await waitFor(() => expect(terminalLayout("t1", "m1").groups).toEqual([{ id: "group-term-1", terminals: ["term-1"] }]));
  expect(screen.getByTestId("terminal-status")).toHaveTextContent("closed");
  fireEvent.click(screen.getByRole("button", { name: "Reconnect" }));
  expect(FakeSocket.all).toHaveLength(3);
});

test("a terminal is named for the program running in it, else its shell's title; the panel's tab for the one you're in", async () => {
  fakeApi({ "GET /v1/machines/:id": machine() });
  useUi.setState({ panel: { open: true, width: 540 } });
  useUi.getState().showThread("t1");
  useUi.getState().inspect("term", "m1");
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={qc}>
      <TooltipProvider>
        <Inspector />
      </TooltipProvider>
    </QueryClientProvider>,
  );
  await screen.findByTestId("terminal-status");
  const first = term();
  expect(screen.getByRole("tab", { name: "Terminal 1" })).toBeInTheDocument();
  act(() => first.title?.("root@m1: /workspace"));
  expect(screen.getByRole("tab", { name: "root@m1: /workspace" })).toBeInTheDocument();
  act(() => void first.osc[6973]("vim"));
  expect(screen.getByRole("tab", { name: "vim" })).toBeInTheDocument();

  fireEvent.click(screen.getByRole("button", { name: /^New Terminal/ }));
  expect(screen.getByRole("tab", { name: "Terminal 2" })).toBeInTheDocument();
  const list = screen.getByRole("complementary", { name: "Terminals" });
  expect(list).toHaveTextContent("vim");
  expect(list).toHaveTextContent("Terminal 2");

  act(() => void first.osc[6973](""));
  expect(list).toHaveTextContent("root@m1: /workspace");
});
