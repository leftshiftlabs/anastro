// The Browser tab (§15.3): the machine's headless Chromium, shown as its screencast and used with your mouse and
// keyboard, the page the agent's browser tools drive. Laid out as T3 Code's preview panel (PreviewChromeRow,
// ServerBrowserSurface, AgentBrowserCursor; MIT, see THIRD_PARTY_NOTICES.md). DevTools opens under the page, as
// Chrome docks it: Chrome's own, sandboxed, on the page's own socket (lib/devtools.ts).
import { ArrowLeft, ArrowRight, Globe, KeyboardIcon, MousePointer2, MoreVertical, SquareCode, XIcon } from "lucide-react";
import { useEffect, useRef, useState, type KeyboardEvent as ReactKeyboardEvent } from "react";
import type { Machine } from "@/api/types";
import { type AgentCursor, addressUrl, BrowserView, type BrowserState, browserUrl, toPage, toSurface } from "@/lib/browser-view";
import { cn } from "@/lib/utils";
import { useCompact } from "@/lib/compact";
import { DEVTOOLS_SANDBOX, devtoolsPage, devtoolsSocketUrl, hostDevtools, setDevtoolsTheme } from "@/lib/devtools";
import { useUi } from "@/lib/store";
import { Button } from "./ui/button";
import { Menu, MenuGroup, MenuGroupLabel, MenuItem, MenuPopup, MenuRadioGroup, MenuRadioItem, MenuSeparator, MenuTrigger } from "./ui/menu";
import { RefreshIcon } from "./ui/refresh-icon";
import { Spinner } from "./ui/spinner";
import { Tooltip, TooltipPopup, TooltipTrigger } from "./ui/tooltip";

/** How long the agent's cursor stays bright after it moves. */
const CURSOR_FADE_MS = 700;
/** How much of the panel DevTools may take, and leave. */
const DEVTOOLS_MIN = 0.15;
const DEVTOOLS_MAX = 0.85;

export function BrowserPanel({ machine }: { machine: Machine }) {
  const surface = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const keys = useRef<HTMLTextAreaElement>(null);
  const view = useRef<BrowserView | null>(null);
  const touches = useRef(new Map<number, { id: number; x: number; y: number }>());
  const compact = useCompact();
  const [typing, setTyping] = useState(false);
  const [state, setState] = useState<BrowserState>();
  const [address, setAddress] = useState("");
  const [editing, setEditing] = useState(false);
  const [cursor, setCursor] = useState<AgentCursor>();
  const [scheme, setScheme] = useState<"system" | "light" | "dark">("system");
  const [painted, setPainted] = useState(false);
  const body = useRef<HTMLDivElement>(null);
  const [devtools, setDevtools] = useState(false);
  const [devtoolsShare, setDevtoolsShare] = useState(0.45);
  const [dragging, setDragging] = useState(false);
  const [opens, setOpens] = useState(0);
  const theme = useUi((s) => s.theme);
  const target = state?.target;
  // A new connection (after apid restarts, or the machine moves) is a new DevTools too.
  useEffect(() => {
    if (state?.status === "open") setOpens((n) => n + 1);
  }, [state?.status]);
  const devtoolsFrame = useRef<HTMLIFrameElement>(null);
  const devtoolsKey = devtools && target ? `${target}:${theme}:${opens}` : undefined;
  useEffect(() => {
    const frame = devtoolsFrame.current;
    if (!frame || !target) return;
    // It gets its settings when it starts, theme among them.
    setDevtoolsTheme(theme);
    return hostDevtools(frame, () => devtoolsSocketUrl(machine.id, target));
  }, [devtoolsKey, machine.id, target, theme]);

  useEffect(() => {
    touches.current.clear();
    const v = new BrowserView(browserUrl(machine.id), {
      state: setState,
      frame: (f) => {
        const c = canvas.current;
        if (!c) return f.image.close();
        if (c.width !== f.image.width || c.height !== f.image.height) {
          c.width = f.image.width;
          c.height = f.image.height;
        }
        c.getContext("2d")?.drawImage(f.image, 0, 0);
        f.image.close();
        setPainted(true);
      },
      cursor: setCursor,
    });
    view.current = v;
    return () => {
      v.dispose();
      view.current = null;
    };
  }, [machine.id]);

  // Software keyboards can edit without usable keydown events, especially
  // for deletion and Return in an otherwise empty forwarding textarea.
  useEffect(() => {
    const el = keys.current;
    if (!el) return;
    const beforeInput = (event: InputEvent) => {
      if (event.isComposing) return;
      const key = event.inputType === "deleteContentBackward" ? "Backspace" : event.inputType === "insertLineBreak" ? "Enter" : null;
      if (!key) return;
      event.preventDefault();
      const e = new KeyboardEvent("keydown", { key, code: key, keyCode: key === "Enter" ? 13 : 8 });
      view.current?.key("keyDown", e);
      view.current?.key("keyUp", e);
    };
    el.addEventListener("beforeinput", beforeInput);
    return () => el.removeEventListener("beforeinput", beforeInput);
  }, []);

  // The page is as big as the panel's surface.
  useEffect(() => {
    const el = surface.current;
    if (!el) return;
    const fit = () => view.current?.resize(el.clientWidth, el.clientHeight, window.devicePixelRatio || 1);
    const ro = new ResizeObserver(fit);
    ro.observe(el);
    fit();
    return () => ro.disconnect();
  }, []);

  useEffect(() => {
    if (!editing) setAddress(state?.url === "about:blank" ? "" : (state?.url ?? ""));
  }, [state?.url, editing]);

  const v = view.current;
  const point = (e: { clientX: number; clientY: number }) => {
    const rect = canvas.current!.getBoundingClientRect();
    return toPage(e.clientX - rect.left, e.clientY - rect.top, rect, v?.page.width ? v.page : rect);
  };
  const blank = !state?.url || state.url === "about:blank";
  const go = () => {
    const url = addressUrl(address);
    setEditing(false);
    if (url) void v?.navigate(url);
    if (compact) (document.activeElement as HTMLElement | null)?.blur();
    else keys.current?.focus();
  };
  const onAddressKey = (e: ReactKeyboardEvent<HTMLInputElement>) => {
    if (e.key === "Enter") go();
    else if (e.key === "Escape") {
      setEditing(false);
      setAddress(state?.url === "about:blank" ? "" : (state?.url ?? ""));
      e.currentTarget.blur();
    }
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="relative flex h-10 min-h-10 max-md:min-h-11 shrink-0 items-center gap-1 border-b border-border/60 bg-background px-2">
        <ToolbarButton label="Back" disabled={!state?.canGoBack} onClick={() => void v?.go(-1)}>
          <ArrowLeft />
        </ToolbarButton>
        <ToolbarButton label="Forward" disabled={!state?.canGoForward} onClick={() => void v?.go(1)}>
          <ArrowRight />
        </ToolbarButton>
        <ToolbarButton
          label={state?.loading ? "Stop" : "Refresh"}
          disabled={state?.status !== "open"}
          onClick={() => void (state?.loading ? v?.stop() : v?.reload())}
        >
          {state?.loading ? <XIcon /> : <RefreshIcon />}
        </ToolbarButton>
        <input
          aria-label="Address"
          className="h-7 max-md:h-11 min-w-0 flex-1 rounded-md bg-transparent px-2 text-xs max-md:text-base outline-none placeholder:text-placeholder hover:bg-accent/50 focus:bg-accent/60"
          placeholder="Search or enter URL"
          spellCheck={false}
          value={address}
          onChange={(e) => (setEditing(true), setAddress(e.target.value))}
          onFocus={(e) => e.currentTarget.select()}
          onBlur={() => setEditing(false)}
          onKeyDown={onAddressKey}
        />
        {compact && (
          <Button variant="ghost" size="icon-xs" aria-label="Toggle page keyboard" aria-pressed={typing} disabled={state?.status !== "open"}
            onPointerDown={(e) => e.preventDefault()} onClick={() => typing ? keys.current?.blur() : keys.current?.focus()}>
            <KeyboardIcon />
          </Button>
        )}
        <Tooltip>
          <TooltipTrigger
            render={
              <Button
                variant="ghost"
                size="icon-xs"
                aria-label="DevTools"
                aria-pressed={devtools}
                className={cn(devtools && "bg-accent text-accent-foreground")}
                disabled={!target}
                onClick={() => setDevtools((d) => !d)}
              />
            }
          >
            <SquareCode />
          </TooltipTrigger>
          <TooltipPopup>{devtools ? "Close DevTools" : "DevTools"}</TooltipPopup>
        </Tooltip>
        <Menu>
          <MenuTrigger render={<Button variant="ghost" size="icon-xs" aria-label="More" />}>
            <MoreVertical />
          </MenuTrigger>
          <MenuPopup align="end">
            <MenuItem disabled={state?.status !== "open"} onClick={() => void v?.reload(true)}>
              Hard reload
            </MenuItem>
            <MenuItem disabled={state?.status !== "open"} onClick={() => void v?.clearCookies()}>
              Clear cookies
            </MenuItem>
            <MenuSeparator />
            <MenuGroup>
              <MenuGroupLabel>Appearance</MenuGroupLabel>
              <MenuRadioGroup
                value={scheme}
                onValueChange={(s) => {
                  const next = s as typeof scheme;
                  setScheme(next);
                  v?.setColorScheme(next === "system" ? undefined : next);
                }}
              >
                <MenuRadioItem value="system">System</MenuRadioItem>
                <MenuRadioItem value="light">Light</MenuRadioItem>
                <MenuRadioItem value="dark">Dark</MenuRadioItem>
              </MenuRadioGroup>
            </MenuGroup>
          </MenuPopup>
        </Menu>
        {state?.loading && (
          <div aria-hidden className="absolute inset-x-0 -bottom-px h-0.5 overflow-hidden">
            <div className="h-full w-1/3 animate-[browser-loading_1.1s_ease-in-out_infinite] bg-primary shadow-[0_0_6px] shadow-primary/60" />
          </div>
        )}
      </div>
      <div ref={body} className="flex min-h-0 flex-1 flex-col">
        <div ref={surface} className="relative min-h-0 flex-1 overflow-hidden bg-background">
          <canvas
            ref={canvas}
            className={cn("block size-full touch-none object-contain", !painted && "invisible")}
            onPointerDown={(e) => {
              if (e.pointerType !== "touch") return;
              // Prevent compatibility mouse events from clicking a second time
              // or opening the software keyboard during a swipe.
              e.preventDefault();
              e.currentTarget.setPointerCapture(e.pointerId);
              touches.current.set(e.pointerId, { id: e.pointerId, ...point(e) });
              v?.touch("touchStart", [...touches.current.values()]);
            }}
            onPointerMove={(e) => {
              if (!touches.current.has(e.pointerId)) return;
              touches.current.set(e.pointerId, { id: e.pointerId, ...point(e) });
              v?.touch("touchMove", [...touches.current.values()]);
            }}
            onPointerUp={(e) => {
              if (!touches.current.delete(e.pointerId)) return;
              v?.touch("touchEnd", []);
              if (touches.current.size) v?.touch("touchStart", [...touches.current.values()]);
            }}
            onPointerCancel={() => {
              if (!touches.current.size) return;
              touches.current.clear();
              v?.touch("touchCancel", []);
            }}
            onLostPointerCapture={(e) => {
              if (!touches.current.has(e.pointerId)) return;
              touches.current.clear();
              v?.touch("touchCancel", []);
            }}
            onMouseDown={(e) => {
              e.preventDefault();
              keys.current?.focus();
              const p = point(e);
              v?.mouse("mousePressed", p.x, p.y, e.nativeEvent);
            }}
            onMouseUp={(e) => {
              const p = point(e);
              v?.mouse("mouseReleased", p.x, p.y, e.nativeEvent);
            }}
            onMouseMove={(e) => {
              const p = point(e);
              v?.mouse("mouseMoved", p.x, p.y, e.nativeEvent);
            }}
            onWheel={(e) => {
              const p = point(e);
              v?.wheel(p.x, p.y, e.nativeEvent);
            }}
            onContextMenu={(e) => e.preventDefault()}
          />
          {/* Keys and pasted text go to the page through this, while it has focus. */}
          <textarea
            ref={keys}
            aria-label="Type into the page"
            className="sr-only text-base"
            autoCapitalize="off"
            autoCorrect="off"
            spellCheck={false}
            onFocus={() => setTyping(true)}
            onBlur={() => setTyping(false)}
            onInput={(e) => {
              if ((e.nativeEvent as InputEvent).isComposing) return;
              const text = e.currentTarget.value;
              e.currentTarget.value = "";
              if (text) v?.insertText(text);
            }}
            onKeyDown={(e) => {
              if (e.nativeEvent.isComposing || e.keyCode === 229 || e.key === "Unidentified") return;
              if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "v") return;
              e.preventDefault();
              v?.key("keyDown", e.nativeEvent);
            }}
            onKeyUp={(e) => {
              if (e.nativeEvent.isComposing || e.keyCode === 229 || e.key === "Unidentified") return;
              e.preventDefault();
              v?.key("keyUp", e.nativeEvent);
            }}
            onPaste={(e) => {
              e.preventDefault();
              const text = e.clipboardData.getData("text/plain");
              if (text) v?.insertText(text);
            }}
          />
          {cursor && canvas.current && v && <AgentCursorMark cursor={cursor} box={canvas.current} page={v.page} />}
          {state?.dialog && (
            <DialogCard
              dialog={state.dialog}
              onAnswer={(accept, text) => void v?.answerDialog(accept, text)}
            />
          )}
          {state?.error && state.status === "open" && (
            <div className="absolute inset-x-2 top-2 rounded-lg border border-border bg-popover px-3 py-2 text-xs shadow-lg">{state.error}</div>
          )}
          {state?.status !== "open" ? (
            <Overlay>
              {state?.status === "closed" ? (
                <>
                  <p>Can't reach {machine.name}'s browser. Still trying…</p>
                  <Button size="xs" variant="outline" onClick={() => v?.reconnect()}>
                    Reconnect now
                  </Button>
                </>
              ) : (
                <p className="flex items-center gap-2">
                  <Spinner /> {state?.status === "reconnecting" ? "Reconnecting to the browser…" : `Starting ${machine.name}'s browser…`}
                </p>
              )}
            </Overlay>
          ) : (
            blank &&
            !state.loading && (
              <Overlay>
                <Globe className="size-6 text-muted-foreground/70" />
                <p className="font-medium text-foreground">No preview yet</p>
                <p className="max-w-64">
                  Type a URL above, or ask the agent to open its dev server. Pages it opens in {machine.name}'s browser show up here.
                </p>
              </Overlay>
            )
          )}
        </div>
        {devtoolsKey && (
          <>
            <div
              role="separator"
              aria-orientation="horizontal"
              aria-label="Resize DevTools"
              className="relative z-10 h-px shrink-0 cursor-row-resize touch-none bg-border before:absolute before:inset-x-0 before:-top-1.5 before:-bottom-1.5 max-md:before:-top-3 max-md:before:-bottom-3"
              onPointerDown={(e) => {
                e.preventDefault();
                e.currentTarget.setPointerCapture(e.pointerId);
                setDragging(true);
              }}
              onPointerMove={(e) => {
                const box = body.current?.getBoundingClientRect();
                if (!dragging || !box?.height) return;
                setDevtoolsShare(Math.min(DEVTOOLS_MAX, Math.max(DEVTOOLS_MIN, (box.bottom - e.clientY) / box.height)));
              }}
              onPointerUp={() => setDragging(false)}
              onLostPointerCapture={() => setDragging(false)}
            />
            <iframe
              ref={devtoolsFrame}
              key={devtoolsKey}
              title={`DevTools for ${machine.name}'s browser`}
              src={devtoolsPage()}
              sandbox={DEVTOOLS_SANDBOX}
              allow="clipboard-write"
              className={cn("block w-full shrink-0 border-0 bg-background", dragging && "pointer-events-none")}
              style={{ height: `${devtoolsShare * 100}%` }}
            />
          </>
        )}
      </div>
    </div>
  );
}

function ToolbarButton({ label, disabled, onClick, children }: { label: string; disabled?: boolean; onClick(): void; children: React.ReactNode }) {
  return (
    <Tooltip>
      <TooltipTrigger render={<Button variant="ghost" size="icon-xs" aria-label={label} disabled={disabled} onClick={onClick} />}>
        {children}
      </TooltipTrigger>
      <TooltipPopup>{label}</TooltipPopup>
    </Tooltip>
  );
}

function Overlay({ children }: { children: React.ReactNode }) {
  return (
    <div className="pointer-events-none absolute inset-0 flex flex-col items-center justify-center gap-2 px-6 text-center text-muted-foreground text-xs [&_button]:pointer-events-auto">
      {children}
    </div>
  );
}

/** Where the agent is acting: its pointer moves there, then ripples as it clicks, and fades (T3 Code's AgentCursorMark). */
function AgentCursorMark({ cursor, box, page }: { cursor: AgentCursor; box: HTMLCanvasElement; page: { width: number; height: number } }) {
  const [fresh, setFresh] = useState(true);
  useEffect(() => {
    setFresh(true);
    const t = setTimeout(() => setFresh(false), CURSOR_FADE_MS);
    return () => clearTimeout(t);
  }, [cursor.at]);
  const rect = { width: box.clientWidth, height: box.clientHeight };
  const p = toSurface(cursor.x, cursor.y, rect, page.width ? page : rect);
  return (
    <div
      aria-hidden
      className="pointer-events-none absolute top-0 left-0 transition-[transform,opacity] duration-150 ease-out"
      style={{ transform: `translate3d(${p.x}px, ${p.y}px, 0)`, opacity: fresh ? 1 : 0.35 }}
    >
      {cursor.action === "click" && (
        <span key={cursor.at} className="absolute -top-3 -left-3 size-6 rounded-full bg-primary/25 motion-safe:animate-ping" />
      )}
      <MousePointer2 className="size-5 fill-background text-primary drop-shadow-sm" />
    </div>
  );
}

function DialogCard({ dialog, onAnswer }: { dialog: NonNullable<BrowserState["dialog"]>; onAnswer(accept: boolean, text?: string): void }) {
  const [text, setText] = useState(dialog.defaultPrompt ?? "");
  return (
    <div className="absolute inset-x-2 top-2 space-y-2 rounded-lg border border-border bg-popover p-3 text-xs shadow-lg">
      <p className="whitespace-pre-wrap">{dialog.message || `The page opened a ${dialog.type}.`}</p>
      {dialog.type === "prompt" && (
        <input
          className="h-7 max-md:h-11 max-md:text-base w-full rounded-md border border-input bg-background px-2 outline-none"
          value={text}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => e.key === "Enter" && onAnswer(true, text)}
        />
      )}
      <div className="flex justify-end gap-2">
        {dialog.type !== "alert" && (
          <Button size="xs" variant="ghost" onClick={() => onAnswer(false)}>
            Dismiss
          </Button>
        )}
        <Button size="xs" variant="outline" onClick={() => onAnswer(true, dialog.type === "prompt" ? text : undefined)}>
          {dialog.type === "alert" ? "OK" : "Accept"}
        </Button>
      </div>
    </div>
  );
}
