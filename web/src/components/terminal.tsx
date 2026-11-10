import { FitAddon } from "@xterm/addon-fit";
import { Terminal as XTerm } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import { useEffect, useRef, useState } from "react";
import { Button } from "./ui/button";

type Status = "connecting" | "open" | "closed";

/** `ws(s)://` for the machine's terminal on the page's own origin, where the session cookie goes. */
export function terminalUrl(machine: string, rows: number, cols: number, loc: Location = window.location): string {
  const proto = loc.protocol === "https:" ? "wss:" : "ws:";
  return `${proto}//${loc.host}/v1/machines/${machine}/terminal?rows=${rows}&cols=${cols}`;
}

/**
 * A login shell in a machine (§15.3), over apid's WebSocket: keystrokes go as
 * binary messages, resizes as `{"type":"resize"}` text, output comes back binary.
 */
export function Terminal({ machine }: { machine: string }) {
  const el = useRef<HTMLDivElement>(null);
  const [status, setStatus] = useState<Status>("connecting");
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    const term = new XTerm({
      fontFamily: '"Geist Mono Variable", ui-monospace, monospace',
      fontSize: 12,
      cursorBlink: true,
      theme: { background: "#1c1c1c" },
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(el.current!);
    try {
      fit.fit();
    } catch {
      // Not laid out yet (hidden tab, tests): keep xterm's default size.
    }
    setStatus("connecting");
    const ws = new WebSocket(terminalUrl(machine, term.rows, term.cols));
    ws.binaryType = "arraybuffer";
    const encoder = new TextEncoder();
    const resize = () => {
      if (ws.readyState === WebSocket.OPEN)
        ws.send(JSON.stringify({ type: "resize", rows: term.rows, cols: term.cols }));
    };
    ws.onopen = () => {
      setStatus("open");
      resize();
      term.focus();
    };
    ws.onmessage = (e) => term.write(typeof e.data === "string" ? e.data : new Uint8Array(e.data as ArrayBuffer));
    ws.onclose = () => setStatus("closed");
    const input = term.onData((d) => {
      if (ws.readyState === WebSocket.OPEN) ws.send(encoder.encode(d));
    });
    const resized = term.onResize(resize);
    const observer = typeof ResizeObserver === "undefined" ? undefined : new ResizeObserver(() => {
      try {
        fit.fit();
      } catch {
        // Detached while resizing.
      }
    });
    observer?.observe(el.current!);
    return () => {
      observer?.disconnect();
      input.dispose();
      resized.dispose();
      ws.close();
      term.dispose();
    };
  }, [machine, attempt]);

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex items-center justify-between px-2 py-1 text-xs text-muted-foreground">
        <span data-testid="terminal-status">{status === "open" ? "connected" : status}</span>
        {status === "closed" && (
          <Button variant="outline" size="xs" onClick={() => setAttempt((n) => n + 1)}>
            Reconnect
          </Button>
        )}
      </div>
      <div ref={el} className="min-h-0 flex-1 bg-[#1c1c1c] p-1" />
    </div>
  );
}
