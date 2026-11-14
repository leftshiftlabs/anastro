import type { GhosttyColor, GhosttyTheme } from "@/terminal/ghostty/core";
import { GhosttyTerminalSurface } from "@/terminal/ghostty/surface";
import { TerminalMetadata } from "@/terminal/metadata";
import { Plus, RotateCw, Square, SquareSplitHorizontal, SquareSplitVertical, TerminalSquare, Trash2 } from "lucide-react";
import { type MouseEvent as ReactMouseEvent, type ReactNode, useEffect, useEffectEvent, useRef, useState, useSyncExternalStore } from "react";
import { addToDraft, codeContext } from "@/lib/chat-context";
import { bindSensitiveAccountUrl } from "@/lib/account-generation";
import { useUi } from "@/lib/store";
import {
  activateTerminal,
  closeTerminal,
  MAX_TERMINALS_PER_GROUP,
  newTerminal,
  setTerminalProcess,
  setTerminalTitle,
  splitTerminal,
  type TerminalGroup,
  terminalIds,
  terminalLabel,
  terminalProcess,
  terminalSession,
  useTerminalLayout,
  useTerminalName,
} from "@/lib/terminals";
import { cn } from "@/lib/utils";
import { ConfirmDialog } from "./confirm";
import { Button } from "./ui/button";
import { Menu, MenuItem, MenuPopup } from "./ui/menu";
import { PanelTabCloseButton } from "./ui/panel-tab-close-button";
import { Tooltip, TooltipPopup, TooltipTrigger } from "./ui/tooltip";

type Status = "connecting" | "open" | "closed" | "exited";

/** `ws(s)://` for the machine's terminal on the page's own origin, where the session cookie goes. */
export function terminalUrl(machine: string, rows: number, cols: number, loc: Location = window.location): string {
  const proto = loc.protocol === "https:" ? "wss:" : "ws:";
  return bindSensitiveAccountUrl(`${proto}//${loc.host}/v1/machines/${machine}/terminal?rows=${rows}&cols=${cols}`);
}

// T3 Code's terminal palettes (MIT; see THIRD_PARTY_NOTICES.md), VS Code's ANSI colors.
const PALETTES = {
  light: ["#000000", "#cd3131", "#107c10", "#949800", "#0451a5", "#bc05bc", "#0598bc", "#555555", "#666666", "#cd3131", "#14ce14", "#b5ba00", "#0451a5", "#bc05bc", "#0598bc", "#a5a5a5"],
  dark: ["#000000", "#cd3131", "#0dbc79", "#e5e510", "#2472c8", "#bc3fbc", "#11a8cd", "#e5e5e5", "#666666", "#f14c4c", "#23d18b", "#f5f543", "#3b8eea", "#d670d6", "#29b8db", "#e5e5e5"],
};

/** Resolve CSS colors through the browser, including oklch and color-mix. */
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

function color(value: string): GhosttyColor {
  const [r, g, b] = value.match(/[\d.]+/g)!.map(Number);
  return { r, g, b };
}

/** The `--terminal-*` tokens where the terminal sits, as Ghostty's theme. */
export function terminalTheme(el: HTMLElement | null, dark: boolean): GhosttyTheme {
  const styles = getComputedStyle(el ?? document.documentElement);
  const v = (name: string) => styles.getPropertyValue(name);
  const palette = PALETTES[dark ? "dark" : "light"];
  return {
    palette: palette.map((hex) => ({ r: parseInt(hex.slice(1, 3), 16), g: parseInt(hex.slice(3, 5), 16), b: parseInt(hex.slice(5, 7), 16) })),
    background: color(rgba(v("--terminal-background"), dark ? "rgb(0, 0, 0)" : "rgb(252, 252, 252)")),
    foreground: color(rgba(v("--terminal-foreground"), dark ? "rgb(237, 241, 247)" : "rgb(28, 33, 41)")),
    cursor: color(rgba(v("--terminal-cursor"), dark ? "rgb(180, 203, 255)" : "rgb(38, 56, 78)")),
    selectionBackground: rgba(v("--terminal-selection-background"), dark ? "rgba(180, 203, 255, 0.25)" : "rgba(37, 63, 99, 0.2)"),
  };
}

const mac = typeof navigator !== "undefined" && /Mac|iPhone|iPad/.test(navigator.platform);
const MOD = mac ? "⌘" : "Ctrl+";
const ALT = mac ? "⌥" : "Alt+";
const SHIFT = mac ? "⇧" : "Shift+";

// T3 Code's mod+N is the browser's in a tab; this takes Alt as well, as the
// panel's do. Its mod+D splits, but Ctrl+D is the shell's end of input, so
// off a Mac the splits take Alt too.
export const NEW_TERMINAL_SHORTCUT = `${MOD}${ALT}N`;
export const SPLIT_TERMINAL_SHORTCUT = mac ? "⌘D" : "Ctrl+Alt+D";
export const SPLIT_TERMINAL_VERTICAL_SHORTCUT = mac ? "⌘⇧D" : `Ctrl+Alt+${SHIFT}D`;
// T3 Code's mod+W, with Alt as the panel's close is.
export const CLOSE_TERMINAL_SHORTCUT = `${MOD}${ALT}W`;

export type TerminalAction = "new" | "split" | "splitVertical" | "close";

/** What a key does in a focused terminal, if it's one of the terminal's shortcuts (T3 Code's, with `terminalFocus`). */
export function terminalShortcut(
  e: Pick<KeyboardEvent, "code" | "metaKey" | "ctrlKey" | "altKey" | "shiftKey">,
  isMac = mac,
): TerminalAction | undefined {
  const mod = isMac ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
  if (!mod) return undefined;
  const chord = `${e.altKey ? "Alt+" : ""}${e.shiftKey ? "Shift+" : ""}${e.code}`;
  const split = isMac ? "" : "Alt+";
  if (chord === "Alt+KeyN") return "new";
  if (chord === "Alt+KeyW") return "close";
  if (chord === `${split}KeyD`) return "split";
  if (chord === `${split}Shift+KeyD`) return "splitVertical";
  return undefined;
}

/** T3 Code's: Ctrl+L, and ⌘K on a Mac, clear the terminal, even where ⌘K is something else's. */
export function isTerminalClearShortcut(e: Pick<KeyboardEvent, "key" | "metaKey" | "ctrlKey" | "altKey" | "shiftKey">, isMac = mac): boolean {
  const key = e.key.toLowerCase();
  if (e.altKey || e.shiftKey) return false;
  if (key === "l" && e.ctrlKey && !e.metaKey) return true;
  return isMac && key === "k" && e.metaKey && !e.ctrlKey;
}

/** A link in the terminal, in a tab of its own (T3 Code opens http(s) links only). */
export function openTerminalLink(uri: string) {
  if (/^https?:\/\//i.test(uri)) window.open(uri, "_blank", "noopener,noreferrer");
}

/** What's selected in a terminal, its lines counted from the top of its scrollback (T3 Code's terminal context). */
export type TerminalSelection = { text: string; lineStart: number; lineEnd: number };

/** A selection as it goes into a message: where it's from, then its text fenced. */
export function terminalContext(name: string, s: TerminalSelection): string {
  return codeContext(name, s.lineStart, s.lineEnd, s.text);
}

/** Add a selection to the end of a thread's draft, its own paragraph. */
export function addToChat(thread: string, name: string, s: TerminalSelection) {
  addToDraft(thread, terminalContext(name, s));
}

/** The guest's sequence for what runs in a terminal's foreground: a program's name, or none at the shell's prompt. */
const PROCESS_OSC = 6973;

/** A WebSocket closed by apid because the shell exited, not lost. */
export const exited = (e: Pick<CloseEvent, "code" | "reason">) => e.code === 1000 && e.reason === "exited";

/**
 * A login shell in a machine over apid's WebSocket: keystrokes go as binary
 * messages, resizes as `{"type":"resize"}` text, output comes back binary.
 * It and its Ghostty renderer outlive the view that shows it (see `lib/terminals`).
 * When the shell exits it says so and closes, as T3 Code's do; a
 * connection that's lost can be reconnected, to a new shell.
 */
class Session {
  readonly host = document.createElement("div");
  term?: GhosttyTerminalSurface;
  error?: string;
  private loading = false;
  private readonly fontFamily: string;
  private metadata?: TerminalMetadata;
  status: Status = "connecting";
  /** The terminal's shortcuts, to whoever shows it. */
  onAction?: (action: TerminalAction) => void;
  private ws?: WebSocket;
  private readonly listeners = new Set<() => void>();
  private readonly encoder = new TextEncoder();
  private focusOnOpen = true;

  constructor(
    private readonly machine: string,
    private readonly thread: string | undefined,
    private readonly id: string,
    private readonly panel: boolean,
    parent: HTMLElement,
  ) {
    this.host.className = "relative h-full w-full";
    parent.appendChild(this.host);
    const root = getComputedStyle(document.documentElement);
    const mono = (root.getPropertyValue("--font-terminal") || root.getPropertyValue("--font-mono")).trim();
    this.fontFamily = mono || "ui-monospace, monospace";
    this.connect();
  }

  connect() {
    if (this.disposed || this.loading) return;
    this.error = undefined;
    if (!this.term) {
      this.loading = true;
      this.set("connecting");
      void GhosttyTerminalSurface.create(this.host, {
        theme: terminalTheme(this.host, useUi.getState().theme === "dark"),
        font: { family: this.fontFamily, size: useUi.getState().terminalFontSize },
        onData: (data) => this.send(data),
        onResize: (cols, rows) => this.resize(rows, cols),
        onSelectionChange: () => {},
        onLinkActivate: (uri) => openTerminalLink(uri),
        canActivateLink: (uri) => /^https?:\/\//i.test(uri),
        beforeKey: (e) => {
          const clear = isTerminalClearShortcut(e);
          const action = clear ? undefined : terminalShortcut(e);
          if (!clear && !action) return true;
          e.preventDefault();
          e.stopPropagation();
          if (e.type === "keydown" && clear) this.send("\x0c");
          else if (e.type === "keydown" && action && !e.repeat) this.onAction?.(action);
          return false;
        },
      }).then((term) => {
        this.loading = false;
        if (this.disposed) return term.dispose();
        this.term = term;
        term.setVisible(this.host.isConnected);
        term.setTheme(terminalTheme(this.host, useUi.getState().theme === "dark"));
        void term.setFont({ family: this.fontFamily, size: useUi.getState().terminalFontSize });
        this.connect();
      }).catch((error: unknown) => {
        this.loading = false;
        if (this.disposed) return;
        this.error = `Unable to start terminal: ${error instanceof Error ? error.message : String(error)}`;
        this.set("closed");
      });
      return;
    }
    this.metadata = new TerminalMetadata((code, value) => {
      if (code === PROCESS_OSC) setTerminalProcess(this.thread, this.machine, this.id, value || undefined, this.panel);
      else setTerminalTitle(this.thread, this.machine, this.id, value, this.panel);
    });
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
      if (this.focusOnOpen && this.host.isConnected) this.term?.focus();
    };
    ws.onmessage = (e) => {
      const data = typeof e.data === "string" ? e.data : new Uint8Array(e.data as ArrayBuffer);
      this.metadata?.write(data);
      this.term?.write(data);
    };
    ws.onclose = (e) => {
      setTerminalProcess(this.thread, this.machine, this.id, undefined, this.panel);
      if (!exited(e)) return this.set("closed");
      this.term?.write("\r\n[terminal] Process exited\r\n");
      this.set("exited");
      setTimeout(() => closeTerminal(this.thread, this.machine, this.id, this.panel), 0);
    };
  }

  /** Keystrokes typed before the shell connected. */
  private queued = "";

  /** Send keystrokes, as if typed: now, or once it's connected. */
  type(input: string) {
    if (this.ws?.readyState === WebSocket.OPEN) this.ws.send(this.encoder.encode(input));
    else this.queued += input;
  }

  /** Show it in `parent`, sized to it; focused, unless it's beside the one you're in. */
  attach(parent: HTMLElement, focus = true) {
    if (this.host.parentElement !== parent) parent.appendChild(this.host);
    this.term?.setVisible(true);
    this.refit();
    this.focusOnOpen = focus;
    if (focus && this.status === "open") this.term?.focus();
  }

  focus() {
    this.focusOnOpen = true;
    if (this.status === "open") this.term?.focus();
  }

  detach() {
    this.term?.setVisible(false);
    this.host.remove();
  }

  /** What's selected, without the blank lines around it; none if that's nothing. */
  selection(): TerminalSelection | null {
    const position = this.term?.hasSelection() ? this.term?.getSelectionPosition() : undefined;
    const text = (this.term?.getSelection() ?? "").replace(/\r\n/g, "\n").replace(/^\n+|\n+$/g, "");
    if (!position || !text) return null;
    const lineStart = position.start.y + 1;
    return { text, lineStart, lineEnd: Math.max(lineStart, position.end.y + 1) };
  }

  setFontSize(px: number) {
    void this.term?.setFont({ family: this.fontFamily, size: px });
  }

  setTheme(dark: boolean) {
    this.term?.setTheme(terminalTheme(this.host, dark));
  }

  private send(data: string) {
    if (this.ws?.readyState === WebSocket.OPEN) this.ws.send(this.encoder.encode(data));
  }

  refit() {
    this.term?.fit();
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
    this.term?.dispose();
    this.host.remove();
    this.disposed = true;
    this.set("closed");
  }

  private set(status: Status) {
    this.status = status;
    for (const fn of this.listeners) fn();
  }

  private resize(rows = this.term?.rows, cols = this.term?.cols) {
    if (rows && cols && this.ws?.readyState === WebSocket.OPEN)
      this.ws.send(JSON.stringify({ type: "resize", rows, cols }));
  }
}

const idle = () => () => {};

/** A menu where you clicked: all of it for a right click, Add to chat and Copy for a selection you made. */
type TerminalMenu = { kind: "context" | "selection"; x: number; y: number; selection: TerminalSelection | null };

const pointAnchor = ({ x, y }: { x: number; y: number }) => ({
  getBoundingClientRect: () => ({ x, y, left: x, top: y, right: x, bottom: y, width: 0, height: 0, toJSON: () => ({}) }),
});

/**
 * One terminal's shell, drawn where it's shown, saying in its corner while
 * it isn't connected; a right click, or letting go of a selection, opens its menu.
 */
function TerminalViewport({
  machine,
  thread,
  id,
  panel,
  active,
  onAction,
}: {
  machine: string;
  thread?: string;
  id: string;
  panel: boolean;
  active: boolean;
  onAction: (action: TerminalAction) => void;
}) {
  const el = useRef<HTMLDivElement>(null);
  const [session, setSession] = useState<Session | null>(null);
  const [attempt, setAttempt] = useState(0);
  const status = useSyncExternalStore(session?.subscribe ?? idle, () => session?.status ?? "connecting");
  const dark = useUi((s) => s.theme) === "dark";
  const fontSize = useUi((s) => s.terminalFontSize);
  const name = useTerminalName(thread, machine, id, panel) ?? terminalLabel(id);
  const act = useEffectEvent(onAction);
  const focus = useEffectEvent(() => active);
  const [menu, setMenu] = useState<TerminalMenu | null>(null);
  const [menuOpen, setMenuOpen] = useState(false);
  const selectionTimer = useRef<ReturnType<typeof setTimeout>>(undefined);
  useEffect(() => () => clearTimeout(selectionTimer.current), []);

  const openMenu = (m: TerminalMenu) => {
    setMenu(m);
    setMenuOpen(true);
  };
  // A right click has the whole menu; letting go of a selection, what to do with it (T3 Code's selection action).
  const onContextMenu = (e: ReactMouseEvent) => {
    if (!session || session.disposed) return;
    e.preventDefault();
    clearTimeout(selectionTimer.current);
    openMenu({ kind: "context", x: e.clientX, y: e.clientY, selection: session.selection() });
  };
  const onMouseUp = (e: ReactMouseEvent) => {
    if (e.button !== 0 || !session || session.disposed) return;
    const at = { x: e.clientX, y: e.clientY };
    clearTimeout(selectionTimer.current);
    // A double or triple click selects a word or a line after a moment.
    selectionTimer.current = setTimeout(
      () => {
        const selection = session.disposed ? null : session.selection();
        if (selection) openMenu({ kind: "selection", ...at, selection });
      },
      e.detail >= 2 ? 500 : 0,
    );
  };
  const run = (fn: (s: Session) => void | Promise<void>) => () => {
    setMenuOpen(false);
    if (!session) return;
    void Promise.resolve(fn(session))
      .catch((err: unknown) => session.term?.write(`\r\n[terminal] ${err instanceof Error ? err.message : String(err)}\r\n`))
      .finally(() => session.focus());
  };

  useEffect(() => {
    const parent = el.current!;
    const s = terminalSession(thread, machine, () => new Session(machine, thread, id, panel, parent), id, panel);
    s.attach(parent, focus());
    s.onAction = (a) => act(a);
    setSession(s);
    return () => {
      s.onAction = undefined;
      s.detach();
    };
  }, [machine, thread, id, panel, attempt]);

  useEffect(() => {
    if (active) session?.focus();
  }, [active, session]);

  useEffect(() => session?.setFontSize(fontSize), [fontSize, session]);

  // Follow the app's theme, once the page has its new colors.
  useEffect(() => {
    const frame = requestAnimationFrame(() => {
      if (session) session.setTheme(dark);
    });
    return () => cancelAnimationFrame(frame);
  }, [dark, session]);

  return (
    <div className="relative h-full w-full bg-(--terminal-background) py-1 pl-2" data-terminal-id={id} data-terminal-status={status}>
      <div ref={el} className="relative h-full w-full overflow-hidden" onContextMenu={onContextMenu} onMouseUp={onMouseUp} />
      <Menu open={menuOpen && !!menu} onOpenChange={setMenuOpen}>
        <MenuPopup anchor={menu ? pointAnchor(menu) : undefined} align="start" side="bottom" sideOffset={2}>
          {menu && (
            <>
              {thread && (
                <MenuItem
                  disabled={!menu.selection}
                  onClick={run((s) => {
                    if (!menu.selection) return;
                    addToChat(thread, name, menu.selection);
                    s.term?.clearSelection();
                  })}
                >
                  Add to chat
                </MenuItem>
              )}
              <MenuItem disabled={!menu.selection} onClick={run(() => navigator.clipboard.writeText(menu.selection?.text ?? ""))}>
                Copy
              </MenuItem>
              {menu.kind === "context" && (
                <>
                  <MenuItem onClick={run((s) => s.term?.pasteFromClipboard(() => navigator.clipboard.readText()))}>Paste</MenuItem>
                  <MenuItem onClick={run((s) => s.term?.selectAll())}>Select all</MenuItem>
                  <MenuItem onClick={run((s) => s.term?.scrollToBottom())}>Jump to latest</MenuItem>
                </>
              )}
            </>
          )}
        </MenuPopup>
      </Menu>
      {(status === "connecting" || status === "closed") && (
        <div className="pointer-events-none absolute right-2 bottom-2 z-10">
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
                className={cn("size-1.5 rounded-full", status === "closed" ? "bg-warning" : "animate-status-pulse bg-muted-foreground")}
              />
              {session?.error ?? status}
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
      )}
    </div>
  );
}

/** A button in the terminal's toolbar, its label as a tooltip (T3 Code's TerminalActionButton). */
function TerminalActionButton({
  label,
  className,
  onClick,
  disabled,
  children,
}: {
  label: string;
  className: string;
  onClick: () => void;
  disabled?: boolean;
  children: ReactNode;
}) {
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <button
            type="button"
            className={cn(className, disabled && "cursor-not-allowed opacity-45")}
            onClick={disabled ? undefined : onClick}
            aria-label={label}
            aria-disabled={disabled}
          />
        }
      >
        {children}
      </TooltipTrigger>
      <TooltipPopup side="bottom">{label}</TooltipPopup>
    </Tooltip>
  );
}

/** The toolbar's buttons: split either way (not past four), a new terminal, and closing the one you're in. */
function TerminalActions({ full, className, onAction }: { full: boolean; className: (i: number) => string; onAction: (a: TerminalAction) => void }) {
  const limit = ` (max ${MAX_TERMINALS_PER_GROUP} per group)`;
  const actions = [
    {
      label: `Split Terminal Horizontally${full ? limit : ` (${SPLIT_TERMINAL_SHORTCUT})`}`,
      icon: SquareSplitHorizontal,
      action: "split",
      disabled: full,
    },
    {
      label: `Split Terminal Vertically${full ? limit : ` (${SPLIT_TERMINAL_VERTICAL_SHORTCUT})`}`,
      icon: SquareSplitVertical,
      action: "splitVertical",
      disabled: full,
    },
    { label: `New Terminal (${NEW_TERMINAL_SHORTCUT})`, icon: Plus, action: "new", disabled: false },
    { label: `Close Terminal (${CLOSE_TERMINAL_SHORTCUT})`, icon: Trash2, action: "close", disabled: false },
  ] as const;
  return actions.map(({ label, icon: Icon, action, disabled }, i) => (
    <TerminalActionButton key={action} className={className(i)} onClick={() => onAction(action)} label={label} disabled={disabled}>
      <Icon className="size-3.25" />
    </TerminalActionButton>
  ));
}

/** Buttons over the terminal's top right corner (T3 Code's drawer toolbar). */
function Toolbar({ className, children }: { className?: string; children: ReactNode }) {
  return (
    <div className={cn("pointer-events-none absolute top-2 right-2 z-20", className)}>
      <div className="pointer-events-auto inline-flex items-center overflow-hidden rounded-md border border-border/80 bg-background shadow-xs">{children}</div>
    </div>
  );
}

/** A terminal in the list, by its name: its icon closes it on hover. */
function TerminalRow({
  machine,
  thread,
  id,
  panel,
  active,
  onActivate,
  onClose,
}: {
  machine: string;
  thread?: string;
  id: string;
  panel: boolean;
  active: boolean;
  onActivate: (id: string) => void;
  onClose: (id: string) => void;
}) {
  const name = useTerminalName(thread, machine, id, panel);
  return (
    <div
      className={cn(
        "group/tab flex h-6 max-md:h-11 w-full items-center gap-0.5 rounded-md pr-2 max-md:pr-0 pl-1.5 text-xs",
        active ? "bg-accent text-foreground" : "text-muted-foreground hover:bg-accent/60 hover:text-foreground",
      )}
    >
      <PanelTabCloseButton label={`Close ${name}${active ? ` (${CLOSE_TERMINAL_SHORTCUT})` : ""}`} onClick={() => onClose(id)}>
        <TerminalSquare className="size-3 shrink-0" />
      </PanelTabCloseButton>
      <button
        type="button"
        aria-current={active}
        className="flex min-w-0 max-md:min-h-11 flex-1 cursor-pointer items-center gap-1 text-left"
        onClick={() => onActivate(id)}
      >
        <span className="truncate">{name}</span>
      </button>
    </div>
  );
}

/** A group in the terminals' list: what it is and how many, when there's more than a single one to tell apart, then its terminals. */
function TerminalSidebarGroup({
  machine,
  thread,
  group,
  panel,
  active,
  header,
  onActivate,
  onClose,
}: {
  machine: string;
  thread?: string;
  group: TerminalGroup;
  panel: boolean;
  active: string;
  header: boolean;
  onActivate: (id: string) => void;
  onClose: (id: string) => void;
}) {
  const isActive = group.terminals.includes(active);
  const split = group.terminals.length > 1;
  const label = !split ? "Single" : group.split === "vertical" ? "Stacked" : "Side by side";
  const Icon = !split ? Square : group.split === "vertical" ? SquareSplitVertical : SquareSplitHorizontal;
  return (
    <div className="pb-0.5">
      {header && (
        <button
          type="button"
          className={cn(
            "flex h-[22px] w-full cursor-pointer items-center gap-1 rounded px-1.5 text-2xs",
            isActive ? "bg-accent/50 text-foreground" : "text-muted-foreground hover:bg-accent/40 hover:text-foreground",
          )}
          onClick={() => onActivate(isActive ? active : group.terminals[0])}
        >
          <Icon className="size-3 shrink-0" />
          <span className="min-w-0 flex-1 truncate text-left">{label}</span>
          <span className="text-3xs text-muted-foreground/70 tabular-nums">{group.terminals.length}</span>
        </button>
      )}
      <div className="flex flex-col gap-0.5">
        {group.terminals.map((id) => (
          <TerminalRow key={id} machine={machine} thread={thread} id={id} panel={panel} active={id === active} onActivate={onActivate} onClose={onClose} />
        ))}
      </div>
    </div>
  );
}

/**
 * A machine's terminals on a thread (§15.3), drawn as T3 Code's terminal
 * drawer in the `--terminal-*` colors: "+" (or ⌘⌥N in one) opens another,
 * each its own shell; the split buttons (⌘D, ⌘⇧D) put one beside or under
 * the one you're in, up to four in a group; once there are two, they're
 * listed beside them by group. Unmounting it (the drawer closed, another tab, the panel hidden)
 * keeps the shells; showing it again picks them up where they were.
 */
export function Terminal({ machine, thread, panel = false, leading }: { machine: string; thread?: string; panel?: boolean; leading?: ReactNode }) {
  const layout = useTerminalLayout(thread, machine, panel);
  const ids = terminalIds(layout);
  const active = ids.includes(layout.active) ? layout.active : (ids[0] ?? "");
  const group = layout.groups.find((g) => g.terminals.includes(active));
  const shown = group?.terminals ?? [];
  const vertical = group?.split === "vertical";
  const full = shown.length >= MAX_TERMINALS_PER_GROUP;
  const sidebar = ids.length > 1;
  const headers = layout.groups.length > 1 || layout.groups.some((g) => g.terminals.length > 1);
  const onActivate = (id: string) => activateTerminal(thread, machine, id, panel);
  const [closing, setClosing] = useState<{ id: string; process: string } | null>(null);
  // Asked first while a program runs in it.
  const onClose = (id: string) => {
    const process = terminalProcess(thread, machine, id, panel);
    if (process) setClosing({ id, process });
    else closeTerminal(thread, machine, id, panel);
  };
  const onAction = (action: TerminalAction) => {
    if (action === "new") newTerminal(thread, machine, panel);
    else if (action === "close") {
      if (active) onClose(active);
    } else splitTerminal(thread, machine, action === "splitVertical" ? "vertical" : "horizontal", panel);
  };
  const confirm = (
    <ConfirmDialog
      open={!!closing}
      onOpenChange={(open) => !open && setClosing(null)}
      title={`Close terminal "${closing ? terminalLabel(closing.id) : ""}"?`}
      description={`${closing?.process} is still running. This stops the running process and clears its history.`}
      action="Close"
      onConfirm={() => closing && closeTerminal(thread, machine, closing.id, panel)}
    />
  );

  if (ids.length === 0)
    return (
      <div
        data-thread-terminal-drawer
        className="relative flex h-full min-h-0 min-w-0 flex-1 flex-col items-center justify-center gap-3 overflow-hidden bg-background px-4 py-6 text-center text-muted-foreground text-sm"
      >
        {leading && <Toolbar>{leading}</Toolbar>}
        <p>No terminal sessions for this machine yet.</p>
        <Button size="xs" variant="outline" onClick={() => onAction("new")}>
          New Terminal ({NEW_TERMINAL_SHORTCUT})
        </Button>
      </div>
    );

  return (
    <div
      data-thread-terminal-drawer
      className="relative flex h-full min-h-0 min-w-0 flex-1 flex-col overflow-hidden bg-background"
    >
      {!sidebar && (
        <Toolbar>
          {leading}
          <TerminalActions
            full={full}
            onAction={onAction}
            className={(i) =>
              cn(
                "p-1 text-foreground/90 transition-colors",
                (i > 0 || leading) && "border-l border-border/80",
                full && i < 2 ? "cursor-not-allowed opacity-64 hover:bg-transparent" : "hover:bg-accent",
              )
            }
          />
        </Toolbar>
      )}
      {sidebar && leading && <Toolbar className="right-39.5">{leading}</Toolbar>}
      <div className="min-h-0 w-full flex-1">
        <div className={cn("flex h-full min-h-0 bg-(--terminal-background)", sidebar && "gap-1.5")}>
          <div
            className="grid h-full min-w-0 flex-1 gap-0 overflow-hidden"
            style={vertical ? { gridTemplateRows: `repeat(${shown.length}, minmax(0, 1fr))` } : { gridTemplateColumns: `repeat(${shown.length}, minmax(0, 1fr))` }}
          >
            {shown.map((id) => (
              <div
                key={id}
                className={cn(
                  "min-h-0 min-w-0",
                  shown.length > 1 && (vertical ? "border-t first:border-t-0" : "border-l first:border-l-0"),
                  id === active ? "border-border" : "border-border/70",
                )}
                onPointerDown={() => id !== active && onActivate(id)}
              >
                <TerminalViewport machine={machine} thread={thread} id={id} panel={panel} active={id === active} onAction={onAction} />
              </div>
            ))}
          </div>
          {sidebar && (
            <aside className="flex w-36 min-w-36 flex-col border border-border/70 bg-muted/10" aria-label="Terminals">
              <div className="flex h-[22px] items-stretch justify-end border-b border-border/70">
                <div className="inline-flex h-full items-stretch">
                  <TerminalActions
                    full={full}
                    onAction={onAction}
                    className={(i) =>
                      cn(
                        "inline-flex h-full items-center px-1 text-foreground/90 transition-colors",
                        i > 0 && "border-l border-border/70",
                        full && i < 2 ? "cursor-not-allowed opacity-64 hover:bg-transparent" : "hover:bg-accent/70",
                      )
                    }
                  />
                </div>
              </div>
              <div className="min-h-0 flex-1 overflow-y-auto px-1 py-1">
                {layout.groups.map((g) => (
                  <TerminalSidebarGroup key={g.id} machine={machine} thread={thread} group={g} panel={panel} active={active} header={headers} onActivate={onActivate} onClose={onClose} />
                ))}
              </div>
            </aside>
          )}
        </div>
      </div>
      {confirm}
    </div>
  );
}
