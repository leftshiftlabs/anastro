import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { useUi } from "@/lib/store";
import { runInTerminal } from "@/lib/terminals";
import { fakeApi, machine } from "@/test/fake-api";
import { Inspector } from "./inspector";
import { Terminal, terminalUrl } from "./terminal";
import { TooltipProvider } from "./ui/tooltip";

// xterm needs a canvas; the test drives a stand-in with the same surface.
const term = vi.hoisted(() => ({
  written: [] as unknown[],
  data: undefined as ((d: string) => void) | undefined,
  created: undefined as Record<string, unknown> | undefined,
  options: {} as Record<string, unknown>,
}));
vi.mock("@xterm/xterm", () => ({
  Terminal: class {
    rows = 30;
    cols = 100;
    options = term.options;
    constructor(options: Record<string, unknown>) {
      term.created = options;
    }
    loadAddon() {}
    open() {}
    focus() {}
    dispose() {}
    write(d: unknown) {
      term.written.push(d);
    }
    onData(fn: (d: string) => void) {
      term.data = fn;
      return { dispose() {} };
    }
    onResize() {
      return { dispose() {} };
    }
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
  onclose?: () => void;
  constructor(readonly url: string) {
    FakeSocket.last = this;
    FakeSocket.all.push(this);
  }
  send(d: unknown) {
    this.sent.push(d);
  }
  close() {
    this.readyState = 3;
    this.onclose?.();
  }
}

beforeEach(() => {
  term.written = [];
  term.options = {};
  FakeSocket.all = [];
  vi.stubGlobal("WebSocket", FakeSocket);
  useUi.setState({ tabs: [{ id: "term", kind: "term" }], inspector: { tab: "term", machine: "m1" } });
});

const opened = (ws: FakeSocket) =>
  act(() => {
    ws.readyState = 1;
    ws.onopen?.();
  });

test("the shell outlives its view, and ends when its thread is left", () => {
  useUi.getState().showThread("t1");
  const first = render(<Terminal machine="m1" thread="t1" />);
  const ws = FakeSocket.last;
  opened(ws);
  first.unmount();
  expect(ws.readyState).toBe(1);

  render(<Terminal machine="m1" thread="t1" />);
  expect(FakeSocket.all).toEqual([ws]);
  expect(screen.getByTestId("terminal-status")).toHaveTextContent("connected");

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
  expect(screen.queryByTestId("terminal-status")).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("tab", { name: "Terminal" }));
  act(() => useUi.getState().togglePanel());
  act(() => useUi.getState().togglePanel());
  expect(await screen.findByTestId("terminal-status")).toHaveTextContent("connected");
  expect(FakeSocket.all).toHaveLength(1);
  expect(FakeSocket.last.readyState).toBe(1);
});

test("connects on the page's origin, resizes, types and prints", async () => {
  render(<Terminal machine="m1" />);
  const ws = FakeSocket.last;
  expect(ws.url).toBe(`ws://${window.location.host}/v1/machines/m1/terminal?rows=30&cols=100`);
  expect(ws.binaryType).toBe("arraybuffer");

  act(() => {
    ws.readyState = 1;
    ws.onopen?.();
  });
  expect(screen.getByTestId("terminal-status")).toHaveTextContent("connected");
  expect(ws.sent[0]).toBe(JSON.stringify({ type: "resize", rows: 30, cols: 100 }));

  term.data?.("ls\r");
  expect(new TextDecoder().decode(ws.sent[1] as Uint8Array)).toBe("ls\r");

  const out = new TextEncoder().encode("README.md\r\n").buffer;
  ws.onmessage?.({ data: out });
  expect(new TextDecoder().decode(term.written[0] as Uint8Array)).toBe("README.md\r\n");

  act(() => ws.close());
  fireEvent.click(screen.getByRole("button", { name: "Reconnect" }));
  expect(FakeSocket.last).not.toBe(ws);
});

test("draws in the --terminal-* colors and follows the app's theme", async () => {
  useUi.setState({ theme: "dark" });
  render(<Terminal machine="m1" />);
  expect(term.created).toMatchObject({ fontSize: 12, cursorBlink: true });
  // jsdom has no canvas to resolve CSS colors: the dark fallbacks.
  expect((term.created?.theme as Record<string, string>).background).toBe("rgb(0, 0, 0)");
  act(() => useUi.setState({ theme: "light" }));
  await waitFor(() => expect((term.options.theme as Record<string, string> | undefined)?.background).toBe("rgb(252, 252, 252)"));
});

test("a command run before the shell starts or connects is typed once it does", () => {
  useUi.getState().showThread("t9");
  runInTerminal("t9", "m1", "pnpm test");
  render(<Terminal machine="m1" thread="t9" />);
  const ws = FakeSocket.last;
  expect(ws.sent).toHaveLength(0);
  opened(ws);
  const typed = () => ws.sent.filter((d) => typeof d !== "string").map((d) => new TextDecoder().decode(d as Uint8Array));
  expect(typed()).toEqual(["pnpm test\r"]);
  // Connected, straight away.
  runInTerminal("t9", "m1", "ls");
  expect(typed()).toEqual(["pnpm test\r", "ls\r"]);
  act(() => useUi.getState().showThread(undefined));
});

test("uses wss behind HTTPS", () => {
  expect(terminalUrl("m1", 24, 80, { protocol: "https:", host: "anastro.example.com" } as Location)).toBe(
    "wss://anastro.example.com/v1/machines/m1/terminal?rows=24&cols=80",
  );
});
