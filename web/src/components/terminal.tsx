import { FitAddon } from "@xterm/addon-fit";
import { type ITheme, Terminal as XTerm } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import { RotateCw } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useUi } from "@/lib/store";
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
 * A login shell in a machine (§15.3), over apid's WebSocket: keystrokes go as
 * binary messages, resizes as `{"type":"resize"}` text, output comes back
 * binary. Drawn as T3 Code's terminal surface, in the `--terminal-*` colors.
 */
export function Terminal({ machine }: { machine: string }) {
  const el = useRef<HTMLDivElement>(null);
  const term = useRef<XTerm>(null);
  const [status, setStatus] = useState<Status>("connecting");
  const [attempt, setAttempt] = useState(0);
  const dark = useUi((s) => s.theme) === "dark";

  useEffect(() => {
    const mono = getComputedStyle(document.documentElement).getPropertyValue("--font-mono").trim();
    const t = new XTerm({
      fontFamily: mono || "ui-monospace, monospace",
      fontSize: 12,
      lineHeight: 1.2,
      cursorBlink: true,
      scrollback: 5_000,
      theme: terminalTheme(el.current, useUi.getState().theme === "dark"),
    });
    term.current = t;
    const fit = new FitAddon();
    t.loadAddon(fit);
    t.open(el.current!);
    try {
      fit.fit();
    } catch {
      // Not laid out yet (hidden tab, tests): keep xterm's default size.
    }
    setStatus("connecting");
    const ws = new WebSocket(terminalUrl(machine, t.rows, t.cols));
    ws.binaryType = "arraybuffer";
    const encoder = new TextEncoder();
    const resize = () => {
      if (ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify({ type: "resize", rows: t.rows, cols: t.cols }));
    };
    ws.onopen = () => {
      setStatus("open");
      resize();
      t.focus();
    };
    ws.onmessage = (e) => t.write(typeof e.data === "string" ? e.data : new Uint8Array(e.data as ArrayBuffer));
    ws.onclose = () => setStatus("closed");
    const input = t.onData((d) => {
      if (ws.readyState === WebSocket.OPEN) ws.send(encoder.encode(d));
    });
    const resized = t.onResize(resize);
    const observer =
      typeof ResizeObserver === "undefined"
        ? undefined
        : new ResizeObserver(() => {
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
      t.dispose();
      term.current = null;
    };
  }, [machine, attempt]);

  // Follow the app's theme, once the page has its new colors.
  useEffect(() => {
    const frame = requestAnimationFrame(() => {
      if (term.current) term.current.options.theme = terminalTheme(el.current, dark);
    });
    return () => cancelAnimationFrame(frame);
  }, [dark]);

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
                      onClick={() => setAttempt((n) => n + 1)}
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
