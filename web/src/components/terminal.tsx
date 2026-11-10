import { FitAddon } from "@xterm/addon-fit";
import { type ITheme, Terminal as XTerm } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import { RotateCw } from "lucide-react";
import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { useUi } from "@/lib/store";
import { terminalSession } from "@/lib/terminals";
import { cn } from "@/lib/utils";
import { Tooltip, TooltipPopup, TooltipTrigger } from "./ui/tooltip";

type Status = "connecting" | "open" | "closed";

/** `ws(s)://` for the machine's terminal on the page's own origin, where the session cookie goes. */
export function terminalUrl(machine: string, rows: number, cols: number, loc: Location = window.location): string {
  const proto = loc.protocol === "https:" ? "wss:" : "ws:";
  return `${proto}//${loc.host}/v1/machines/${machine}/terminal?rows=${rows}&cols=${cols}`;
}

// T3 Code's terminal palettes (MIT; see THIRD_PARTY_NOTICES.md), VS Code's ANSI colors.
const PALETTES = {
  light: ["#000000", "#cd3131", "#107c10", "#949800", "#0451a5", "#bc05bc", "#0598bc", "#555555", "#666666", "#cd3131", "#14ce14", "#b5ba00", "#0451a5", "#bc05bc", "#0598bc", "#a5a5a5"],
  dark: ["#000000", "#cd3131", "#0dbc79", "#e5e510", "#2472c8", "#bc3fbc", "#11a8cd", "#e5e5e5", "#666666", "#f14c4c", "#23d18b", "#f5f543", "#3b8eea", "#d670d6", "#29b8db", "#e5e5e5"],
};
const ANSI = ["black", "red", "green", "yellow", "blue", "magenta", "cyan", "white"] as const;

/** A CSS color (oklch, color-mix, …) as `rgba()`, which xterm parses; the fallback where there's no canvas. */
function rgba(value: string, fallback: string): string {
  const ctx = (() => {
    try {
      return document.createElement("canvas").getContext("2d", { willReadFrequently: true });
    } catch {
      return null;
    }
  })();
  if (!ctx || !value.trim()) return fallback;
  ctx.fillStyle = fallback;
  ctx.fillStyle = value.trim();
  ctx.fillRect(0, 0, 1, 1);
  const [r, g, b, a] = ctx.getImageData(0, 0, 1, 1).data;
  return `rgba(${r}, ${g}, ${b}, ${+(a / 255).toFixed(3)})`;
}

/** The `--terminal-*` tokens where the terminal sits, as xterm's theme. */
export function terminalTheme(el: HTMLElement | null, dark: boolean): ITheme {
  const styles = getComputedStyle(el ?? document.documentElement);
  const v = (name: string) => styles.getPropertyValue(name);
  const palette = PALETTES[dark ? "dark" : "light"];
  const colors: Record<string, string> = {};
  ANSI.forEach((name, i) => {
    colors[name] = palette[i];
    colors[`bright${name[0].toUpperCase()}${name.slice(1)}`] = palette[i + 8];
  });
  return {
    ...colors,
    background: rgba(v("--terminal-background"), dark ? "rgb(0, 0, 0)" : "rgb(252, 252, 252)"),
    foreground: rgba(v("--terminal-foreground"), dark ? "rgb(237, 241, 247)" : "rgb(28, 33, 41)"),
    cursor: rgba(v("--terminal-cursor"), dark ? "rgb(180, 203, 255)" : "rgb(38, 56, 78)"),
    selectionBackground: rgba(v("--terminal-selection-background"), dark ? "rgba(180, 203, 255, 0.25)" : "rgba(37, 63, 99, 0.2)"),
  };
}

/**
 * A login shell in a machine over apid's WebSocket: keystrokes go as binary
 * messages, resizes as `{"type":"resize"}` text, output comes back binary.
 * It and its xterm outlive the view that shows it (see `lib/terminals`).
 */
class Session {
  readonly host = document.createElement("div");
  readonly term: XTerm;
  status: Status = "connecting";
  private readonly fit = new FitAddon();
  private ws?: WebSocket;
  private readonly listeners = new Set<() => void>();
  private readonly encoder = new TextEncoder();

  constructor(
    private readonly machine: string,
    parent: HTMLElement,
  ) {
    this.host.className = "h-full w-full";
    parent.appendChild(this.host);
    const mono = getComputedStyle(document.documentElement).getPropertyValue("--font-mono").trim();
    this.term = new XTerm({
      fontFamily: mono || "ui-monospace, monospace",
      fontSize: 12,
      lineHeight: 1.2,
      cursorBlink: true,
      scrollback: 5_000,
      theme: terminalTheme(parent, useUi.getState().theme === "dark"),
    });
    this.term.loadAddon(this.fit);
    this.term.open(this.host);
    this.refit();
    this.term.onData((d) => {
      if (this.ws?.readyState === WebSocket.OPEN) this.ws.send(this.encoder.encode(d));
    });
    this.term.onResize(() => this.resize());
    this.connect();
  }

  connect() {
    if (this.ws) {
      this.ws.onclose = null;
      this.ws.close();
    }
    this.set("connecting");
    const ws = new WebSocket(terminalUrl(this.machine, this.term.rows, this.term.cols));
    this.ws = ws;
    ws.binaryType = "arraybuffer";
    ws.onopen = () => {
      this.set("open");
      this.resize();
      if (this.queued) ws.send(this.encoder.encode(this.queued));
      this.queued = "";
      if (this.host.isConnected) this.term.focus();
    };
    ws.onmessage = (e) => this.term.write(typeof e.data === "string" ? e.data : new Uint8Array(e.data as ArrayBuffer));
    ws.onclose = () => this.set("closed");
  }

  /** Keystrokes typed before the shell connected. */
  private queued = "";

  /** Send keystrokes, as if typed: now, or once it's connected. */
  type(input: string) {
    if (this.ws?.readyState === WebSocket.OPEN) this.ws.send(this.encoder.encode(input));
    else this.queued += input;
  }

  /** Show it in `parent`, sized to it. */
  attach(parent: HTMLElement) {
    if (this.host.parentElement !== parent) parent.appendChild(this.host);
    this.refit();
    if (this.status === "open") this.term.focus();
  }

  detach() {
    this.host.remove();
  }

  refit() {
    try {
      this.fit.fit();
    } catch {
      // Not laid out yet (hidden tab, tests): keep xterm's size.
    }
  }

  subscribe = (fn: () => void) => {
    this.listeners.add(fn);
    return () => void this.listeners.delete(fn);
  };

  /** Ended (its thread left, or its machine gone) while a view may still show it. */
  disposed = false;

  dispose() {
    if (this.ws) {
      this.ws.onclose = null;
      this.ws.close();
    }
    this.term.dispose();
    this.host.remove();
    this.disposed = true;
    this.set("closed");
  }

  private set(status: Status) {
    this.status = status;
    for (const fn of this.listeners) fn();
  }

  private resize() {
    if (this.ws?.readyState === WebSocket.OPEN)
      this.ws.send(JSON.stringify({ type: "resize", rows: this.term.rows, cols: this.term.cols }));
  }
}

const idle = () => () => {};

/**
 * A machine's shell on a thread (§15.3), drawn as T3 Code's terminal surface
 * in the `--terminal-*` colors. Unmounting it (another tab, the panel hidden)
 * keeps the shell; showing it again picks it up where it was.
 */
export function Terminal({ machine, thread }: { machine: string; thread?: string }) {
  const el = useRef<HTMLDivElement>(null);
  const [session, setSession] = useState<Session | null>(null);
  const [attempt, setAttempt] = useState(0);
  const status = useSyncExternalStore(session?.subscribe ?? idle, () => session?.status ?? "connecting");
  const dark = useUi((s) => s.theme) === "dark";

  useEffect(() => {
    const parent = el.current!;
    const s = terminalSession(thread, machine, () => new Session(machine, parent));
    s.attach(parent);
    setSession(s);
    const observer = typeof ResizeObserver === "undefined" ? undefined : new ResizeObserver(() => s.refit());
    observer?.observe(parent);
    return () => {
      observer?.disconnect();
      s.detach();
    };
  }, [machine, thread, attempt]);

  // Follow the app's theme, once the page has its new colors.
  useEffect(() => {
    const frame = requestAnimationFrame(() => {
      if (session) session.term.options.theme = terminalTheme(el.current, dark);
    });
    return () => cancelAnimationFrame(frame);
  }, [dark, session]);

  return (
    <div
      data-thread-terminal-drawer
      className="relative flex h-full min-h-0 min-w-0 flex-1 flex-col overflow-hidden bg-background"
    >
      <div className="pointer-events-none absolute top-2 right-2 z-20">
        <div className="pointer-events-auto inline-flex items-center overflow-hidden rounded-md border border-border/80 bg-background shadow-xs">
          <span
            data-testid="terminal-status"
            className={cn(
              "flex items-center gap-1.5 px-1.5 text-2xs text-muted-foreground",
              status === "closed" && "text-warning-foreground",
            )}
          >
            <span
              aria-hidden
              className={cn(
                "size-1.5 rounded-full",
                status === "open" ? "bg-success" : status === "closed" ? "bg-warning" : "animate-status-pulse bg-muted-foreground",
              )}
            />
            {status === "open" ? "connected" : status}
          </span>
          {status === "closed" && (
            <>
              <div className="h-4 w-px bg-border/80" />
              <Tooltip>
                <TooltipTrigger
                  render={
                    <button
                      type="button"
                      aria-label="Reconnect"
                      className="p-1 text-foreground/90 transition-colors hover:bg-accent"
                      onClick={() => (session?.disposed ? setAttempt((n) => n + 1) : session?.connect())}
                    />
                  }
                >
                  <RotateCw className="size-3.25" />
                </TooltipTrigger>
                <TooltipPopup>Reconnect</TooltipPopup>
              </Tooltip>
            </>
          )}
        </div>
      </div>
      <div className="min-h-0 w-full flex-1 bg-(--terminal-background) py-1 pl-2">
        <div ref={el} className="relative h-full w-full overflow-hidden" />
      </div>
    </div>
  );
}
