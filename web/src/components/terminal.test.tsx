import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { useUi } from "@/lib/store";
import { Terminal, terminalUrl } from "./terminal";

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
  readyState = 0;
  binaryType = "blob";
  sent: unknown[] = [];
  onopen?: () => void;
  onmessage?: (e: { data: unknown }) => void;
  onclose?: () => void;
  constructor(readonly url: string) {
    FakeSocket.last = this;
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
  vi.stubGlobal("WebSocket", FakeSocket);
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

test("uses wss behind HTTPS", () => {
  expect(terminalUrl("m1", 24, 80, { protocol: "https:", host: "anastro.example.com" } as Location)).toBe(
    "wss://anastro.example.com/v1/machines/m1/terminal?rows=24&cols=80",
  );
});
